//! Document reads of a collection or view: one page of a `find`, a bounded count, the
//! sampled field names and one whole document by its typed `_id`.
//!
//! Reads only. The commands sent are `find`, `count` (the server's estimate),
//! `listCollections` and the driver's `count_documents`, a counting pipeline the driver
//! builds itself around the filter. Nothing the user types is a command, a pipeline or
//! code: the query bar's text ([`DocumentQuery`]) is parsed as data by `input` (JSON5 read
//! as Extended JSON, capped in size and depth, the operators that run JavaScript refused)
//! before anything is sent.
//!
//! Nothing here can hold the interface: every read carries a `maxTimeMS`, races the
//! session's cancel signals (`MongoSession::run_read`) and is bounded: a page reads at most
//! [`MAX_PAGE_DOCS`] documents and [`MAX_PAGE_BYTES`] of BSON and holds at most
//! [`MAX_PAGE_CELLS`] cells, a count stops one past the exact count threshold (only a plain
//! collection has an estimate that costs nothing), a sample reads [`SAMPLE_DOCS`] documents. Documents are decoded
//! and written out off the async runtime, on a thread with a deep stack ([`deep`]).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use async_trait::async_trait;
use mongodb::Database;
use mongodb::bson::{Bson, Document, RawBsonRef, RawDocument, RawDocumentBuf, doc};
use mongodb::options::{Collation, FindOptions, Hint};
use mongodb::results::CollectionType;
use serde::{Deserialize, Serialize};

use super::bson_value::{DocFormat, cell, format_document, one_line};
use super::explain::ExplainResult;
use super::export::{ChunkSender, DocExportFormat, ExportScope, ExportSummary};
use super::info::{CollectionInfo, DbStats};
use super::input::{parse_hint, parse_object, parse_value};
use super::{MongoCanceller, MongoSession, is_unauthorized, map_error};
use crate::driver::{Canceller, DocumentSession, ObjectRef, RowCount};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::CellValue;

/// `maxTimeMS` of a read when the query bar gives none.
pub const DEFAULT_MAX_TIME_MS: u64 = 60_000;
/// Largest `maxTimeMS` the query bar may ask for: one hour. `0` (no limit, for the
/// server) is refused too: an abandoned read must end on its own.
pub const MAX_TIME_MS_LIMIT: u64 = 3_600_000;
/// Most documents of one page, whatever the caller asks: the largest page size of the
/// settings.
pub const MAX_PAGE_DOCS: u32 = 5_000;
/// Most BSON one page reads. A page always holds its first document, then stops before
/// the one that would pass this (`DocumentPage::truncated`): a collection of 16 MiB
/// documents is read one document at a time, never a page size of them at once.
pub const MAX_PAGE_BYTES: u64 = 16 * 1024 * 1024;
/// A document above this size (BSON) travels without its JSON (`PageDoc::ejson` is
/// `None`): the interface loads it on demand (`get_document`).
pub const INLINE_DOC_BYTES: u64 = 512 * 1024;
/// Most BSON one page sends as JSON; the documents past it are deferred like the large ones.
pub const MAX_PAGE_INLINE_BYTES: u64 = 4 * 1024 * 1024;
/// Most columns of the table view (and sampled field names). The fields past it have no
/// column (`DocumentPage::columns_capped`); the JSON of each document still has them.
pub const MAX_COLUMNS: usize = 1_000;
/// Most cells (rows × columns) of one page: sparse wide documents at the largest page size
/// would otherwise make millions of mostly absent cells. A page always holds its first
/// document, then stops before the one that would pass this (`DocumentPage::truncated`).
pub const MAX_PAGE_CELLS: usize = 500_000;
/// Documents read for the sampled field names.
pub const SAMPLE_DOCS: u32 = 100;
/// Deepest nesting of a document read from a server: the server's own bound
/// (`maxBSONDepth`, 200). Deeper is not something MongoDB stores; it is refused before it
/// is decoded, by a walk that does not recurse.
pub const MAX_DOC_DEPTH: usize = 200;
/// Stack of the thread that decodes and writes out documents: `MAX_DOC_DEPTH` levels of
/// recursion fit many times over, even in a debug build.
pub(super) const DECODE_STACK_BYTES: usize = 32 * 1024 * 1024;
/// The server reads `skip` and `limit` as signed 64-bit integers.
const MAX_SKIP: u64 = i64::MAX as u64;
/// MongoDB error code of a read stopped at its `maxTimeMS`.
const MAX_TIME_MS_EXPIRED: i32 = 50;

/// What the query bar holds, as typed: each text is JSON5 read as Extended JSON (`hint`:
/// that, or the name of an index), blank for none. `skip` and `limit` apply to the query;
/// pages are cut inside the result. `limit` 0 means none, as for the server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct DocumentQuery {
    pub filter: String,
    pub project: String,
    pub sort: String,
    pub collation: String,
    pub hint: String,
    pub skip: Option<u64>,
    pub limit: Option<u64>,
    /// Server-side time limit of the read, 1 to [`MAX_TIME_MS_LIMIT`];
    /// [`DEFAULT_MAX_TIME_MS`] when absent.
    pub max_time_ms: Option<u64>,
}

/// One document of a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageDoc {
    /// The document in relaxed Extended JSON, indented (what `get_document` gives for
    /// `relaxedJson`); `None` when it is deferred: larger than [`INLINE_DOC_BYTES`], or
    /// the page already sends [`MAX_PAGE_INLINE_BYTES`].
    pub ejson: Option<String>,
    /// Its BSON size in bytes, as the server returned it (after the projection).
    pub size: u64,
}

/// One page of documents: the table view (`columns`, `rows`), each document (`docs`) and
/// its `_id` (`ids`), all in the same order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPage {
    /// Top-level field names: the known columns, then the new fields of this page in
    /// order of first appearance (`_id` first when nothing was known). With a projection
    /// that includes fields, the projection's fields instead.
    pub columns: Vec<String>,
    /// One row per document, one cell per column; `Absent` where the document has no such
    /// field.
    pub rows: Vec<Vec<CellValue>>,
    pub docs: Vec<PageDoc>,
    /// The `_id` of each document in canonical Extended JSON, for `get_document`; "" when
    /// the document has none (projected out).
    pub ids: Vec<String>,
    /// The page stopped at [`MAX_PAGE_BYTES`] or [`MAX_PAGE_CELLS`] before the number of
    /// documents asked for: the following ones, if any, start at `offset + rows.len()`.
    pub truncated: bool,
    /// Some fields have no column: the page met more than [`MAX_COLUMNS`] distinct ones.
    pub columns_capped: bool,
}

fn invalid(field: &str, detail: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Invalid, format!("{field}: {detail}"))
}

/// A [`DocumentQuery`] parsed and checked: what a read sends.
#[derive(Debug, Clone)]
pub(crate) struct Compiled {
    pub filter: Document,
    pub projection: Option<Document>,
    pub sort: Option<Document>,
    pub collation: Option<Collation>,
    pub hint: Option<Hint>,
    pub skip: u64,
    /// `None`: no limit.
    pub limit: Option<u64>,
    pub max_time: Duration,
}

impl DocumentQuery {
    /// Parses and checks every input; `Invalid` `"<field>: <detail>"` for the first one
    /// that is wrong. Nothing is sent.
    pub(crate) fn compile(&self) -> AppResult<Compiled> {
        let filter = parse_object("filter", &self.filter)?.unwrap_or_default();
        let projection = parse_object("project", &self.project)?.filter(|d| !d.is_empty());
        let sort = parse_object("sort", &self.sort)?.filter(|d| !d.is_empty());
        let collation = match parse_object("collation", &self.collation)? {
            Some(d) if !d.is_empty() => Some(
                mongodb::bson::from_document::<Collation>(d)
                    .map_err(|e| invalid("collation", e))?,
            ),
            _ => None,
        };
        let hint = parse_hint(&self.hint)?;
        let skip = self.skip.unwrap_or(0);
        if skip > MAX_SKIP {
            return Err(invalid("skip", "too large"));
        }
        let limit = self.limit.filter(|l| *l > 0);
        if limit.is_some_and(|l| l > MAX_SKIP) {
            return Err(invalid("limit", "too large"));
        }
        let max_time_ms = self.max_time_ms.unwrap_or(DEFAULT_MAX_TIME_MS);
        if !(1..=MAX_TIME_MS_LIMIT).contains(&max_time_ms) {
            return Err(invalid(
                "maxTimeMS",
                format!("must be between 1 and {MAX_TIME_MS_LIMIT} milliseconds"),
            ));
        }
        Ok(Compiled {
            filter,
            projection,
            sort,
            collation,
            hint,
            skip,
            limit,
            max_time: Duration::from_millis(max_time_ms),
        })
    }
}

/// [`DocumentQuery::compile`] off the async runtime: each input may be 1 MiB of text.
pub(super) async fn compile(q: &DocumentQuery) -> AppResult<Compiled> {
    let q = q.clone();
    tokio::task::spawn_blocking(move || q.compile())
        .await
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?
}

/// The name of the collection or view `obj`: never empty, and without the characters no
/// collection name has (`$` would address a pseudo-collection such as `$cmd`).
pub(crate) fn collection_name(obj: &ObjectRef) -> AppResult<&str> {
    let name = obj.name.as_str();
    if name.is_empty() || name.contains(['\0', '$']) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "this is not the name of a collection",
        ));
    }
    Ok(name)
}

/// The one `find` a read sends, built from a [`Compiled`] query: the page of the table view
/// (`read_window`), its explain (`explain::explain_command`) and the export of the query
/// (`export`) all go through it, so the three are the same query. No other code turns a
/// [`Compiled`] into what a `find` sends.
#[derive(Debug, Clone)]
pub(crate) struct FindSpec {
    pub filter: Document,
    /// The user's sort, else `{_id: 1}` on a plain collection, else none (natural order).
    pub sort: Option<Document>,
    pub projection: Option<Document>,
    pub collation: Option<Collation>,
    pub hint: Option<Hint>,
    pub skip: u64,
    /// `None`: every document from `skip` on.
    pub limit: Option<u64>,
    pub max_time: Duration,
}

impl FindSpec {
    /// The find of `c` from `skip`, at most `limit` documents. `by_id`: `obj` is a plain
    /// collection (`MongoSession::plain_collection`), sorted by `_id` without a user sort.
    pub(crate) fn new(c: &Compiled, by_id: bool, skip: u64, limit: Option<u64>) -> Self {
        Self {
            filter: c.filter.clone(),
            sort: c.sort.clone().or_else(|| by_id.then(|| doc! { "_id": 1 })),
            projection: c.projection.clone(),
            collation: c.collation.clone(),
            hint: c.hint.clone(),
            skip,
            limit,
            max_time: c.max_time,
        }
    }

    /// The options of the driver's `find` (the filter is its argument), with `batch_size`.
    pub(crate) fn find_options(&self, batch_size: u32) -> FindOptions {
        FindOptions::builder()
            .sort(self.sort.clone())
            .projection(self.projection.clone())
            .collation(self.collation.clone())
            .hint(self.hint.clone())
            .skip(self.skip)
            .limit(self.limit.map(|l| i64::try_from(l).unwrap_or(i64::MAX)))
            .batch_size(batch_size)
            .max_time(self.max_time)
            .build()
    }
}

/// What the server skips and how many documents it returns for the page at `offset` of
/// `limit` documents inside the query's own skip and limit; `None` when the page is past
/// the query's limit (or asks for nothing).
pub(super) fn window(c: &Compiled, offset: u64, limit: u32) -> AppResult<Option<(u64, u32)>> {
    let mut n = limit.min(MAX_PAGE_DOCS);
    if let Some(total) = c.limit {
        if offset >= total {
            return Ok(None);
        }
        n = n.min(u32::try_from(total - offset).unwrap_or(u32::MAX));
    }
    if n == 0 {
        return Ok(None);
    }
    let skip = c
        .skip
        .checked_add(offset)
        .filter(|s| *s <= MAX_SKIP)
        .ok_or_else(|| invalid("skip", "too large"))?;
    Ok(Some((skip, n)))
}

/// A driver error of a read: the server's message through `map_error` (no connection
/// string, no credentials: the driver puts neither in its errors), and a `maxTimeMS` that
/// ran out said as such.
pub(super) fn read_error(e: &mongodb::error::Error, max_time: Duration) -> AppError {
    use mongodb::error::ErrorKind as K;
    if matches!(e.kind.as_ref(), K::Command(c) if c.code == MAX_TIME_MS_EXPIRED) {
        return AppError::new(
            ErrorKind::Query,
            format!(
                "the server stopped the query at its time limit (maxTimeMS: {} ms)",
                max_time.as_millis()
            ),
        );
    }
    map_error(e, true)
}

/// Runs `work` (decoding documents, writing them out) on a thread of its own with a deep
/// stack: off the async runtime, and safe for [`MAX_DOC_DEPTH`] levels of recursion,
/// which a worker thread's 2 MiB may not hold in a debug build.
pub(super) async fn deep<T, F>(work: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> AppResult<T> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("mongo-documents".into())
        .stack_size(DECODE_STACK_BYTES)
        .spawn(move || {
            // The receiver is gone when the read was cancelled meanwhile.
            let _ = tx.send(work());
        })
        .map_err(|e| AppError::new(ErrorKind::Io, format!("cannot read the documents: {e}")))?;
    rx.await
        .map_err(|_| AppError::new(ErrorKind::Io, "reading the documents failed"))?
}

/// Walks `raw` without recursing: every element is well formed, and nothing nests deeper
/// than [`MAX_DOC_DEPTH`]. After it, decoding recurses at most that deep.
///
/// A code with scope counts as one level here (its scope), as two for the `bson` decoder
/// (`bson::nesting::MAX_NESTING`, #619): a document made mostly of code-with-scope chains
/// can pass this check and still be refused by the decoder, with its message instead of
/// ours. Either way it is refused whole, never truncated.
fn check_depth(raw: &RawDocument) -> Result<(), String> {
    let mut stack = vec![raw.iter()];
    while let Some(top) = stack.last_mut() {
        let Some(item) = top.next() else {
            stack.pop();
            continue;
        };
        let (_, value) = item.map_err(|e| e.to_string())?;
        let child = match value {
            RawBsonRef::Document(d) => d,
            RawBsonRef::Array(a) => {
                RawDocument::from_bytes(a.as_bytes()).map_err(|e| e.to_string())?
            }
            RawBsonRef::JavaScriptCodeWithScope(code) => code.scope,
            _ => continue,
        };
        if stack.len() >= MAX_DOC_DEPTH {
            return Err(format!("it is nested deeper than {MAX_DOC_DEPTH} levels"));
        }
        stack.push(child.iter());
    }
    Ok(())
}

/// `raw` as a document, once [`check_depth`] passed.
pub(super) fn decode(raw: &RawDocument) -> Result<Document, String> {
    check_depth(raw)?;
    Document::try_from(raw).map_err(|e| e.to_string())
}

/// The columns of a page while it is built: a name's index is its place of first
/// appearance, at most [`MAX_COLUMNS`] of them.
struct Columns {
    names: Vec<String>,
    index: HashMap<String, usize>,
    /// Columns given before any document was read: their order is kept as is.
    given: usize,
    capped: bool,
}

impl Columns {
    fn new(given: Vec<String>) -> Self {
        let mut columns = Self {
            names: Vec::new(),
            index: HashMap::new(),
            given: 0,
            capped: false,
        };
        for name in given {
            let _ = columns.index_of(&name);
        }
        columns.given = columns.names.len();
        columns.capped = false;
        columns
    }

    /// The index of `name`, added at the end when new; `None` once the cap is reached.
    fn index_of(&mut self, name: &str) -> Option<usize> {
        if let Some(at) = self.index.get(name) {
            return Some(*at);
        }
        if self.names.len() >= MAX_COLUMNS {
            self.capped = true;
            return None;
        }
        let at = self.names.len();
        self.names.push(name.to_string());
        self.index.insert(name.to_string(), at);
        Some(at)
    }

    fn len(&self) -> usize {
        self.names.len()
    }

    /// Forgets the columns added since there were `len` of them (and `capped` as it was).
    fn rollback(&mut self, len: usize, capped: bool) {
        self.names.truncate(len);
        self.index.retain(|_, at| *at < len);
        self.capped = capped;
    }

    /// The names in their final order, the final place of each index, and whether a field
    /// was left out. `_id` comes first when no column was given.
    fn finish(self) -> (Vec<String>, Vec<usize>, bool) {
        let mut names = self.names;
        let mut place: Vec<usize> = (0..names.len()).collect();
        if self.given == 0
            && let Some(id) = self.index.get("_id").copied()
            && id > 0
        {
            let name = names.remove(id);
            names.insert(0, name);
            for (index, at) in place.iter_mut().enumerate() {
                *at = match index {
                    i if i == id => 0,
                    i if i < id => i + 1,
                    i => i,
                };
            }
        }
        (names, place, self.capped)
    }
}

/// What a projection says of one field: `false` leaves it out; anything else (1, `true`,
/// an expression, `$slice`, `$meta`…) returns it.
fn includes(v: &Bson) -> bool {
    match v {
        Bson::Boolean(b) => *b,
        Bson::Int32(i) => *i != 0,
        Bson::Int64(i) => *i != 0,
        Bson::Double(f) => *f != 0.0,
        _ => true,
    }
}

/// The columns a page starts from. Without a projection: the known ones. With a projection
/// that includes fields: `_id` (unless it is left out) and those fields, top level, in the
/// projection's order. With one that only leaves fields out: the known ones minus those.
fn initial_columns(known: &[String], projection: Option<&Document>) -> Vec<String> {
    let Some(p) = projection else {
        return known.to_vec();
    };
    let id_out = p.get("_id").is_some_and(|v| !includes(v));
    let including = p.iter().any(|(k, v)| k != "_id" && includes(v))
        || (p.len() == 1 && p.get("_id").is_some_and(includes));
    if !including {
        return known
            .iter()
            .filter(|name| p.get(name.as_str()).is_none_or(includes))
            .cloned()
            .collect();
    }
    let mut out = Vec::new();
    if !id_out {
        out.push("_id".to_string());
    }
    for (k, v) in p {
        let top = k.split('.').next().unwrap_or_default();
        if k != "_id" && includes(v) && !out.iter().any(|name| name == top) {
            out.push(top.to_string());
        }
    }
    out
}

/// The page of `raws` (the documents as read, in order): cells, JSON and ids. `truncated`:
/// the read already stopped at its byte cap; the cell budget may stop the page earlier.
pub(crate) fn build_page(
    raws: Vec<RawDocumentBuf>,
    known: &[String],
    projection: Option<&Document>,
    mut truncated: bool,
) -> AppResult<DocumentPage> {
    let mut columns = Columns::new(initial_columns(known, projection));
    let mut cells: Vec<Vec<(usize, CellValue)>> = Vec::with_capacity(raws.len());
    let mut docs = Vec::with_capacity(raws.len());
    let mut ids = Vec::with_capacity(raws.len());
    let mut inline = 0_u64;
    for (i, raw) in raws.into_iter().enumerate() {
        let size = raw.as_bytes().len() as u64;
        let document = decode(&raw).map_err(|e| {
            AppError::new(
                ErrorKind::Query,
                format!("document {} of the page cannot be read: {e}", i + 1),
            )
        })?;
        drop(raw);
        let before = (columns.len(), columns.capped);
        let mut row = Vec::with_capacity(document.len());
        for (name, value) in &document {
            if let Some(at) = columns.index_of(name) {
                row.push((at, cell(value)));
            }
        }
        // With this document and the columns it adds, the table would pass its budget:
        // the page ends before it, and its columns are not this page's.
        if !cells.is_empty() && (cells.len() + 1).saturating_mul(columns.len()) > MAX_PAGE_CELLS {
            columns.rollback(before.0, before.1);
            truncated = true;
            break;
        }
        let sent = size <= INLINE_DOC_BYTES && inline + size <= MAX_PAGE_INLINE_BYTES;
        let ejson = sent.then(|| format_document(&document, DocFormat::RelaxedJson));
        if sent {
            inline += size;
        }
        ids.push(document.get("_id").map_or_else(String::new, |id| {
            one_line(&id.clone().into_canonical_extjson())
        }));
        cells.push(row);
        docs.push(PageDoc { ejson, size });
    }
    let (columns, place, columns_capped) = columns.finish();
    let rows = cells
        .into_iter()
        .map(|row| {
            let mut out = vec![CellValue::Absent; columns.len()];
            for (at, value) in row {
                out[place[at]] = value;
            }
            out
        })
        .collect();
    Ok(DocumentPage {
        columns,
        rows,
        docs,
        ids,
        truncated,
        columns_capped,
    })
}

/// The `_id` a page gave (`DocumentPage::ids`) as a value. The reader is the query bar's,
/// with its limits (1 MiB of text, 100 levels): an `_id` beyond them is said to be so.
fn parse_id(text: &str) -> AppResult<Bson> {
    if text.trim().is_empty() {
        return Err(invalid("id", "this document has no _id to load it by"));
    }
    parse_value("id", text).map_err(|e| {
        if e.message.contains("too large") || e.message.contains("nested deeper") {
            AppError::new(
                ErrorKind::Invalid,
                format!(
                    "{}: this document cannot be loaded by its _id; filter on another field",
                    e.message
                ),
            )
        } else {
            e
        }
    })
}

/// A count of the whole collection (`base`) seen through the query's own skip and limit.
fn within_skip_limit(base: RowCount, c: &Compiled) -> RowCount {
    let cut = |n: u64| {
        let n = n.saturating_sub(c.skip);
        c.limit.map_or(n, |l| n.min(l))
    };
    match base {
        RowCount::Exact(n) => RowCount::Exact(cut(n)),
        RowCount::Estimate(n) => RowCount::Estimate(cut(n)),
    }
}

pub(super) fn not_found(obj: &ObjectRef) -> AppError {
    AppError::new(
        ErrorKind::NotFound,
        format!(
            "collection {} not found",
            crate::driver::ddl::shown(&obj.name)
        ),
    )
}

impl MongoSession {
    /// Whether `obj` is a plain collection: not a view, not a time series. A page of one
    /// without a sort of the user is sorted by `_id` (its `_id` index gives a stable order
    /// for free; the others keep their natural order), and only its count has an estimate
    /// read from metadata. Asked once per collection and session; `NotFound` when `obj`
    /// does not exist. A user who may read the collection without listing it gets `true`.
    pub(super) async fn plain_collection(&self, db: &Database, obj: &ObjectRef) -> AppResult<bool> {
        let key = self.scope_key(obj);
        let known = self
            .plain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied();
        if let Some(known) = known {
            return Ok(known);
        }
        let listed = async {
            let mut cursor = db
                .list_collections()
                .filter(doc! { "name": obj.name.as_str() })
                .await?;
            if !cursor.advance().await? {
                return Ok(None);
            }
            Ok::<_, mongodb::error::Error>(Some(cursor.deserialize_current()?.collection_type))
        }
        .await;
        let plain = match listed {
            Ok(Some(kind)) => kind == CollectionType::Collection,
            Ok(None) => return Err(not_found(obj)),
            // A user who may read the collection without listing it: read as a collection.
            Err(e) if is_unauthorized(&e) => return Ok(true),
            Err(e) => return Err(map_error(&e, true)),
        };
        self.plain
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, plain);
        Ok(plain)
    }

    /// How many documents `obj` holds, never by an unbounded scan: a plain collection's
    /// estimate (metadata); a view or a time series (whose "estimate" unpacks every
    /// bucket) counted up to `exact_threshold + 1`, an estimate of `exact_threshold`
    /// beyond. Both carry `max_time`. The sidebar's count (`count_rows`) and a count
    /// without a filter.
    pub(super) async fn count_all(
        &self,
        db: &Database,
        obj: &ObjectRef,
        exact_threshold: u64,
        max_time: Duration,
    ) -> AppResult<RowCount> {
        let coll = db.collection::<Document>(collection_name(obj)?);
        if self.plain_collection(db, obj).await? {
            let n = coll
                .estimated_document_count()
                .max_time(max_time)
                .await
                .map_err(|e| read_error(&e, max_time))?;
            return Ok(RowCount::Estimate(n));
        }
        let n = coll
            .count_documents(doc! {})
            .limit(exact_threshold.saturating_add(1).min(MAX_SKIP))
            .max_time(max_time)
            .await
            .map_err(|e| read_error(&e, max_time))?;
        Ok(if n > exact_threshold {
            RowCount::Estimate(exact_threshold)
        } else {
            RowCount::Exact(n)
        })
    }

    /// Reads at most `n` documents from `skip` on: the documents, and whether the page
    /// stopped at [`MAX_PAGE_BYTES`] first. One `find` whose first batch is the page; the
    /// cursor is dropped (and closed) as soon as the page has what it keeps.
    async fn read_window(
        &self,
        db: &Database,
        obj: &ObjectRef,
        c: &Compiled,
        skip: u64,
        n: u32,
    ) -> AppResult<(Vec<RawDocumentBuf>, bool)> {
        let by_id = self.plain_collection(db, obj).await?;
        let spec = FindSpec::new(c, by_id, skip, Some(u64::from(n)));
        let failed = |e: mongodb::error::Error| read_error(&e, c.max_time);
        let coll = db.collection::<RawDocumentBuf>(collection_name(obj)?);
        // One more than the limit per batch: the server sees the end in the first batch and
        // closes the cursor itself.
        let find = coll
            .find(spec.filter.clone())
            .with_options(spec.find_options(n.saturating_add(1)));
        let mut cursor = find.await.map_err(failed)?;
        let mut raws: Vec<RawDocumentBuf> = Vec::new();
        let mut bytes = 0_u64;
        let mut truncated = false;
        while cursor.advance().await.map_err(failed)? {
            let raw = cursor.current();
            let size = raw.as_bytes().len() as u64;
            if !raws.is_empty() && bytes + size > MAX_PAGE_BYTES {
                truncated = true;
                break;
            }
            bytes += size;
            raws.push(raw.to_raw_document_buf());
            if raws.len() >= n as usize {
                break;
            }
            if bytes >= MAX_PAGE_BYTES {
                // Full: the next document is not even fetched.
                truncated = true;
                break;
            }
        }
        Ok((raws, truncated))
    }
}

#[async_trait]
impl DocumentSession for MongoSession {
    async fn find_page(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        offset: u64,
        limit: u32,
        known_columns: &[String],
    ) -> AppResult<DocumentPage> {
        collection_name(obj)?;
        let c = compile(q).await?;
        let db = self.db_of(obj)?;
        let known: Vec<String> = known_columns.iter().take(MAX_COLUMNS).cloned().collect();
        self.run_read(obj, async move {
            let (raws, truncated) = match window(&c, offset, limit)? {
                Some((skip, n)) => self.read_window(&db, obj, &c, skip, n).await?,
                None => (Vec::new(), false),
            };
            let projection = c.projection;
            deep(move || build_page(raws, &known, projection.as_ref(), truncated)).await
        })
        .await
    }

    /// Without a filter: the collection's estimate (a view or a time series: counted,
    /// bounded; see `count_all`), seen through the query's skip and limit. With one: counted up to `exact_threshold + 1`
    /// documents, an estimate of `exact_threshold` ("at least") beyond.
    async fn count(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        exact_threshold: u64,
    ) -> AppResult<RowCount> {
        let name = collection_name(obj)?;
        let c = compile(q).await?;
        let db = self.db_of(obj)?;
        self.run_read(obj, async {
            if c.filter.is_empty() {
                let base = self
                    .count_all(&db, obj, exact_threshold, c.max_time)
                    .await?;
                return Ok(within_skip_limit(base, &c));
            }
            let cap = exact_threshold.saturating_add(1).min(MAX_SKIP);
            let coll = db.collection::<Document>(name);
            let mut count = coll
                .count_documents(c.filter.clone())
                .limit(c.limit.map_or(cap, |l| l.min(cap)))
                .max_time(c.max_time);
            if c.skip > 0 {
                count = count.skip(c.skip);
            }
            if let Some(collation) = &c.collation {
                count = count.collation(collation.clone());
            }
            if let Some(hint) = &c.hint {
                count = count.hint(hint.clone());
            }
            let n = count.await.map_err(|e| read_error(&e, c.max_time))?;
            Ok(if n > exact_threshold {
                RowCount::Estimate(exact_threshold)
            } else {
                RowCount::Exact(n)
            })
        })
        .await
    }

    /// Top-level field names of the first [`SAMPLE_DOCS`] documents in natural order
    /// (fewer when they pass [`MAX_PAGE_BYTES`]), `_id` first, then by first appearance,
    /// at most [`MAX_COLUMNS`]. Only the names are read: no value is decoded.
    async fn sample_fields(&self, obj: &ObjectRef) -> AppResult<Vec<String>> {
        let name = collection_name(obj)?;
        let db = self.db_of(obj)?;
        let max_time = Duration::from_millis(DEFAULT_MAX_TIME_MS);
        self.run_read(obj, async {
            let failed = |e: mongodb::error::Error| read_error(&e, max_time);
            let mut cursor = db
                .collection::<RawDocumentBuf>(name)
                .find(doc! {})
                .limit(i64::from(SAMPLE_DOCS))
                .batch_size(SAMPLE_DOCS + 1)
                .max_time(max_time)
                .await
                .map_err(failed)?;
            let mut fields = Columns::new(Vec::new());
            let mut bytes = 0_u64;
            while cursor.advance().await.map_err(failed)? {
                let raw = cursor.current();
                bytes += raw.as_bytes().len() as u64;
                for item in raw.iter() {
                    // A malformed element ends this document's names, not the sample.
                    let Ok((field, _)) = item else { break };
                    let _ = fields.index_of(field);
                }
                if bytes >= MAX_PAGE_BYTES {
                    break;
                }
            }
            Ok(fields.finish().0)
        })
        .await
    }

    /// The whole document whose `_id` is `id_canonical` (Extended JSON, as `ids` of a page
    /// gives it), compared as a value of its own type (`$eq`). `NotFound` when it is gone.
    async fn get_document(
        &self,
        obj: &ObjectRef,
        id_canonical: &str,
        f: DocFormat,
    ) -> AppResult<String> {
        let name = collection_name(obj)?;
        let text = id_canonical.to_string();
        let id = tokio::task::spawn_blocking(move || parse_id(&text))
            .await
            .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))??;
        let db = self.db_of(obj)?;
        let max_time = Duration::from_millis(DEFAULT_MAX_TIME_MS);
        self.run_read(obj, async {
            let raw = db
                .collection::<RawDocumentBuf>(name)
                .find_one(doc! { "_id": { "$eq": id } })
                .max_time(max_time)
                .await
                .map_err(|e| read_error(&e, max_time))?
                .ok_or_else(|| {
                    AppError::new(
                        ErrorKind::NotFound,
                        "document not found: it was deleted or its _id changed",
                    )
                })?;
            deep(move || {
                let document = decode(&raw).map_err(|e| {
                    AppError::new(
                        ErrorKind::Query,
                        format!("the document cannot be read: {e}"),
                    )
                })?;
                Ok(format_document(&document, f))
            })
            .await
        })
        .await
    }

    /// See `info`: `listCollections`, `listIndexes`, `$collStats`, `$indexStats`.
    async fn collection_info(&self, obj: &ObjectRef) -> AppResult<CollectionInfo> {
        self.read_collection_info(obj).await
    }

    /// See `info`: `dbStats`.
    async fn database_stats(&self, db: &str) -> AppResult<Option<DbStats>> {
        self.read_database_stats(db).await
    }

    /// See `explain`: the `explain` of the page's `find`.
    async fn explain(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        offset: u64,
        limit: u32,
    ) -> AppResult<ExplainResult> {
        self.read_explain(obj, q, offset, limit).await
    }

    /// See `export`: one `find` read through its cursor.
    async fn export(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        scope: ExportScope,
        format: &DocExportFormat,
        out: ChunkSender,
        written: Arc<AtomicU64>,
    ) -> AppResult<ExportSummary> {
        self.export_documents(obj, q, scope, format, out, written)
            .await
    }

    fn reads_canceller(&self, obj: &ObjectRef) -> Arc<dyn Canceller> {
        Arc::new(MongoCanceller(self.read_scope(obj)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// Puts a text in one input of a query.
    type Put = fn(&mut DocumentQuery, String);

    fn query(filter: &str) -> DocumentQuery {
        DocumentQuery {
            filter: filter.into(),
            ..Default::default()
        }
    }

    fn refused(q: &DocumentQuery, field: &str) -> String {
        let e = q.compile().expect_err("must be refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(
            e.message.starts_with(&format!("{field}: ")),
            "{field}: {}",
            e.message
        );
        e.message
    }

    fn raw(d: Document) -> RawDocumentBuf {
        RawDocumentBuf::from_document(&d).unwrap()
    }

    fn page(docs: Vec<Document>, known: &[&str], projection: Option<Document>) -> DocumentPage {
        let known: Vec<String> = known.iter().map(|s| s.to_string()).collect();
        build_page(
            docs.into_iter().map(raw).collect(),
            &known,
            projection.as_ref(),
            false,
        )
        .unwrap()
    }

    /// `{a: {a: … {}}}` with `levels` documents inside one another, written as bytes (no
    /// recursion to build it): level `i` from the inside is 5 + 8 * i bytes long.
    fn nested(levels: usize) -> RawDocumentBuf {
        nested_as(levels, 0x03)
    }

    /// [`nested`] with the inner levels of BSON type `kind` (0x03 documents, 0x04 arrays).
    fn nested_as(levels: usize, kind: u8) -> RawDocumentBuf {
        let mut bytes = Vec::with_capacity(5 + 8 * levels);
        for i in (1..levels).rev() {
            bytes.extend_from_slice(&((5 + 8 * i) as i32).to_le_bytes());
            bytes.extend_from_slice(&[kind, b'a', 0]);
        }
        bytes.extend_from_slice(&[5, 0, 0, 0, 0]);
        bytes.extend(std::iter::repeat_n(0_u8, levels - 1));
        RawDocumentBuf::from_bytes(bytes).unwrap()
    }

    #[test]
    fn document_query_wire_names() {
        // Mirrored by the DocumentQuery fixture of src/lib/types.shape.test.ts.
        let q: DocumentQuery = serde_json::from_str(
            r#"{"filter":"{a: 1}","project":"{a: 1}","sort":"{a: -1}","collation":"{locale: 'fr'}","hint":"a_1","skip":5,"limit":10,"maxTimeMs":2000}"#,
        )
        .unwrap();
        assert_eq!(
            q,
            DocumentQuery {
                filter: "{a: 1}".into(),
                project: "{a: 1}".into(),
                sort: "{a: -1}".into(),
                collation: "{locale: 'fr'}".into(),
                hint: "a_1".into(),
                skip: Some(5),
                limit: Some(10),
                max_time_ms: Some(2000),
            }
        );
        // Every field may be left out; nothing else may be sent (no pipeline, no update).
        assert_eq!(
            serde_json::from_str::<DocumentQuery>("{}").unwrap(),
            DocumentQuery::default()
        );
        for extra in ["pipeline", "update", "command", "maxTimeMS"] {
            let text = format!(r#"{{"filter":"{{}}","{extra}":"x"}}"#);
            assert!(
                serde_json::from_str::<DocumentQuery>(&text).is_err(),
                "{extra}"
            );
        }
        // Mirrored by the DocumentPage fixture of src/lib/types.shape.test.ts.
        let p = page(vec![doc! {"_id": 1, "a": "x"}], &[], None);
        assert_eq!(
            serde_json::to_value(&p).unwrap(),
            serde_json::json!({
                "columns": ["_id", "a"],
                "rows": [[{"t": "int", "v": 1}, {"t": "text", "v": "x"}]],
                "docs": [{"ejson": "{\n  \"_id\": 1,\n  \"a\": \"x\"\n}", "size": 23}],
                "ids": ["{\"$numberInt\": \"1\"}"],
                "truncated": false,
                "columnsCapped": false,
            })
        );
    }

    #[test]
    fn compiles_every_input_as_data() {
        let c = DocumentQuery {
            filter: "{status: 'paid', total: {$gt: 100}}".into(),
            project: "{status: 1, total: 1}".into(),
            sort: "{total: -1, _id: 1}".into(),
            collation: "{locale: 'en', strength: 2}".into(),
            hint: "status_1".into(),
            skip: Some(3),
            limit: Some(0),
            max_time_ms: None,
        }
        .compile()
        .unwrap();
        assert_eq!(c.filter, doc! {"status": "paid", "total": {"$gt": 100}});
        assert_eq!(c.projection, Some(doc! {"status": 1, "total": 1}));
        // A sort keeps the order of its keys.
        assert_eq!(c.sort, Some(doc! {"total": -1, "_id": 1}));
        assert_eq!(c.collation.as_ref().map(|c| c.locale.as_str()), Some("en"));
        assert!(matches!(&c.hint, Some(Hint::Name(n)) if n == "status_1"));
        assert_eq!((c.skip, c.limit), (3, None), "limit 0 is no limit");
        assert_eq!(c.max_time, Duration::from_millis(DEFAULT_MAX_TIME_MS));

        // Blank inputs and empty objects: nothing to send.
        let c = DocumentQuery {
            filter: "  ".into(),
            project: "{}".into(),
            sort: "{}".into(),
            collation: "{}".into(),
            ..Default::default()
        }
        .compile()
        .unwrap();
        assert!(c.filter.is_empty());
        assert!(c.projection.is_none() && c.sort.is_none() && c.collation.is_none());
        assert!(c.hint.is_none());
    }

    #[test]
    fn invalid_input_names_its_field() {
        refused(&query("[1]"), "filter");
        let with = |put: Put, text: &str| {
            let mut q = query("");
            put(&mut q, text.to_string());
            q
        };
        refused(&with(|q, t| q.project = t, "1"), "project");
        refused(&with(|q, t| q.sort = t, "[1]"), "sort");
        refused(&with(|q, t| q.collation = t, "{strength: 2}"), "collation");
        refused(&with(|q, t| q.collation = t, "'fr'"), "collation");
        refused(&with(|q, t| q.hint = t, "[1]"), "hint");
        let numbers = |skip, limit, max_time_ms| DocumentQuery {
            skip,
            limit,
            max_time_ms,
            ..Default::default()
        };
        refused(&numbers(Some(u64::MAX), None, None), "skip");
        refused(&numbers(None, Some(u64::MAX), None), "limit");
        // No time limit (0) is refused like one above an hour: every read ends on its own.
        for ms in [0, MAX_TIME_MS_LIMIT + 1, u64::MAX] {
            let m = refused(&numbers(None, None, Some(ms)), "maxTimeMS");
            assert!(m.contains("between 1 and 3600000"), "{m}");
        }
        for ms in [1, 60_000, MAX_TIME_MS_LIMIT] {
            let c = numbers(None, None, Some(ms)).compile().unwrap();
            assert_eq!(c.max_time, Duration::from_millis(ms));
        }
    }

    #[test]
    fn javascript_operators_are_refused_in_every_input_at_any_depth() {
        let js = "function() { return true }";
        let filters = [
            format!("{{$where: '{js}'}}"),
            format!("{{$and: [{{a: 1}}, {{$or: [{{b: 2}}, {{$where: '{js}'}}]}}]}}"),
            format!("{{$nor: [{{$and: [{{$or: [{{$nor: [{{$where: '{js}'}}]}}]}}]}}]}}"),
            format!(
                "{{$expr: {{$and: [{{$gt: ['$a', 1]}}, {{$function: {{body: '{js}', args: [], lang: 'js'}}}}]}}}}"
            ),
            format!(
                "{{$or: [{{$expr: {{$cond: [{{$function: {{body: '{js}', args: [], lang: 'js'}}}}, 1, 0]}}}}]}}"
            ),
            format!(
                "{{$expr: {{$eq: [{{$accumulator: {{init: '{js}', accumulate: '{js}', merge: '{js}', lang: 'js'}}}}, 1]}}}}"
            ),
            // A quoted key, and one escaped in the text: the same operator once read.
            format!(r#"{{"$where": "{js}"}}"#),
            format!(r#"{{"\u0024where": "{js}"}}"#),
            format!("{{a: {{$elemMatch: {{$where: '{js}'}}}}}}"),
            // Code with a scope: the scope is searched too.
            format!(r#"{{a: {{$code: "x", $scope: {{$where: "{js}"}}}}}}"#),
        ];
        for text in &filters {
            let m = refused(&query(text), "filter");
            assert!(m.contains("JavaScript"), "{text}: {m}");
            assert!(
                m.contains("$where") || m.contains("$function") || m.contains("$accumulator"),
                "{text}: {m}"
            );
        }
        // The other inputs go through the same check.
        let function = format!("{{$function: {{body: '{js}', args: [], lang: 'js'}}}}");
        let q = DocumentQuery {
            project: format!("{{x: {function}}}"),
            ..Default::default()
        };
        assert!(refused(&q, "project").contains("$function"));
        let q = DocumentQuery {
            sort: format!("{{x: {{$where: '{js}'}}}}"),
            ..Default::default()
        };
        assert!(refused(&q, "sort").contains("$where"));
        let q = DocumentQuery {
            collation: format!("{{locale: 'en', x: [{function}]}}"),
            ..Default::default()
        };
        assert!(refused(&q, "collation").contains("$function"));
        let q = DocumentQuery {
            hint: format!("{{$where: '{js}'}}"),
            ..Default::default()
        };
        assert!(refused(&q, "hint").contains("$where"));
        // A field that only looks like one is data.
        assert!(
            query("{where: 1, 'a$where': 2, fn: '$function'}")
                .compile()
                .is_ok()
        );
    }

    #[test]
    fn oversized_and_deeply_nested_input_is_refused_before_parsing() {
        // On the stack of a worker thread (2 MiB, the default of a spawned thread): a
        // parser that recursed once per bracket would overflow it.
        let done = std::thread::spawn(|| {
            let started = Instant::now();
            // A filter of 1 MiB and a few bytes, in every input.
            let big = format!("{{a: '{}'}}", "x".repeat(1024 * 1024));
            assert!(big.len() > 1024 * 1024);
            let set: [(&str, Put); 5] = [
                ("filter", |q, t| q.filter = t),
                ("project", |q, t| q.project = t),
                ("sort", |q, t| q.sort = t),
                ("collation", |q, t| q.collation = t),
                ("hint", |q, t| q.hint = t),
            ];
            for (field, put) in set {
                let mut q = query("");
                put(&mut q, big.clone());
                let m = refused(&q, field);
                assert!(m.contains("too large"), "{field}: {m}");

                // 10,000 nested brackets: arrays, objects, closed or not.
                for nested in [
                    format!("{{a: {}1{}}}", "[".repeat(10_000), "]".repeat(10_000)),
                    format!("{}1{}", "{a: ".repeat(10_000), "}".repeat(10_000)),
                    format!("{{a: {}", "[".repeat(10_000)),
                    "{a: ".repeat(10_000),
                ] {
                    let mut q = query("");
                    put(&mut q, nested);
                    let m = refused(&q, field);
                    assert!(m.contains("nested deeper than"), "{field}: {m}");
                }
            }
            // A megabyte of brackets, exactly at the size cap: refused by its depth.
            let brackets = format!("{{a: {}", "[".repeat(1024 * 1024 - 4));
            assert_eq!(brackets.len(), 1024 * 1024);
            let m = refused(&query(&brackets), "filter");
            assert!(m.contains("nested deeper than"), "{m}");
            started.elapsed()
        })
        .join()
        .expect("no stack overflow, no panic");
        assert!(done < Duration::from_secs(30), "took {done:?}");
    }

    #[test]
    fn collection_names_are_checked() {
        let obj = |name: &str| ObjectRef {
            schema: Some("db".into()),
            name: name.into(),
        };
        for bad in ["", "$cmd", "a$b", "oplog.$main", "a\0b"] {
            let e = collection_name(&obj(bad)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
        }
        for good in ["orders", "a.b", "system.views", "été 2024"] {
            assert_eq!(collection_name(&obj(good)).unwrap(), good);
        }
    }

    #[test]
    fn pages_are_cut_inside_the_querys_skip_and_limit() {
        let c = |skip, limit| {
            DocumentQuery {
                skip,
                limit,
                ..Default::default()
            }
            .compile()
            .unwrap()
        };
        assert_eq!(window(&c(None, None), 0, 300).unwrap(), Some((0, 300)));
        assert_eq!(window(&c(None, None), 600, 300).unwrap(), Some((600, 300)));
        assert_eq!(
            window(&c(Some(10), None), 300, 300).unwrap(),
            Some((310, 300))
        );
        // The bar's limit ends the result: a last short page, then nothing.
        assert_eq!(
            window(&c(Some(10), Some(450)), 300, 300).unwrap(),
            Some((310, 150))
        );
        assert_eq!(window(&c(Some(10), Some(450)), 450, 300).unwrap(), None);
        assert_eq!(window(&c(None, Some(5)), 600, 300).unwrap(), None);
        // The hard cap on documents, and a page of nothing.
        assert_eq!(
            window(&c(None, None), 0, u32::MAX).unwrap(),
            Some((0, MAX_PAGE_DOCS))
        );
        assert_eq!(window(&c(None, None), 0, 0).unwrap(), None);
        // A skip the server cannot read.
        let e = window(&c(Some(MAX_SKIP), None), 1, 10).unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "skip: too large")
        );
    }

    #[test]
    fn counts_follow_the_querys_skip_and_limit() {
        let c = |skip, limit| {
            DocumentQuery {
                skip,
                limit,
                ..Default::default()
            }
            .compile()
            .unwrap()
        };
        let est = RowCount::Estimate(100);
        assert_eq!(within_skip_limit(est, &c(None, None)), est);
        assert_eq!(
            within_skip_limit(est, &c(Some(30), None)),
            RowCount::Estimate(70)
        );
        assert_eq!(
            within_skip_limit(est, &c(Some(30), Some(20))),
            RowCount::Estimate(20)
        );
        assert_eq!(
            within_skip_limit(est, &c(Some(300), Some(20))),
            RowCount::Estimate(0)
        );
        assert_eq!(
            within_skip_limit(RowCount::Exact(5), &c(None, Some(2))),
            RowCount::Exact(2)
        );
    }

    #[test]
    fn columns_are_the_known_ones_then_new_fields_in_order() {
        let docs = vec![
            doc! {"b": 1, "_id": 1, "a": null},
            doc! {"_id": 2, "c": "x", "a": 2},
        ];
        // Nothing known: `_id` first, then first appearance.
        let p = page(docs.clone(), &[], None);
        assert_eq!(p.columns, ["_id", "b", "a", "c"]);
        assert_eq!(
            p.rows,
            vec![
                vec![
                    CellValue::Int(1),
                    CellValue::Int(1),
                    CellValue::Null,
                    CellValue::Absent
                ],
                vec![
                    CellValue::Int(2),
                    CellValue::Absent,
                    CellValue::Int(2),
                    CellValue::Text("x".into())
                ],
            ]
        );
        assert_eq!(p.ids, [r#"{"$numberInt": "1"}"#, r#"{"$numberInt": "2"}"#]);
        assert!(!p.truncated && !p.columns_capped);
        // Known columns keep their place even when no document of the page has them, and
        // a repeated name counts once.
        let p = page(docs, &["_id", "z", "a", "z"], None);
        assert_eq!(p.columns, ["_id", "z", "a", "b", "c"]);
        assert_eq!(p.rows[0][1], CellValue::Absent);
        assert_eq!(p.rows[1][4], CellValue::Text("x".into()));
        // Odd names are columns like the others; no `_id`: an empty id.
        let p = page(vec![doc! {"a.b": 1, "$x": 2, "": 3}], &[], None);
        assert_eq!(p.columns, ["a.b", "$x", ""]);
        assert_eq!(p.ids, [""]);
        // No document: the known columns alone.
        let p = page(vec![], &["_id", "a"], None);
        assert_eq!((p.columns.len(), p.rows.len(), p.docs.len()), (2, 0, 0));
    }

    #[test]
    fn a_projection_decides_the_columns() {
        let known = ["_id", "a", "b", "c"];
        let docs = || vec![doc! {"_id": 1, "b": {"x": 1}, "a": 2}];
        // Included fields, in the projection's order, a dotted path by its top level.
        let p = page(docs(), &known, Some(doc! {"b.x": 1, "a": true, "b.y": 1}));
        assert_eq!(p.columns, ["_id", "b", "a"]);
        // `_id` left out, an expression counts as a field.
        let p = page(
            vec![doc! {"n": 3, "a": 2}],
            &known,
            Some(doc! {"_id": 0, "a": 1, "n": {"$size": "$tags"}}),
        );
        assert_eq!(p.columns, ["a", "n"]);
        assert_eq!(p.ids, [""]);
        // Only `_id`.
        let p = page(vec![doc! {"_id": 1}], &known, Some(doc! {"_id": 1}));
        assert_eq!(p.columns, ["_id"]);
        // Fields left out: the known columns without them.
        let p = page(docs(), &known, Some(doc! {"c": 0, "b.x": false}));
        assert_eq!(p.columns, ["_id", "a", "b"]);
        let p = page(vec![doc! {"a": 2}], &known, Some(doc! {"_id": 0}));
        assert_eq!(p.columns, ["a", "b", "c"]);
    }

    #[test]
    fn large_documents_are_deferred_and_cells_cut() {
        let big = "é".repeat(400 * 1024);
        let p = page(
            vec![
                doc! {"_id": 1, "s": "small"},
                doc! {"_id": 2, "s": big.as_str(), "nested": {"s": big.as_str()}},
            ],
            &[],
            None,
        );
        assert!(
            p.docs[0]
                .ejson
                .as_deref()
                .is_some_and(|j| j.contains("small"))
        );
        assert!(p.docs[1].size > INLINE_DOC_BYTES, "{}", p.docs[1].size);
        assert_eq!(p.docs[1].ejson, None, "deferred: loaded on demand");
        // Its row is there, cut like any long text or JSON cell.
        assert!(matches!(
            &p.rows[1][1],
            CellValue::LongText { len, preview }
                if *len == 400 * 1024 && preview.chars().count() == crate::value::TEXT_PREVIEW_CHARS
        ));
        assert!(matches!(&p.rows[1][2], CellValue::LongText { .. }));
        assert_eq!(p.ids[1], r#"{"$numberInt": "2"}"#);

        // Many documents under the size of a deferred one: JSON for the first 4 MiB only.
        let medium = "x".repeat(400 * 1024);
        let docs: Vec<Document> = (0..14)
            .map(|i| doc! {"_id": i, "s": medium.as_str()})
            .collect();
        let p = page(docs, &[], None);
        let inline: Vec<bool> = p.docs.iter().map(|d| d.ejson.is_some()).collect();
        let sent: u64 = p
            .docs
            .iter()
            .filter(|d| d.ejson.is_some())
            .map(|d| d.size)
            .sum();
        assert!(sent <= MAX_PAGE_INLINE_BYTES, "{sent}");
        assert_eq!(inline.iter().filter(|b| **b).count(), 10, "{inline:?}");
        assert!(inline[..10].iter().all(|b| *b), "{inline:?}");
        assert_eq!(p.rows.len(), 14, "every document keeps its row");
    }

    #[test]
    fn columns_are_capped() {
        let mut wide = Document::new();
        wide.insert("_id", 1);
        for i in 0..(MAX_COLUMNS + 50) {
            wide.insert(format!("f{i}"), i as i64);
        }
        let p = page(vec![wide.clone(), doc! {"_id": 2, "late": true}], &[], None);
        assert_eq!(p.columns.len(), MAX_COLUMNS);
        assert!(p.columns_capped);
        assert_eq!(p.rows[0].len(), MAX_COLUMNS);
        assert!(!p.columns.contains(&"late".to_string()));
        // The JSON still has every field.
        assert!(p.docs[0].ejson.as_deref().unwrap().contains("\"f1049\""));
        // Known columns are capped the same way.
        let known: Vec<String> = (0..(MAX_COLUMNS + 50)).map(|i| format!("k{i}")).collect();
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        let p = page(vec![doc! {"_id": 1}], &known, None);
        assert_eq!(p.columns.len(), MAX_COLUMNS);
        assert!(p.columns_capped, "_id found no column");
    }

    #[test]
    fn a_page_keeps_to_its_cell_budget() {
        // 1000 columns already shown: 500 rows fill the budget, whatever was asked.
        let known: Vec<String> = (0..MAX_COLUMNS).map(|i| format!("k{i}")).collect();
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        let docs: Vec<Document> = (0..600).map(|i| doc! {"k0": i}).collect();
        let p = page(docs, &known, None);
        assert_eq!(p.rows.len(), MAX_PAGE_CELLS / MAX_COLUMNS);
        assert_eq!((p.docs.len(), p.ids.len()), (p.rows.len(), p.rows.len()));
        assert!(p.truncated, "the rest starts at offset + rows.len()");
        assert_eq!(p.rows.len() * p.columns.len(), MAX_PAGE_CELLS);
        assert_eq!(p.rows[499][0], CellValue::Int(499));

        // A wide document after many narrow ones: its columns would multiply every row.
        // The page ends before it, without its columns.
        let mut wide = doc! {"a": 600};
        for i in 0..(MAX_COLUMNS - 1) {
            wide.insert(format!("w{i}"), 1);
        }
        let mut docs: Vec<Document> = (0..600).map(|i| doc! {"a": i}).collect();
        docs.push(wide.clone());
        docs.push(doc! {"a": 601});
        let p = page(docs, &["a"], None);
        assert_eq!(
            (p.rows.len(), p.columns.as_slice()),
            (600, &["a".to_string()][..])
        );
        assert!(p.truncated && !p.columns_capped);
        // The first document of a page is always there, however wide.
        let p = page(vec![wide, doc! {"a": 1}], &[], None);
        assert_eq!((p.rows.len(), p.columns.len()), (2, MAX_COLUMNS));
        assert!(!p.truncated);
    }

    #[test]
    fn an_id_is_read_as_a_value_within_the_readers_limits() {
        assert_eq!(parse_id(r#"{"$numberInt": "7"}"#).unwrap(), Bson::Int32(7));
        assert_eq!(parse_id(r#""7""#).unwrap(), Bson::String("7".into()));
        // An operator-looking id is a document to compare with, not an operator.
        assert_eq!(
            parse_id(r#"{"$gt": ""}"#).unwrap(),
            Bson::Document(doc! {"$gt": ""})
        );
        for (bad, why) in [
            ("", "no _id"),
            ("  ", "no _id"),
            ("{", ""),
            (r#"{"$oid": "zz"}"#, ""),
        ] {
            let e = parse_id(bad).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
            assert!(
                e.message.starts_with("id: ") && e.message.contains(why),
                "{}",
                e.message
            );
        }
        // Beyond the reader's limits: said so, with what to do.
        let large = format!("\"{}\"", "x".repeat(1024 * 1024));
        let deep_id = format!("{}1{}", "[".repeat(200), "]".repeat(200));
        for (id, why) in [(large, "too large"), (deep_id, "nested deeper")] {
            let e = parse_id(&id).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(
                e.message.starts_with("id: ")
                    && e.message.contains(why)
                    && e.message.contains("cannot be loaded by its _id"),
                "{}",
                e.message
            );
        }
    }

    #[tokio::test]
    async fn documents_nest_as_deep_as_the_server_allows_and_no_deeper() {
        // The deepest a server sends: decoded and written out on the deep stack.
        let raws = vec![nested(MAX_DOC_DEPTH)];
        let p = deep(move || build_page(raws, &[], None, false))
            .await
            .unwrap();
        assert_eq!(p.columns, ["a"]);
        assert!(p.docs[0].ejson.is_some());
        assert!(matches!(&p.rows[0][0], CellValue::Json(j) if j.starts_with(r#"{"a": {"a": "#)));

        // Deeper is refused by the walk, which does not recurse: 10,000 levels on a small
        // stack, then a megabyte of them.
        let small_stack = std::thread::Builder::new().stack_size(256 * 1024);
        small_stack
            .spawn(|| {
                assert!(check_depth(&nested(MAX_DOC_DEPTH)).is_ok());
                for levels in [MAX_DOC_DEPTH + 1, 10_000, 130_000] {
                    let started = Instant::now();
                    let e = build_page(vec![nested(levels)], &[], None, false).unwrap_err();
                    assert_eq!(e.kind, ErrorKind::Query);
                    assert!(
                        e.message.contains("document 1 of the page")
                            && e.message.contains("deeper than 200 levels"),
                        "{}",
                        e.message
                    );
                    assert!(started.elapsed() < Duration::from_secs(10), "{levels}");
                }
                // Arrays count as levels too.
                assert!(check_depth(&nested_as(MAX_DOC_DEPTH, 0x04)).is_ok());
                assert!(check_depth(&nested_as(MAX_DOC_DEPTH + 1, 0x04)).is_err());
            })
            .unwrap()
            .join()
            .expect("no stack overflow");
    }

    #[test]
    fn malformed_documents_are_an_error_not_a_panic() {
        // A string whose length runs past the document.
        let mut bytes = vec![0x02, b's', 0];
        bytes.extend_from_slice(&1000_i32.to_le_bytes());
        bytes.extend_from_slice(b"abc\0");
        let mut doc_bytes = ((bytes.len() + 5) as i32).to_le_bytes().to_vec();
        doc_bytes.extend(bytes);
        doc_bytes.push(0);
        let raw = RawDocumentBuf::from_bytes(doc_bytes).unwrap();
        let e = build_page(vec![raw], &[], None, false).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(
            e.message.contains("document 1 of the page"),
            "{}",
            e.message
        );
    }

    /// A tripwire: this module, where the document reads live, calls no API of the driver
    /// that writes, runs a command or a pipeline of the user, or runs JavaScript.
    #[test]
    fn a_missing_collection_is_named_short() {
        let obj = ObjectRef {
            schema: Some("db".into()),
            name: format!("a\u{202e}{}", "n".repeat(10_240)),
        };
        let e = not_found(&obj);
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert!(e.message.len() < 200, "{} bytes", e.message.len());
        assert!(e.message.contains("\\u{202e}"), "{}", e.message);
    }

    #[test]
    fn the_read_path_calls_no_write_api() {
        let source = include_str!("query.rs");
        let code = &source[..source.find("#[cfg(test)]").unwrap()];
        for api in [
            ".insert_one(",
            ".insert_many(",
            ".update_one(",
            ".update_many(",
            ".replace_one(",
            ".delete_one(",
            ".delete_many(",
            ".find_one_and_",
            ".bulk_write(",
            ".drop(",
            ".drop_index",
            ".create_collection(",
            ".create_index",
            ".rename(",
            ".aggregate(",
            ".run_command(",
            ".run_cursor_command(",
            ".watch(",
            "map_reduce",
            "mapReduce",
        ] {
            assert!(!code.contains(api), "{api} in the document read path");
        }
        // The only reads it sends.
        for api in [
            ".find(",
            ".find_one(",
            ".count_documents(",
            ".list_collections()",
        ] {
            assert!(code.contains(api), "{api}");
        }
    }
}
