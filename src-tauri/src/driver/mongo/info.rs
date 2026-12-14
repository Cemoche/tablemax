//! The structure of a collection or view (its indexes with their size and usage, its
//! validation rules, its options or view definition, its statistics) and the statistics of
//! a database: the Structure tab and the sidebar's tooltips.
//!
//! Read only, provably: the only commands sent are `listCollections` of one name,
//! `listIndexes`, an `aggregate` whose whole pipeline is one `$collStats` or `$indexStats`
//! stage, and `dbStats`. Each is built by one function of this module from nothing but the
//! names of the collection or database ([`list_collections_command`],
//! [`coll_stats_pipeline`], [`index_stats_pipeline`], [`db_stats_command`]): no input
//! reaches a pipeline, so no `$out` or `$merge` can be in one, and none of them writes, on
//! any account (`tests::sends_only_fixed_reads` pins them).
//!
//! A part the account may not read degrades, it does not fail the whole view: a refusal
//! (`Unauthorized`, code 13: the `read` role has no `indexStats`, for one) or a part the
//! server does not have (no `$collStats` on some servers that speak the protocol, no
//! statistics on a time series in some versions) leaves that part out and lists it in
//! [`CollectionInfo::unavailable`], refused or not, with the server's short reason. A lost
//! connection, a cancel, or a collection that does not exist fail the call.
//!
//! Bounded: every command carries `maxTimeMS` ([`INFO_MAX_TIME_MS`]) and a deadline of
//! the client past it (for servers that ignore it), races the collection's cancel signal
//! (`MongoSession::run_read`: `documents_cancel` of the collection, or closing the
//! workspace, stops it), reads at most [`MAX_INDEXES`] indexes and [`MAX_STATS_DOCS`]
//! statistics documents and [`MAX_PART_BYTES`] per part, and cuts every text it returns:
//! names at [`MAX_NAME_CHARS`] characters, JSON at [`MAX_JSON_BYTES`] (validator, options,
//! pipeline) or [`MAX_INDEX_JSON_BYTES`] (an index's keys, filter, collation), each cut
//! flagged. Server replies are read field by field: a field that is missing, negative,
//! not a number or above 2^53 - 1 (which a JavaScript number would round) is `None`.

use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use mongodb::bson::{Bson, Document, RawDocumentBuf, doc};
use mongodb::{Cursor, Database};
use serde::Serialize;

use super::bson_value::{Layout, iso_millis, relaxed_bounded};
use super::query::{DEFAULT_MAX_TIME_MS, collection_name, decode, deep, not_found, read_error};
use super::{MongoSession, UNAUTHORIZED, map_error, unauthorized_message};
use crate::driver::{ObjectKind, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::JS_MAX_SAFE_INTEGER;

/// `maxTimeMS` of every command here: the bound of the other metadata reads of a
/// collection (the sidebar's count, the sampled fields).
pub const INFO_MAX_TIME_MS: u64 = DEFAULT_MAX_TIME_MS;
/// How long past its `maxTimeMS` the client still waits for an answer.
const ANSWER_GRACE: Duration = Duration::from_secs(5);
/// Most indexes read: the server's own limit for one collection. A server that lists more
/// is cut there ([`CollectionInfo::indexes_capped`]).
pub const MAX_INDEXES: usize = 64;
/// Most documents read from `$collStats` (one per shard) or `$indexStats` (one per index
/// and shard). More, and that part is left out rather than shown half summed.
pub const MAX_STATS_DOCS: usize = 4096;
/// Most BSON read for one part (the indexes, the statistics, the usage).
pub const MAX_PART_BYTES: usize = 32 * 1024 * 1024;
/// Longest name or short text sent (index name, source of a view, validation level...).
pub const MAX_NAME_CHARS: usize = 1024;
/// Longest JSON text sent for the validator, the options or a view's pipeline.
pub const MAX_JSON_BYTES: usize = 512 * 1024;
/// Longest JSON text sent for an index's keys, partial filter or collation.
pub const MAX_INDEX_JSON_BYTES: usize = 8 * 1024;
/// Longest kind word taken from a key document (`"2dsphere"`, `"hashed"`...).
const MAX_KIND_CHARS: usize = 64;
/// MongoDB error code of a namespace that does not exist.
const NAMESPACE_NOT_FOUND: i32 = 26;

/// One index of a collection, as `listIndexes` describes it, with its size
/// (`$collStats`) and its usage on the server that answered (`$indexStats`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexInfoDoc {
    pub name: String,
    /// The key document on one line, keys in their order (it matters in a compound index).
    pub keys_ejson: String,
    /// From the keys: `regular`, `text`, `2dsphere`, `2d`, `hashed`, `wildcard` (a `$**`
    /// key), the server's word for another kind, or `compound (<kinds>)` for a mix.
    pub kind: String,
    pub unique: bool,
    pub sparse: bool,
    pub hidden: bool,
    /// `expireAfterSeconds` of a TTL index.
    pub ttl_seconds: Option<i64>,
    pub partial_filter_ejson: Option<String>,
    pub collation_ejson: Option<String>,
    /// Bytes on disk; `None` without statistics.
    pub size_bytes: Option<u64>,
    /// Accesses since `since`; `None` without usage statistics.
    pub ops: Option<u64>,
    /// When the server started counting `ops` (ISO 8601, UTC).
    pub since: Option<String>,
    /// The `_id_` index every collection has (a clustered collection's clustered index
    /// has that name too).
    pub id_index: bool,
    /// One of its texts (name, keys, partial filter, collation) was cut.
    pub cut: bool,
}

/// Statistics of a collection (`$collStats`, `storageStats`), summed over the shards that
/// answered. Each number is `None` when the server did not give a plausible one.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollStats {
    pub count: Option<u64>,
    /// Bytes of uncompressed data.
    pub size: Option<u64>,
    pub avg_obj_size: Option<u64>,
    /// Bytes on disk.
    pub storage_size: Option<u64>,
    pub nindexes: Option<u64>,
    pub total_index_size: Option<u64>,
    pub capped: bool,
}

/// A part of [`CollectionInfo`] that can be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum InfoPart {
    /// `listCollections`: the options, validation rules and view definition.
    Options,
    /// `listIndexes`.
    Indexes,
    /// `$collStats`: the statistics and the size of each index.
    Stats,
    /// `$indexStats`: the usage of each index.
    IndexUsage,
}

/// Why a part is missing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unavailable {
    pub part: InfoPart,
    /// The server refused it to this account (`Unauthorized`); else it failed or the
    /// server has no such thing.
    pub refused: bool,
    /// The server's reason, short.
    pub message: String,
}

/// The structure of a collection or view.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionInfo {
    /// `View` for a view; a collection, a time series or anything else is a `Table`.
    pub kind: ObjectKind,
    /// `None` for a view, and when missing (see `unavailable`).
    pub stats: Option<CollStats>,
    /// In the server's order; empty for a view.
    pub indexes: Vec<IndexInfoDoc>,
    /// The server listed more than [`MAX_INDEXES`]: the rest are not here.
    pub indexes_capped: bool,
    /// The validator, indented; `None` without one.
    pub validator_ejson: Option<String>,
    pub validator_cut: bool,
    pub validation_level: Option<String>,
    pub validation_action: Option<String>,
    /// The other options of `listCollections` (capped and its sizes, time series,
    /// clustered index, collation...), indented; `"{}"` without any, `""` when the
    /// options are missing.
    pub options_ejson: String,
    pub options_cut: bool,
    /// A view: the collection or view it reads.
    pub view_on: Option<String>,
    /// A view: its pipeline, indented.
    pub pipeline_ejson: Option<String>,
    pub pipeline_cut: bool,
    /// The parts that are missing, and why.
    pub unavailable: Vec<Unavailable>,
}

/// Statistics of a database (`dbStats`). Each is `None` when the server did not give a
/// plausible one.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DbStats {
    pub collections: Option<u64>,
    /// Bytes of uncompressed data.
    pub data_size: Option<u64>,
    /// Bytes on disk.
    pub storage_size: Option<u64>,
    pub indexes: Option<u64>,
}

// ---- The commands: built here, from names only ----

fn millis(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// `listCollections` of the collection `name` (a string: matched as is, never read as an
/// operator), with its options.
pub(crate) fn list_collections_command(name: &str, max_time: Duration) -> Document {
    doc! {
        "listCollections": 1,
        "filter": { "name": name },
        "maxTimeMS": millis(max_time),
    }
}

/// The whole pipeline of the statistics `aggregate`.
pub(crate) fn coll_stats_pipeline() -> [Document; 1] {
    [doc! { "$collStats": { "storageStats": {} } }]
}

/// The whole pipeline of the index usage `aggregate`.
pub(crate) fn index_stats_pipeline() -> [Document; 1] {
    [doc! { "$indexStats": {} }]
}

/// `dbStats`, sizes in bytes.
pub(crate) fn db_stats_command(max_time: Duration) -> Document {
    doc! { "dbStats": 1, "scale": 1, "maxTimeMS": millis(max_time) }
}

// ---- Reading the replies ----

/// A database name: never empty, and no NUL (refused before anything is sent).
fn database_name(name: &str) -> AppResult<&str> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "this is not the name of a database",
        ));
    }
    Ok(name)
}

/// `s` cut to `max` characters, with `…` when cut: the text, and whether it was cut.
pub(super) fn cut_chars(s: &str, max: usize) -> (String, bool) {
    match s.char_indices().nth(max) {
        Some((at, _)) => (format!("{}…", &s[..at]), true),
        None => (s.to_string(), false),
    }
}

/// A short server text (a name, a validation level), cut at [`MAX_NAME_CHARS`].
fn short(s: &str) -> String {
    cut_chars(s, MAX_NAME_CHARS).0
}

/// A count or a size: a non-negative whole number a JavaScript number holds exactly.
pub(super) fn count_of(v: Option<&Bson>) -> Option<u64> {
    let n = match v? {
        Bson::Int32(i) => u64::try_from(*i).ok()?,
        Bson::Int64(i) => u64::try_from(*i).ok()?,
        Bson::Double(f) if f.is_finite() && *f >= 0.0 => f.round() as u64,
        _ => return None,
    };
    (n <= JS_MAX_SAFE_INTEGER).then_some(n)
}

/// A boolean option as servers write it (`true`, or a number other than 0).
fn flag(v: Option<&Bson>) -> bool {
    match v {
        Some(Bson::Boolean(b)) => *b,
        Some(Bson::Int32(i)) => *i != 0,
        Some(Bson::Int64(i)) => *i != 0,
        Some(Bson::Double(f)) => *f != 0.0,
        _ => false,
    }
}

/// A whole number of seconds, within what a JavaScript number holds exactly.
fn seconds_of(v: Option<&Bson>) -> Option<i64> {
    let n = match v? {
        Bson::Int32(i) => i64::from(*i),
        Bson::Int64(i) => *i,
        Bson::Double(f) if f.is_finite() && f.fract() == 0.0 => *f as i64,
        _ => return None,
    };
    (n.unsigned_abs() <= JS_MAX_SAFE_INTEGER).then_some(n)
}

fn add(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a?.checked_add(b?).filter(|n| *n <= JS_MAX_SAFE_INTEGER)
}

/// What one key of an index says of its kind: a number is an ordered key (`wildcard` on a
/// `$**` path), a string is the kind (`text` for the `_fts` key of a text index).
fn key_kind(field: &str, v: &Bson) -> String {
    match v {
        Bson::Int32(_) | Bson::Int64(_) | Bson::Double(_) | Bson::Decimal128(_) => {
            if field == "$**" || field.ends_with(".$**") {
                "wildcard".into()
            } else {
                "regular".into()
            }
        }
        Bson::String(s) => cut_chars(s, MAX_KIND_CHARS).0,
        _ => "other".into(),
    }
}

/// The kind of an index from its key document: its one kind, or `compound (<kinds>)` when
/// its keys mix kinds (in key order, each once).
pub(crate) fn index_kind(keys: &Document) -> String {
    let mut kinds: Vec<String> = Vec::new();
    for (field, v) in keys {
        // A text index lists `_fts: "text", _ftsx: 1` for its text fields.
        if field == "_ftsx" {
            continue;
        }
        let kind = key_kind(field, v);
        if !kinds.contains(&kind) {
            kinds.push(kind);
        }
    }
    match kinds.as_slice() {
        [] => "regular".into(),
        [one] => one.clone(),
        many => format!("compound ({})", many.join(", ")),
    }
}

/// One-line JSON of an index's document, bounded.
fn index_json(d: Document) -> (String, bool) {
    relaxed_bounded(Bson::Document(d), MAX_INDEX_JSON_BYTES, Layout::OneLine)
}

/// An index of `listIndexes` (its size and usage are added later), and its full name.
fn index_of(mut spec: Document) -> (String, IndexInfoDoc) {
    let full = match spec.get("name") {
        Some(Bson::String(s)) => s.clone(),
        _ => String::new(),
    };
    let (name, mut cut) = cut_chars(&full, MAX_NAME_CHARS);
    let keys = match spec.remove("key") {
        Some(Bson::Document(d)) => d,
        _ => Document::new(),
    };
    let kind = index_kind(&keys);
    let (keys_ejson, keys_cut) = index_json(keys);
    cut |= keys_cut;
    let mut json = |key: &str| match spec.remove(key) {
        Some(Bson::Document(d)) => {
            let (text, was_cut) = index_json(d);
            cut |= was_cut;
            Some(text)
        }
        _ => None,
    };
    let partial_filter_ejson = json("partialFilterExpression");
    let collation_ejson = json("collation");
    let info = IndexInfoDoc {
        id_index: full == "_id_",
        name,
        keys_ejson,
        kind,
        unique: flag(spec.get("unique")),
        sparse: flag(spec.get("sparse")),
        hidden: flag(spec.get("hidden")),
        ttl_seconds: seconds_of(spec.get("expireAfterSeconds")),
        partial_filter_ejson,
        collation_ejson,
        size_bytes: None,
        ops: None,
        since: None,
        cut,
    };
    (full, info)
}

/// The statistics of one `$collStats` document (one shard), and its index sizes by name.
fn coll_stats_of(d: &Document) -> (CollStats, HashMap<String, Option<u64>>) {
    let empty = Document::new();
    let s = d.get_document("storageStats").unwrap_or(&empty);
    let stats = CollStats {
        count: count_of(s.get("count")),
        size: count_of(s.get("size")),
        avg_obj_size: count_of(s.get("avgObjSize")),
        storage_size: count_of(s.get("storageSize")),
        nindexes: count_of(s.get("nindexes")),
        total_index_size: count_of(s.get("totalIndexSize")),
        capped: flag(s.get("capped")),
    };
    let sizes = s
        .get_document("indexSizes")
        .map(|sizes| {
            sizes
                .iter()
                .map(|(name, v)| (name.clone(), count_of(Some(v))))
                .collect()
        })
        .unwrap_or_default();
    (stats, sizes)
}

/// The statistics of every shard, summed; a number one shard lacks is `None`.
fn sum_stats(docs: &[Document]) -> (CollStats, HashMap<String, Option<u64>>) {
    let mut shards = docs.iter().map(coll_stats_of);
    let Some((mut total, mut sizes)) = shards.next() else {
        return (CollStats::default(), HashMap::new());
    };
    let mut several = false;
    for (stats, shard_sizes) in shards {
        several = true;
        total.count = add(total.count, stats.count);
        total.size = add(total.size, stats.size);
        total.storage_size = add(total.storage_size, stats.storage_size);
        total.total_index_size = add(total.total_index_size, stats.total_index_size);
        total.nindexes = match (total.nindexes, stats.nindexes) {
            (Some(a), Some(b)) => Some(a.max(b)),
            _ => None,
        };
        total.capped |= stats.capped;
        for (name, size) in sizes.iter_mut() {
            *size = add(*size, shard_sizes.get(name).copied().flatten());
        }
    }
    if several {
        total.avg_obj_size = match (total.size, total.count) {
            (Some(size), Some(count)) if count > 0 => Some(size / count),
            _ => None,
        };
    }
    (total, sizes)
}

/// The usage of each index by name, summed over the shards: accesses and the earliest
/// moment counting started.
fn usage_of(docs: &[Document]) -> HashMap<String, (Option<u64>, Option<i64>)> {
    let mut out: HashMap<String, (Option<u64>, Option<i64>)> = HashMap::new();
    for d in docs {
        let Ok(name) = d.get_str("name") else {
            continue;
        };
        let empty = Document::new();
        let accesses = d.get_document("accesses").unwrap_or(&empty);
        let ops = count_of(accesses.get("ops"));
        let since = match accesses.get("since") {
            Some(Bson::DateTime(t)) => Some(t.timestamp_millis()),
            _ => None,
        };
        out.entry(name.to_string())
            .and_modify(|(o, s)| {
                *o = add(*o, ops);
                *s = match (*s, since) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            })
            .or_insert((ops, since));
    }
    out
}

/// The raw documents of one part, and whether the server had more than were read.
type Docs = (Vec<RawDocumentBuf>, bool);

/// One part as read: its documents, or why it is missing.
type PartRead = Result<Docs, Unavailable>;

/// `raws` decoded, or why the part cannot be shown.
fn decoded(part: InfoPart, raws: Vec<RawDocumentBuf>) -> Result<Vec<Document>, Unavailable> {
    raws.iter()
        .map(|raw| decode(raw))
        .collect::<Result<_, _>>()
        .map_err(|e| Unavailable {
            part,
            refused: false,
            message: short(&format!("the server's answer cannot be read: {e}")),
        })
}

/// A part whose documents are statistics: all of them, or the part is left out.
fn stats_docs(part: InfoPart, read: PartRead) -> Result<Vec<Document>, Unavailable> {
    let (raws, more) = read?;
    if more {
        return Err(Unavailable {
            part,
            refused: false,
            message: format!(
                "the server sent more statistics than TableMax reads ({MAX_STATS_DOCS} documents)"
            ),
        });
    }
    decoded(part, raws)
}

/// The `listCollections` entry of a collection or view, as read.
enum Listed {
    Spec(RawDocumentBuf),
    Missing(Unavailable),
}

/// What [`CollectionInfo`] says of `spec` (a `listCollections` entry), with no index and
/// no statistics yet, and whether its options say it is capped.
fn info_of_spec(spec: Document) -> (CollectionInfo, bool) {
    let view = matches!(spec.get_str("type"), Ok("view"));
    let mut options = match spec.get("options") {
        Some(Bson::Document(d)) => d.clone(),
        _ => Document::new(),
    };
    // Kept for the statistics, which may not say it.
    let capped = flag(options.get("capped"));
    let mut text = |key: &str| match options.remove(key) {
        Some(Bson::String(s)) => Some(short(&s)),
        _ => None,
    };
    let validation_level = text("validationLevel");
    let validation_action = text("validationAction");
    let view_on = text("viewOn");
    let indented = |v: Bson| relaxed_bounded(v, MAX_JSON_BYTES, Layout::Indented);
    let (validator_ejson, validator_cut) = match options.remove("validator") {
        Some(Bson::Document(d)) if d.is_empty() => (None, false),
        Some(v) => {
            let (t, cut) = indented(v);
            (Some(t), cut)
        }
        None => (None, false),
    };
    let (pipeline_ejson, pipeline_cut) = match options.remove("pipeline") {
        Some(v) => {
            let (t, cut) = indented(v);
            (Some(t), cut)
        }
        None => (None, false),
    };
    let (options_ejson, options_cut) = indented(Bson::Document(options));
    let info = CollectionInfo {
        kind: if view {
            ObjectKind::View
        } else {
            ObjectKind::Table
        },
        stats: None,
        indexes: Vec::new(),
        indexes_capped: false,
        validator_ejson,
        validator_cut,
        validation_level,
        validation_action,
        options_ejson,
        options_cut,
        view_on,
        pipeline_ejson,
        pipeline_cut,
        unavailable: Vec::new(),
    };
    (info, capped)
}

/// The whole [`CollectionInfo`] from what each command gave (`None`: not asked, for a
/// view). Decoding and writing JSON happen here, off the async runtime.
fn build_info(
    listed: Listed,
    indexes: Option<PartRead>,
    stats: Option<PartRead>,
    usage: Option<PartRead>,
) -> CollectionInfo {
    let mut missing = Vec::new();
    let (mut info, capped) = match listed {
        Listed::Spec(raw) => match decode(&raw) {
            Ok(spec) => info_of_spec(spec),
            Err(e) => {
                missing.push(Unavailable {
                    part: InfoPart::Options,
                    refused: false,
                    message: short(&format!("the server's answer cannot be read: {e}")),
                });
                info_of_spec(Document::new())
            }
        },
        Listed::Missing(why) => {
            missing.push(why);
            info_of_spec(Document::new())
        }
    };
    if !missing.is_empty() {
        // No options were read: none is shown, not "{}".
        info.options_ejson = String::new();
    }
    let mut names = Vec::new();
    if let Some(read) = indexes {
        match read.and_then(|(raws, more)| Ok((decoded(InfoPart::Indexes, raws)?, more))) {
            Ok((specs, more)) => {
                info.indexes_capped = more;
                for spec in specs {
                    let (full, index) = index_of(spec);
                    names.push(full);
                    info.indexes.push(index);
                }
            }
            Err(why) => missing.push(why),
        }
    }
    if let Some(read) = stats {
        match stats_docs(InfoPart::Stats, read) {
            Ok(docs) => {
                let (mut stats, sizes) = sum_stats(&docs);
                for (name, index) in names.iter().zip(info.indexes.iter_mut()) {
                    index.size_bytes = sizes.get(name).copied().flatten();
                }
                stats.capped |= capped;
                info.stats = Some(stats);
            }
            Err(why) => missing.push(why),
        }
    }
    if let Some(read) = usage {
        match stats_docs(InfoPart::IndexUsage, read) {
            Ok(docs) => {
                let usage = usage_of(&docs);
                for (name, index) in names.iter().zip(info.indexes.iter_mut()) {
                    if let Some((ops, since)) = usage.get(name) {
                        index.ops = *ops;
                        index.since = since.and_then(iso_millis);
                    }
                }
            }
            Err(why) => missing.push(why),
        }
    }
    info.unavailable = missing;
    info
}

/// The statistics of a database from its `dbStats` reply.
pub(crate) fn db_stats_of(reply: &Document) -> DbStats {
    DbStats {
        collections: count_of(reply.get("collections")),
        data_size: count_of(reply.get("dataSize")),
        storage_size: count_of(reply.get("storageSize")),
        indexes: count_of(reply.get("indexes")),
    }
}

// ---- Errors ----

/// A failure that is the connection's, not the part's: it fails the call.
fn is_network(e: &mongodb::error::Error) -> bool {
    use mongodb::error::ErrorKind as K;
    matches!(
        e.kind.as_ref(),
        K::Io(_)
            | K::ServerSelection { .. }
            | K::ConnectionPoolCleared { .. }
            | K::DnsResolve { .. }
            | K::ProxyConnect { .. }
            | K::Shutdown
    )
}

/// Why `part` of `obj` is missing after `e`: refused (`Unauthorized`) or failed. An `Err`
/// when the connection failed or `obj` does not exist: the call fails.
fn degrade(
    obj: &ObjectRef,
    part: InfoPart,
    e: &mongodb::error::Error,
    max_time: Duration,
) -> AppResult<Unavailable> {
    use mongodb::error::ErrorKind as K;
    if is_network(e) {
        return Err(map_error(e, true));
    }
    Ok(match e.kind.as_ref() {
        K::Command(c) if c.code == NAMESPACE_NOT_FOUND => return Err(not_found(obj)),
        K::Command(c) if c.code == UNAUTHORIZED => Unavailable {
            part,
            refused: true,
            message: short(&unauthorized_message(&c.message)),
        },
        _ => Unavailable {
            part,
            refused: false,
            message: short(&read_error(e, max_time).message),
        },
    })
}

/// The message of a server that did not answer by the client's deadline.
fn no_answer(max_time: Duration) -> String {
    format!(
        "the server did not answer within {} s",
        (max_time + ANSWER_GRACE).as_secs()
    )
}

/// At most `max` documents and [`MAX_PART_BYTES`] of `cursor`, and whether it had more.
async fn drain<T>(mut cursor: Cursor<T>, max: usize) -> mongodb::error::Result<Docs> {
    let mut out = Vec::new();
    let mut bytes = 0_usize;
    while cursor.advance().await? {
        let raw = cursor.current();
        bytes += raw.as_bytes().len();
        if out.len() >= max || (!out.is_empty() && bytes > MAX_PART_BYTES) {
            // The cursor is dropped (killed) here: the rest is never fetched.
            return Ok((out, true));
        }
        out.push(raw.to_raw_document_buf());
    }
    Ok((out, false))
}

/// Runs the read of `part` within the client's deadline: its documents, or why it is
/// missing (`Err` when the connection failed).
async fn read_part<F>(
    obj: &ObjectRef,
    part: InfoPart,
    max_time: Duration,
    read: F,
) -> AppResult<PartRead>
where
    F: Future<Output = mongodb::error::Result<Docs>>,
{
    match tokio::time::timeout(max_time + ANSWER_GRACE, read).await {
        Ok(Ok(docs)) => Ok(Ok(docs)),
        Ok(Err(e)) => degrade(obj, part, &e, max_time).map(Err),
        Err(_) => Ok(Err(Unavailable {
            part,
            refused: false,
            message: no_answer(max_time),
        })),
    }
}

impl MongoSession {
    /// The `listCollections` entry of `name`: `NotFound` when there is none, `Missing`
    /// when the account may not list collections (or the server failed to).
    async fn listed(
        &self,
        db: &Database,
        obj: &ObjectRef,
        max_time: Duration,
    ) -> AppResult<Listed> {
        let name = collection_name(obj)?;
        let mut list = db.run_cursor_command(list_collections_command(name, max_time));
        if let Some(criteria) = self.client.selection_criteria() {
            list = list.selection_criteria(criteria.clone());
        }
        let read = async {
            let cursor = list.await?;
            drain(cursor, 1).await
        };
        match read_part(obj, InfoPart::Options, max_time, read).await? {
            Ok((mut raws, _)) => raws.pop().map(Listed::Spec).ok_or_else(|| not_found(obj)),
            Err(why) => Ok(Listed::Missing(why)),
        }
    }

    /// The structure of `obj` ([`CollectionInfo`]); see the module's documentation.
    pub(super) async fn read_collection_info(&self, obj: &ObjectRef) -> AppResult<CollectionInfo> {
        let name = collection_name(obj)?.to_string();
        if let Some(db) = obj.schema.as_deref() {
            database_name(db)?;
        }
        let db = self.db_of(obj)?;
        let max_time = Duration::from_millis(INFO_MAX_TIME_MS);
        self.run_read(obj, async {
            let listed = self.listed(&db, obj, max_time).await?;
            let view =
                matches!(&listed, Listed::Spec(raw) if matches!(raw.get_str("type"), Ok("view")));
            if view {
                return deep(move || Ok(build_info(listed, None, None, None))).await;
            }
            let coll = db.collection::<Document>(&name);
            let indexes = read_part(obj, InfoPart::Indexes, max_time, async {
                let cursor = coll
                    .list_indexes()
                    .max_time(max_time)
                    .batch_size(MAX_INDEXES as u32 + 1)
                    .await?;
                drain(cursor, MAX_INDEXES).await
            });
            let stats = read_part(obj, InfoPart::Stats, max_time, async {
                let cursor = coll
                    .aggregate(coll_stats_pipeline())
                    .max_time(max_time)
                    .await?;
                drain(cursor, MAX_STATS_DOCS).await
            });
            let usage = read_part(obj, InfoPart::IndexUsage, max_time, async {
                let cursor = coll
                    .aggregate(index_stats_pipeline())
                    .max_time(max_time)
                    .await?;
                drain(cursor, MAX_STATS_DOCS).await
            });
            let (indexes, stats, usage) = tokio::join!(indexes, stats, usage);
            let (indexes, stats, usage) = (indexes?, stats?, usage?);
            deep(move || Ok(build_info(listed, Some(indexes), Some(stats), Some(usage)))).await
        })
        .await
    }

    /// The statistics of the database `name`; `None` when the account may not read them.
    pub(super) async fn read_database_stats(&self, name: &str) -> AppResult<Option<DbStats>> {
        let name = database_name(name)?;
        let scope = ObjectRef {
            schema: Some(name.to_string()),
            name: String::new(),
        };
        let db = self.client.database(name);
        let max_time = Duration::from_millis(INFO_MAX_TIME_MS);
        self.run_read(&scope, async {
            let mut command = db.run_command(db_stats_command(max_time));
            if let Some(criteria) = self.client.selection_criteria() {
                command = command.selection_criteria(criteria.clone());
            }
            match tokio::time::timeout(max_time + ANSWER_GRACE, async { command.await }).await {
                Ok(Ok(reply)) => Ok(Some(db_stats_of(&reply))),
                Ok(Err(e)) if super::is_unauthorized(&e) => Ok(None),
                Ok(Err(e)) => Err(read_error(&e, max_time)),
                Err(_) => Err(AppError::new(ErrorKind::Query, no_answer(max_time))),
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use mongodb::bson::{DateTime, Decimal128};
    use serde_json::json;

    use super::*;

    fn raw(d: Document) -> RawDocumentBuf {
        RawDocumentBuf::from_document(&d).unwrap()
    }

    fn got(docs: Vec<Document>) -> Option<PartRead> {
        Some(Ok((docs.into_iter().map(raw).collect(), false)))
    }

    fn refused(part: InfoPart) -> Option<PartRead> {
        Some(Err(Unavailable {
            part,
            refused: true,
            message: "not authorized on db to run this command (Unauthorized)".into(),
        }))
    }

    fn collection(options: Document) -> Listed {
        Listed::Spec(raw(doc! {
            "name": "c", "type": "collection", "options": options,
            "info": {"readOnly": false}, "idIndex": {"v": 2, "key": {"_id": 1}, "name": "_id_"},
        }))
    }

    fn index(name: &str, key: Document) -> Document {
        doc! {"v": 2, "key": key, "name": name}
    }

    #[test]
    fn sends_only_fixed_reads() {
        let max = Duration::from_millis(INFO_MAX_TIME_MS);
        // The exact commands, built from names only.
        assert_eq!(
            list_collections_command("odd.$name\u{e9}", max),
            doc! {"listCollections": 1, "filter": {"name": "odd.$name\u{e9}"}, "maxTimeMS": 60_000_i64}
        );
        assert_eq!(
            db_stats_command(max),
            doc! {"dbStats": 1, "scale": 1, "maxTimeMS": 60_000_i64}
        );
        assert_eq!(
            coll_stats_pipeline(),
            [doc! {"$collStats": {"storageStats": {}}}]
        );
        assert_eq!(index_stats_pipeline(), [doc! {"$indexStats": {}}]);
        // A name that looks like an operator stays a string to compare with.
        let filter = list_collections_command("{\"$where\": 1}", max);
        assert_eq!(
            filter
                .get_document("filter")
                .unwrap()
                .get_str("name")
                .unwrap(),
            "{\"$where\": 1}"
        );
        for stage in coll_stats_pipeline().iter().chain(&index_stats_pipeline()) {
            let text = format!("{stage:?}");
            for writer in ["$out", "$merge"] {
                assert!(!text.contains(writer), "{text}");
            }
        }
        // The module sends nothing else: each command through its builder, once.
        let source = include_str!("info.rs");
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
            ".watch(",
            ".find(",
            "run_raw_command",
            "map_reduce",
            "mapReduce",
        ] {
            assert!(!code.contains(api), "{api} in the structure reads");
        }
        for (api, n) in [
            // No other read: what a document read would send is not here.
            (".find_one(", 0),
            (".count_documents(", 0),
            (".distinct(", 0),
            (".list_collections()", 0),
            (".estimated_document_count(", 0),
            (".aggregate(", 2),
            // Each typed read carries the time limit (the commands carry `maxTimeMS` in
            // their documents, pinned above): listIndexes and the two aggregates.
            (".max_time(max_time)", 3),
            (".run_cursor_command(", 1),
            (".run_cursor_command(list_collections_command(", 1),
            (".run_command(", 1),
            (".run_command(db_stats_command(", 1),
            (".aggregate(coll_stats_pipeline())", 1),
            (".aggregate(index_stats_pipeline())", 1),
            (".list_indexes()", 1),
        ] {
            assert_eq!(code.matches(api).count(), n, "{api}");
        }
    }

    #[test]
    fn database_names_are_checked() {
        for bad in ["", "  ", "a\0b"] {
            let e = database_name(bad).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
        }
        for good in ["tablemax_test", "$external", "été", &"d".repeat(255)] {
            assert_eq!(database_name(good).unwrap(), good);
        }
    }

    #[test]
    fn index_kinds_come_from_the_keys() {
        let cases = [
            (doc! {"a": 1}, "regular"),
            (doc! {"a": 1, "b": -1}, "regular"),
            (
                doc! {"a": 1.0, "b": 1_i64, "c": Decimal128::from_bytes([0; 16])},
                "regular",
            ),
            (doc! {"_fts": "text", "_ftsx": 1}, "text"),
            (doc! {"loc": "2dsphere"}, "2dsphere"),
            (doc! {"loc": "2d"}, "2d"),
            (doc! {"h": "hashed"}, "hashed"),
            (doc! {"$**": 1}, "wildcard"),
            (doc! {"a.$**": 1}, "wildcard"),
            (
                doc! {"a": 1, "loc": "2dsphere"},
                "compound (regular, 2dsphere)",
            ),
            (
                doc! {"cat": 1, "_fts": "text", "_ftsx": 1},
                "compound (regular, text)",
            ),
            (doc! {"a": 1, "b.$**": 1}, "compound (regular, wildcard)"),
            (
                doc! {"a": "hashed", "b": 1, "c": -1},
                "compound (hashed, regular)",
            ),
            (doc! {"a": true}, "other"),
            (doc! {}, "regular"),
            (doc! {"a": "columnstore"}, "columnstore"),
        ];
        for (keys, kind) in cases {
            assert_eq!(index_kind(&keys), kind, "{keys}");
        }
        // A server's word is data: cut, never trusted to be short.
        let long = index_kind(&doc! {"a": "x".repeat(10_000)});
        assert_eq!(long.chars().count(), MAX_KIND_CHARS + 1);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn index_facts_keep_key_order_and_say_what_they_are() {
        let (full, i) = index_of(doc! {
            "v": 2, "key": {"z": 1, "a": -1, "m": 1}, "name": "z_1_a_-1_m_1",
            "unique": true, "sparse": 1, "hidden": true,
            "partialFilterExpression": {"qty": {"$gt": 5}, "a": {"$exists": true}},
            "collation": {"locale": "fr", "strength": 2},
        });
        assert_eq!(full, "z_1_a_-1_m_1");
        assert_eq!(i.keys_ejson, r#"{"z": 1, "a": -1, "m": 1}"#);
        assert_eq!(i.kind, "regular");
        assert!(i.unique && i.sparse && i.hidden && !i.id_index && !i.cut);
        assert_eq!(i.ttl_seconds, None);
        assert_eq!(
            i.partial_filter_ejson.as_deref(),
            Some(r#"{"qty": {"$gt": 5}, "a": {"$exists": true}}"#)
        );
        assert_eq!(
            i.collation_ejson.as_deref(),
            Some(r#"{"locale": "fr", "strength": 2}"#)
        );
        assert_eq!(
            (i.size_bytes, i.ops, i.since.as_deref()),
            (None, None, None)
        );

        let (_, id) = index_of(index("_id_", doc! {"_id": 1}));
        assert!(id.id_index && !id.unique && !id.sparse && !id.hidden);
        let (_, ttl) =
            index_of(doc! {"key": {"at": 1}, "name": "at_1", "expireAfterSeconds": 3600});
        assert_eq!(ttl.ttl_seconds, Some(3600));
        for (v, ttl) in [
            (Bson::Int64(7), Some(7)),
            (Bson::Double(30.0), Some(30)),
            (Bson::Double(1.5), None),
            (Bson::Double(f64::NAN), None),
            (Bson::String("60".into()), None),
            (Bson::Int64(i64::MAX), None),
        ] {
            let (_, i) =
                index_of(doc! {"key": {"at": 1}, "name": "t", "expireAfterSeconds": v.clone()});
            assert_eq!(i.ttl_seconds, ttl, "{v}");
        }
        // Wrong shapes are not a panic: no name, keys that are not a document.
        let (full, odd) = index_of(doc! {"key": "nope", "name": 5, "unique": "yes"});
        assert_eq!((full.as_str(), odd.name.as_str()), ("", ""));
        assert_eq!(
            (odd.keys_ejson.as_str(), odd.kind.as_str()),
            ("{}", "regular")
        );
        assert!(!odd.unique);
        // Long texts are cut and flagged.
        let name = "n".repeat(MAX_NAME_CHARS + 10);
        let (full, long) = index_of(doc! {
            "key": {"a": 1}, "name": name.as_str(),
            "partialFilterExpression": {"a": "x".repeat(MAX_INDEX_JSON_BYTES)},
        });
        assert_eq!(full, name, "matched to its statistics by its whole name");
        assert_eq!(long.name.chars().count(), MAX_NAME_CHARS + 1);
        assert!(long.cut);
        assert_eq!(
            long.partial_filter_ejson.unwrap().len(),
            MAX_INDEX_JSON_BYTES
        );
    }

    #[test]
    fn numbers_are_read_field_by_field() {
        for (v, n) in [
            (Bson::Int32(5), Some(5)),
            (Bson::Int64(5), Some(5)),
            (Bson::Double(5.4), Some(5)),
            (Bson::Int32(-1), None),
            (Bson::Int64(-1), None),
            (Bson::Double(-0.5), None),
            (Bson::Double(f64::NAN), None),
            (Bson::Double(f64::INFINITY), None),
            (Bson::Double(1e300), None),
            (
                Bson::Int64(JS_MAX_SAFE_INTEGER as i64),
                Some(JS_MAX_SAFE_INTEGER),
            ),
            (Bson::Int64(JS_MAX_SAFE_INTEGER as i64 + 1), None),
            (Bson::String("5".into()), None),
            (Bson::Null, None),
            (Bson::Document(doc! {"$numberLong": "5"}), None),
        ] {
            assert_eq!(count_of(Some(&v)), n, "{v}");
        }
        assert_eq!(count_of(None), None);
    }

    #[test]
    fn odd_statistics_replies_are_none_not_a_panic() {
        // Shapes other servers send: no storageStats, one of the wrong type, fields of the
        // wrong type, negative or huge values.
        for d in [
            doc! {},
            doc! {"storageStats": 5},
            doc! {"storageStats": {"count": "many", "size": -3, "avgObjSize": f64::NAN,
            "storageSize": Bson::Int64(i64::MAX), "nindexes": [], "totalIndexSize": null,
            "capped": "no", "indexSizes": 7}},
        ] {
            let (stats, sizes) = coll_stats_of(&d);
            assert_eq!(stats, CollStats::default(), "{d}");
            assert!(sizes.is_empty());
        }
        let (stats, sizes) = coll_stats_of(&doc! {"storageStats": {
            "count": 4, "size": 400.0, "avgObjSize": 100, "storageSize": 4096_i64,
            "nindexes": 2, "totalIndexSize": 8192, "capped": true,
            "indexSizes": {"_id_": 4096, "a_1": "x"},
        }});
        assert_eq!(
            stats,
            CollStats {
                count: Some(4),
                size: Some(400),
                avg_obj_size: Some(100),
                storage_size: Some(4096),
                nindexes: Some(2),
                total_index_size: Some(8192),
                capped: true,
            }
        );
        assert_eq!(sizes.get("_id_"), Some(&Some(4096)));
        assert_eq!(sizes.get("a_1"), Some(&None));
        // Usage: entries without a name are skipped, the rest read field by field.
        let usage = usage_of(&[
            doc! {"accesses": {"ops": 1}},
            doc! {"name": "a_1", "accesses": "x"},
            doc! {"name": "b_1", "accesses": {"ops": -1, "since": "yesterday"}},
        ]);
        assert_eq!(usage.len(), 2);
        assert_eq!(usage["a_1"], (None, None));
        assert_eq!(usage["b_1"], (None, None));
        // dbStats.
        assert_eq!(db_stats_of(&doc! {"ok": 1}), DbStats::default());
        assert_eq!(
            db_stats_of(
                &doc! {"collections": 3, "dataSize": 1024.0, "storageSize": -1,
                "indexes": "4", "views": 1}
            ),
            DbStats {
                collections: Some(3),
                data_size: Some(1024),
                storage_size: None,
                indexes: None,
            }
        );
    }

    #[test]
    fn shards_are_summed_and_joined_to_the_indexes_by_name() {
        let shard = |count: i32, size: i32, a: i32| {
            doc! {"shard": "s", "storageStats": {
                "count": count, "size": size, "avgObjSize": 1, "storageSize": size,
                "nindexes": 2, "totalIndexSize": 2 * a, "indexSizes": {"_id_": a, "a_1": a},
            }}
        };
        let since = |ms: i64| DateTime::from_millis(ms);
        let info = build_info(
            collection(doc! {}),
            got(vec![
                index("_id_", doc! {"_id": 1}),
                index("a_1", doc! {"a": 1}),
                index("gone", doc! {"g": 1}),
            ]),
            got(vec![shard(10, 1000, 100), shard(30, 3000, 300)]),
            got(vec![
                doc! {"name": "a_1", "accesses": {"ops": 5_i64, "since": since(2_000)}},
                doc! {"name": "a_1", "accesses": {"ops": 7_i64, "since": since(1_000)}},
                doc! {"name": "_id_", "accesses": {"ops": 0_i64, "since": since(0)}},
            ]),
        );
        assert!(info.unavailable.is_empty(), "{:?}", info.unavailable);
        assert_eq!(
            info.stats,
            Some(CollStats {
                count: Some(40),
                size: Some(4000),
                avg_obj_size: Some(100),
                storage_size: Some(4000),
                nindexes: Some(2),
                total_index_size: Some(800),
                capped: false,
            })
        );
        let facts: Vec<_> = info
            .indexes
            .iter()
            .map(|i| (i.name.as_str(), i.size_bytes, i.ops, i.since.as_deref()))
            .collect();
        assert_eq!(
            facts,
            [
                ("_id_", Some(400), Some(0), Some("1970-01-01T00:00:00.000Z")),
                ("a_1", Some(400), Some(12), Some("1970-01-01T00:00:01.000Z")),
                ("gone", None, None, None),
            ]
        );
    }

    #[test]
    fn a_refused_part_is_left_out_and_said_so() {
        // `reader`: everything but the index usage.
        let info = build_info(
            collection(doc! {"validator": {"$jsonSchema": {"required": ["a"]}},
            "validationLevel": "moderate", "validationAction": "warn"}),
            got(vec![index("_id_", doc! {"_id": 1})]),
            got(vec![
                doc! {"storageStats": {"count": 1, "indexSizes": {"_id_": 10}}},
            ]),
            refused(InfoPart::IndexUsage),
        );
        assert_eq!(info.kind, ObjectKind::Table);
        assert_eq!(info.indexes[0].size_bytes, Some(10));
        assert_eq!(info.indexes[0].ops, None, "unknown, never 0");
        assert_eq!(info.stats.as_ref().unwrap().count, Some(1));
        assert_eq!(info.unavailable.len(), 1);
        assert_eq!(info.unavailable[0].part, InfoPart::IndexUsage);
        assert!(info.unavailable[0].refused);
        assert_eq!(info.validation_level.as_deref(), Some("moderate"));
        assert_eq!(info.validation_action.as_deref(), Some("warn"));
        assert_eq!(
            info.validator_ejson.as_deref(),
            Some("{\n  \"$jsonSchema\": {\n    \"required\": [\n      \"a\"\n    ]\n  }\n}")
        );
        // The options shown apart are not repeated in the options.
        assert_eq!(info.options_ejson, "{}");

        // A user who may list nothing: every part said refused, none shown as empty.
        let info = build_info(
            Listed::Missing(Unavailable {
                part: InfoPart::Options,
                refused: true,
                message: "no".into(),
            }),
            refused(InfoPart::Indexes),
            refused(InfoPart::Stats),
            refused(InfoPart::IndexUsage),
        );
        assert_eq!(info.stats, None);
        assert!(info.indexes.is_empty());
        assert_eq!(info.options_ejson, "");
        let parts: Vec<_> = info
            .unavailable
            .iter()
            .map(|u| (u.part, u.refused))
            .collect();
        assert_eq!(
            parts,
            [
                (InfoPart::Options, true),
                (InfoPart::Indexes, true),
                (InfoPart::Stats, true),
                (InfoPart::IndexUsage, true),
            ]
        );
        // A part the server does not have is missing, not refused.
        let info = build_info(
            collection(doc! {}),
            got(vec![]),
            Some(Err(Unavailable {
                part: InfoPart::Stats,
                refused: false,
                message: "Unrecognized pipeline stage name: '$collStats' (Location40324)".into(),
            })),
            got(vec![]),
        );
        assert_eq!(info.stats, None);
        assert!(!info.unavailable[0].refused);
    }

    #[test]
    fn views_time_series_capped_and_clustered_say_what_they_are() {
        let view = build_info(
            Listed::Spec(raw(doc! {"name": "v", "type": "view", "options": {
                "viewOn": "orders", "pipeline": [{"$match": {"status": "paid"}}],
            }})),
            None,
            None,
            None,
        );
        assert_eq!(view.kind, ObjectKind::View);
        assert_eq!(view.view_on.as_deref(), Some("orders"));
        assert_eq!(
            view.pipeline_ejson.as_deref(),
            Some("[\n  {\n    \"$match\": {\n      \"status\": \"paid\"\n    }\n  }\n]")
        );
        assert_eq!((view.stats, view.indexes.len()), (None, 0));
        assert!(
            view.unavailable.is_empty(),
            "a view has no statistics: not missing"
        );
        assert_eq!(view.options_ejson, "{}");

        let series = build_info(
            Listed::Spec(raw(doc! {"name": "s", "type": "timeseries", "options": {
                "timeseries": {"timeField": "ts", "metaField": "m", "granularity": "seconds",
                    "bucketMaxSpanSeconds": 3600},
                "expireAfterSeconds": Bson::Int64(86_400),
            }})),
            got(vec![]),
            got(vec![
                doc! {"storageStats": {"timeseries": {"bucketCount": 3}}},
            ]),
            got(vec![]),
        );
        assert_eq!(series.kind, ObjectKind::Table);
        assert!(series.options_ejson.contains("\"timeField\": \"ts\""));
        assert!(
            series
                .options_ejson
                .contains("\"expireAfterSeconds\": 86400")
        );
        assert_eq!(series.stats.unwrap().count, None);

        let capped = build_info(
            collection(doc! {"capped": true, "size": 4096_i64, "max": 10}),
            got(vec![]),
            got(vec![doc! {"storageStats": {"count": 1}}]),
            got(vec![]),
        );
        assert!(
            capped.stats.unwrap().capped,
            "from the options when the stats do not say"
        );
        assert!(capped.options_ejson.contains("\"capped\": true"));

        let clustered = build_info(
            collection(doc! {"clusteredIndex": {"key": {"_id": 1}, "unique": true, "v": 2}}),
            got(vec![]),
            got(vec![]),
            got(vec![]),
        );
        assert!(clustered.options_ejson.contains("\"clusteredIndex\""));
        assert_eq!(clustered.stats, Some(CollStats::default()));

        // A listing entry of the wrong shape: nothing assumed.
        let odd = build_info(
            Listed::Spec(raw(doc! {"name": "o", "type": 5, "options": "x"})),
            got(vec![]),
            got(vec![]),
            got(vec![]),
        );
        assert_eq!(
            (odd.kind, odd.options_ejson.as_str()),
            (ObjectKind::Table, "{}")
        );
    }

    #[test]
    fn large_texts_and_lists_are_bounded() {
        let big = "x".repeat(2 * MAX_JSON_BYTES);
        let info = build_info(
            collection(
                doc! {"validator": {"a": big.as_str()}, "validationLevel": big.as_str(),
                "collation": {"locale": big.as_str()}},
            ),
            Some(Ok((
                (0..MAX_INDEXES)
                    .map(|i| raw(index(&format!("i{i}"), doc! {format!("f{i}"): 1})))
                    .collect(),
                true,
            ))),
            Some(Ok((vec![raw(doc! {})], true))),
            got(vec![]),
        );
        assert!(info.validator_cut);
        assert_eq!(info.validator_ejson.unwrap().len(), MAX_JSON_BYTES);
        assert!(info.options_cut);
        assert_eq!(info.options_ejson.len(), MAX_JSON_BYTES);
        assert_eq!(
            info.validation_level.unwrap().chars().count(),
            MAX_NAME_CHARS + 1
        );
        assert!(info.indexes_capped);
        assert_eq!(info.indexes.len(), MAX_INDEXES);
        // Statistics read in part are not shown summed in part.
        assert_eq!(info.stats, None);
        assert_eq!(info.unavailable[0].part, InfoPart::Stats);
        assert!(!info.unavailable[0].refused);
        // An answer nested deeper than the server allows: that part only.
        let mut deep_doc = doc! {};
        for _ in 0..250 {
            deep_doc = doc! {"a": deep_doc};
        }
        let info = build_info(
            collection(doc! {}),
            got(vec![index("deep", deep_doc)]),
            got(vec![]),
            got(vec![]),
        );
        assert!(info.indexes.is_empty());
        assert_eq!(info.unavailable[0].part, InfoPart::Indexes);
    }

    #[test]
    fn collection_info_wire_names() {
        // Mirrored by the CollectionInfo fixture of src/lib/types.shape.test.ts.
        let info = CollectionInfo {
            kind: ObjectKind::Table,
            stats: Some(CollStats {
                count: Some(4),
                size: Some(400),
                avg_obj_size: Some(100),
                storage_size: Some(4096),
                nindexes: Some(2),
                total_index_size: Some(8192),
                capped: false,
            }),
            indexes: vec![IndexInfoDoc {
                name: "a_1".into(),
                keys_ejson: r#"{"a": 1}"#.into(),
                kind: "regular".into(),
                unique: true,
                sparse: false,
                hidden: false,
                ttl_seconds: Some(60),
                partial_filter_ejson: None,
                collation_ejson: None,
                size_bytes: Some(4096),
                ops: None,
                since: None,
                id_index: false,
                cut: false,
            }],
            indexes_capped: false,
            validator_ejson: None,
            validator_cut: false,
            validation_level: Some("strict".into()),
            validation_action: None,
            options_ejson: "{}".into(),
            options_cut: false,
            view_on: None,
            pipeline_ejson: None,
            pipeline_cut: false,
            unavailable: vec![Unavailable {
                part: InfoPart::IndexUsage,
                refused: true,
                message: "no".into(),
            }],
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            json!({
                "kind": "table",
                "stats": {"count": 4, "size": 400, "avgObjSize": 100, "storageSize": 4096,
                    "nindexes": 2, "totalIndexSize": 8192, "capped": false},
                "indexes": [{"name": "a_1", "keysEjson": "{\"a\": 1}", "kind": "regular",
                    "unique": true, "sparse": false, "hidden": false, "ttlSeconds": 60,
                    "partialFilterEjson": null, "collationEjson": null, "sizeBytes": 4096,
                    "ops": null, "since": null, "idIndex": false, "cut": false}],
                "indexesCapped": false,
                "validatorEjson": null, "validatorCut": false,
                "validationLevel": "strict", "validationAction": null,
                "optionsEjson": "{}", "optionsCut": false,
                "viewOn": null, "pipelineEjson": null, "pipelineCut": false,
                "unavailable": [{"part": "indexUsage", "refused": true, "message": "no"}],
            })
        );
        assert_eq!(
            serde_json::to_value(DbStats {
                collections: Some(3),
                data_size: Some(10),
                storage_size: None,
                indexes: Some(4),
            })
            .unwrap(),
            json!({"collections": 3, "dataSize": 10, "storageSize": null, "indexes": 4})
        );
        assert_eq!(
            serde_json::to_value([
                InfoPart::Options,
                InfoPart::Indexes,
                InfoPart::Stats,
                InfoPart::IndexUsage
            ])
            .unwrap(),
            json!(["options", "indexes", "stats", "indexUsage"])
        );
    }
}
