//! Export of the documents a query selects (every one, or one page of the table view) as a
//! JSON array or as CSV, streamed: the file job (`transfer::documents`) writes the chunks
//! this sends.
//!
//! Read only, provably: the one command is the `find` of [`FindSpec`], the same builder the
//! page and its explain use (`query::read_window`, `explain::explain_command`), so the file
//! holds what the query selects in the order the grid shows. No aggregation, so no `$out` /
//! `$merge`; the query bar's text is parsed as data (`$where`, `$function`, `$accumulator`
//! refused). Before it, like a page, the session asks once per collection whether the
//! object is a plain collection (`MongoSession::plain_collection`: a `listCollections` of that
//! one name, kept for the session), which decides the `{_id: 1}` sort. A cancelled export
//! also sends `killSessions` of its own session (see Cancel below), which kills, never
//! writes. `tests::sends_only_the_find` pins every method this file calls (an allow-list).
//!
//! Streamed and bounded in bytes, never in documents: one cursor read in batches of at most
//! [`EXPORT_BATCH_DOCS`] documents (and the server's 16 MiB per batch), each document handed
//! to a writer thread with a deep stack while at most [`MAX_QUEUED_BYTES`] of BSON wait for
//! it, its text sent in chunks of at most [`CHUNK_BYTES`] through the caller's bounded
//! channel: a slow disk slows the reads down. One document's JSON value is built at a time
//! (a 16 MiB document costs a few times that while it is written).
//!
//! Time: the cursor's `maxTimeMS` is the query bar's when it gives one, else
//! [`EXPORT_MAX_TIME_MS`]; the server counts it over the `find` and its `getMore`s, not
//! while the export waits for the disk. The cursor is kept alive by its `getMore`s (no
//! `noCursorTimeout`). Cancel: dropping the export's future (the job's cancel, the
//! workspace closing, `out` closing) drops the cursor, which the driver kills on the
//! server (`killCursors`). That alone leaves a cursor open when the future is dropped
//! before the driver built the cursor, while the `find` runs or after it answered: the
//! server stops a `find` whose connection closed only if it notices in time
//! (`ClientDisconnect`), else it finishes it and opens the cursor, which no one kills
//! before the server's ten-minute idle timeout (#912). So the `find`
//! and its `getMore`s run in an explicit session of their own, and a future dropped before
//! the cursor is exhausted sends `killSessions` for it (`ExportSession`: the server kills
//! the session's operation in progress and closes its cursors; a user may always kill its
//! own sessions; the session goes back to the pool only once the kill is answered). The
//! kill goes to the server the `find` was sent to (#915), not wherever the read preference
//! would pick again. The kill is sent in the background: a `find` that answers before it
//! lands opens its cursor, which the kill then closes (#983). A server without sessions gets the `find` in no session, with only the
//! driver's `killCursors`.
//!
//! Formats. JSON: an array, one document per line, in relaxed or canonical Extended JSON
//! (canonical keeps every type: Int64, Decimal128, dates, ObjectId, binary read back as
//! they were). CSV (RFC 4180 through `transfer::formats::CsvEncoder`: comma, CRLF, quotes
//! doubled, a field with a comma, quote or line break quoted): a header of the chosen
//! top-level fields, in their order, then one record per document. A field is a top-level
//! name taken as it is (a `.` in it is part of the name, never a path); a sub-document or an
//! array is its relaxed Extended JSON on one line, a missing field or `null` an empty
//! field, a date ISO 8601, an ObjectId its hex, a UUID its text, other binary `0x<hex>`,
//! other types their canonical Extended JSON. Fields that are not among the chosen ones are
//! not written; the documents that had some are counted ([`ExportSummary`]). A text that a
//! spreadsheet would read as a formula (`=`, `+`, `-`, `@`…) is written as stored, as the
//! SQL export does (`transfer::formats`).

use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::time::Duration;

use mongodb::action::Find;
use mongodb::bson::spec::BinarySubtype;
use mongodb::bson::{Bson, Document, RawDocument, RawDocumentBuf, doc};
use mongodb::options::{SelectionCriteria, ServerAddress};
use mongodb::{ClientSession, Collection, Cursor, Database, ServerInfo, SessionCursor};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

use super::MongoSession;
use super::bson_value::{iso_millis, one_line};
use super::explain::clean_error;
use super::query::{
    DECODE_STACK_BYTES, DocumentQuery, FindSpec, MAX_COLUMNS, MAX_TIME_MS_LIMIT, collection_name,
    compile, decode, read_error, window,
};
use crate::driver::ObjectRef;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::transfer::formats::{CsvEncoder, CsvOptions, js_number_text};

/// Documents per batch of the export's cursor (the server also stops a batch at 16 MiB).
pub const EXPORT_BATCH_DOCS: u32 = 1000;
/// Most BSON read from the server and not written yet.
pub const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;
/// Most documents waiting for the writer (each also holds its bytes of the budget above).
const QUEUED_DOCS: usize = 1024;
/// Largest piece of text sent on the channel.
pub const CHUNK_BYTES: usize = 64 * 1024;
/// Most CSV columns: the table view's own cap.
pub const MAX_CSV_FIELDS: usize = MAX_COLUMNS;
/// `maxTimeMS` of the export's cursor when the query bar gives none: one hour of the
/// server's work, the bar's own maximum.
pub const EXPORT_MAX_TIME_MS: u64 = MAX_TIME_MS_LIMIT;

/// How long one `killSessions` of a cancelled export may take before it is sent again.
const KILL_SESSION_BOUND: Duration = Duration::from_secs(10);
/// Pause between two `killSessions` that got no answer.
const KILL_SESSION_RETRY: Duration = Duration::from_secs(5);
/// Longest a cancelled export's session is held out of the pool waiting for an answer.
const KILL_SESSION_HOLD: Duration = Duration::from_secs(31 * 60);

/// What is exported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ExportScope {
    /// Every document the query selects (within its own skip and limit).
    All {},
    /// The page of the table view: `limit` documents from `offset`, as `find_page` reads it.
    Page { offset: u64, limit: u32 },
}

/// How the documents are written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum DocExportFormat {
    JsonRelaxed {},
    JsonCanonical {},
    /// `fields`: the columns, top-level field names in file order (1 to
    /// [`MAX_CSV_FIELDS`], each once).
    Csv {
        fields: Vec<String>,
    },
}

/// What an export wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExportSummary {
    pub documents: u64,
    /// CSV: documents with a field that is not a column (not in the file).
    pub documents_with_other_fields: u64,
}

/// Where an export sends its text.
pub type ChunkSender = mpsc::Sender<Vec<u8>>;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "export cancelled")
}

/// Refuses a format the writer cannot honour, before anything is read.
pub fn check_format(format: &DocExportFormat) -> AppResult<()> {
    if let DocExportFormat::Csv { fields } = format {
        if fields.is_empty() {
            return Err(invalid("choose at least one field for the CSV columns"));
        }
        if fields.len() > MAX_CSV_FIELDS {
            return Err(invalid(format!(
                "a CSV export has at most {MAX_CSV_FIELDS} columns"
            )));
        }
        let mut seen = HashSet::new();
        if !fields.iter().all(|f| seen.insert(f.as_str())) {
            return Err(invalid("a field is chosen twice for the CSV columns"));
        }
    }
    Ok(())
}

/// The bytes of a binary value as `0x` and lowercase hex digits.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("0x");
    for b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 15)] as char);
    }
    out
}

/// The text of a CSV field for the value of a field (`None`: the document has no such
/// field). See the module's documentation.
pub(crate) fn csv_text(v: Option<&Bson>) -> Cow<'_, str> {
    let Some(v) = v else {
        return Cow::Borrowed("");
    };
    match v {
        Bson::Null => Cow::Borrowed(""),
        Bson::String(s) => Cow::Borrowed(s.as_str()),
        Bson::Boolean(b) => Cow::Borrowed(if *b { "true" } else { "false" }),
        Bson::Int32(i) => Cow::Owned(i.to_string()),
        Bson::Int64(i) => Cow::Owned(i.to_string()),
        Bson::Double(f) => Cow::Owned(js_number_text(*f)),
        Bson::Decimal128(d) => Cow::Owned(d.to_string()),
        Bson::ObjectId(id) => Cow::Owned(id.to_hex()),
        Bson::DateTime(d) => match iso_millis(d.timestamp_millis()) {
            Some(iso) => Cow::Owned(iso),
            None => Cow::Owned(one_line(&v.clone().into_canonical_extjson())),
        },
        Bson::Binary(b) if b.subtype == BinarySubtype::Uuid => match b.to_uuid() {
            Ok(u) => Cow::Owned(u.to_string()),
            Err(_) => Cow::Owned(hex(&b.bytes)),
        },
        Bson::Binary(b) => Cow::Owned(hex(&b.bytes)),
        Bson::Document(_) | Bson::Array(_) => {
            Cow::Owned(one_line(&v.clone().into_relaxed_extjson()))
        }
        _ => Cow::Owned(one_line(&v.clone().into_canonical_extjson())),
    }
}

/// An `io::Write` that sends what it is given in chunks of at most [`CHUNK_BYTES`], waiting
/// while the channel is full (from the writer thread, never the async runtime). A closed
/// channel is `BrokenPipe`.
struct Chunks {
    buf: Vec<u8>,
    out: ChunkSender,
}

impl Chunks {
    fn new(out: ChunkSender) -> Self {
        Self {
            buf: Vec::with_capacity(CHUNK_BYTES),
            out,
        }
    }

    fn send(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let chunk = std::mem::replace(&mut self.buf, Vec::with_capacity(CHUNK_BYTES));
        self.out
            .blocking_send(chunk)
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

impl Write for Chunks {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len() >= CHUNK_BYTES {
            self.send()?;
        }
        let n = data.len().min(CHUNK_BYTES - self.buf.len());
        self.buf.extend_from_slice(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()
    }
}

/// A write to the channel failed: the reader went away.
fn gone(_: io::Error) -> AppError {
    cancelled()
}

/// The writer of one format.
enum DocWriter {
    Json {
        canonical: bool,
        first: bool,
    },
    Csv {
        fields: Vec<String>,
        names: HashSet<String>,
        encoder: CsvEncoder,
    },
}

impl DocWriter {
    fn new(format: &DocExportFormat) -> Self {
        match format {
            DocExportFormat::JsonRelaxed {} => DocWriter::Json {
                canonical: false,
                first: true,
            },
            DocExportFormat::JsonCanonical {} => DocWriter::Json {
                canonical: true,
                first: true,
            },
            DocExportFormat::Csv { fields } => DocWriter::Csv {
                names: fields.iter().cloned().collect(),
                fields: fields.clone(),
                encoder: CsvEncoder::new(CsvOptions::default()),
            },
        }
    }

    fn start(&self, w: &mut Chunks) -> io::Result<()> {
        match self {
            DocWriter::Json { .. } => w.write_all(b"["),
            DocWriter::Csv {
                fields, encoder, ..
            } => w.write_all(encoder.header(fields).as_bytes()),
        }
    }

    /// Writes `doc`; true when it has fields that are not written (CSV).
    fn document(&mut self, w: &mut Chunks, doc: Document) -> io::Result<bool> {
        match self {
            DocWriter::Json { canonical, first } => {
                w.write_all(if *first { b"\n" } else { b",\n" })?;
                *first = false;
                let value = if *canonical {
                    Bson::Document(doc).into_canonical_extjson()
                } else {
                    Bson::Document(doc).into_relaxed_extjson()
                };
                serde_json::to_writer(&mut *w, &value).map_err(io::Error::other)?;
                Ok(false)
            }
            DocWriter::Csv {
                fields,
                names,
                encoder,
            } => {
                let texts: Vec<Cow<'_, str>> =
                    fields.iter().map(|f| csv_text(doc.get(f))).collect();
                let mut record = String::new();
                encoder.write_record(&mut record, &texts);
                w.write_all(record.as_bytes())?;
                Ok(doc.keys().any(|k| !names.contains(k)))
            }
        }
    }

    fn end(&self, w: &mut Chunks) -> io::Result<()> {
        match self {
            DocWriter::Json { first: true, .. } => w.write_all(b"]\n"),
            DocWriter::Json { .. } => w.write_all(b"\n]\n"),
            DocWriter::Csv { .. } => Ok(()),
        }
    }
}

/// What the read hands to the writer thread.
enum Item {
    /// A document, holding its bytes of the [`MAX_QUEUED_BYTES`] budget until written.
    Doc(RawDocumentBuf, OwnedSemaphorePermit),
    /// The cursor is exhausted: finish the file.
    End,
}

/// The writer thread: every document it receives, then the end of the file on
/// [`Item::End`]. The channel closing before it means the export was abandoned
/// (`Cancelled`): nothing more is written.
fn write_all(
    format: &DocExportFormat,
    mut rx: mpsc::Receiver<Item>,
    out: ChunkSender,
    written: &AtomicU64,
) -> AppResult<ExportSummary> {
    let mut w = Chunks::new(out);
    let mut writer = DocWriter::new(format);
    let mut summary = ExportSummary::default();
    writer.start(&mut w).map_err(gone)?;
    loop {
        match rx.blocking_recv() {
            Some(Item::Doc(raw, room)) => {
                let doc = decode(&raw).map_err(|e| {
                    AppError::new(
                        ErrorKind::Query,
                        format!(
                            "document {} cannot be read: {e}",
                            summary.documents.saturating_add(1)
                        ),
                    )
                })?;
                drop(raw);
                if writer.document(&mut w, doc).map_err(gone)? {
                    summary.documents_with_other_fields += 1;
                }
                drop(room);
                summary.documents += 1;
                written.store(summary.documents, SeqCst);
            }
            Some(Item::End) => {
                writer.end(&mut w).map_err(gone)?;
                w.flush().map_err(gone)?;
                return Ok(summary);
            }
            None => return Err(cancelled()),
        }
    }
}

/// Runs [`write_all`] on a thread of its own with a deep stack (as `query::deep`).
async fn writer_thread(
    format: DocExportFormat,
    rx: mpsc::Receiver<Item>,
    out: ChunkSender,
    written: Arc<AtomicU64>,
) -> AppResult<ExportSummary> {
    let (tx, done) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("mongo-export".into())
        .stack_size(DECODE_STACK_BYTES)
        .spawn(move || {
            let _ = tx.send(write_all(&format, rx, out, &written));
        })
        .map_err(|e| AppError::new(ErrorKind::Io, format!("cannot write the export: {e}")))?;
    done.await
        .map_err(|_| AppError::new(ErrorKind::Io, "writing the export failed"))?
}

/// The export's `find`, the one command it sends (the page's builder, its batch size).
fn find_of<'a>(coll: &'a Collection<RawDocumentBuf>, spec: &FindSpec) -> Find<'a, RawDocumentBuf> {
    coll.find(spec.filter.clone())
        .with_options(spec.find_options(EXPORT_BATCH_DOCS))
}

/// The server has no sessions (no `logicalSessionTimeoutMinutes`): the driver refuses an
/// explicit one before sending anything.
fn is_sessionless(e: &mongodb::error::Error) -> bool {
    matches!(
        e.kind.as_ref(),
        mongodb::error::ErrorKind::SessionsNotSupported
    )
}

/// The export's cursor, in its explicit session, or in none on a server without sessions.
/// The cursor is dropped before its session (field order).
enum ExportCursor {
    InSession(SessionCursor<RawDocumentBuf>, ExportSession),
    Plain(Cursor<RawDocumentBuf>),
}

impl ExportCursor {
    async fn advance(&mut self) -> mongodb::error::Result<bool> {
        match self {
            Self::InSession(cursor, session) => cursor.advance(session.get()).await,
            Self::Plain(cursor) => cursor.advance().await,
        }
    }

    fn current(&self) -> &RawDocument {
        match self {
            Self::InSession(cursor, _) => cursor.current(),
            Self::Plain(cursor) => cursor.current(),
        }
    }

    /// The cursor is exhausted: the server closed it itself, nothing to kill.
    fn exhausted(&mut self) {
        if let Self::InSession(_, session) = self {
            session.disarm();
        }
    }
}

/// The export's own server session. Dropped armed, that is when the export's future is
/// dropped (cancel) or the read ends before the cursor is exhausted, it sends `killSessions`
/// of its id in a task of its own: the server kills the session's operation in progress and
/// closes its cursors. That covers what the driver's own `killCursors` misses: a `find`
/// still running or answered, its cursor not built yet (#912).
///
/// The session goes back to the driver's pool (from which every implicit session of the
/// other reads is taken, most recent first) only once the kill's outcome is known
/// ([`kill_answered`]): a kill still on its way would otherwise stop an unrelated read that
/// took the same id. Without an answer (no reply within [`KILL_SESSION_BOUND`], a network
/// error) the kill is sent again until one comes, the session held all along; after
/// [`KILL_SESSION_HOLD`] it is let go, by then too old for the pool to keep it (the server's
/// default session timeout, 30 minutes) and far past any delayed kill. A client shut down
/// ends the wait at once.
///
/// The kill goes to the server selected for the session's latest operation, the `find` or
/// its `getMore`s (recorded by the driver before the command is sent, `TableMax (#915)` in
/// `vendor/mongodb`): with `secondary` / `nearest` on a replica set, or several `mongos`,
/// the read preference would pick again and could reach another member, which kills nothing
/// (#915). Address unknown (no operation was sent): the client's read preference, as before.
///
/// Limits: a kill that overtakes a `find` already written but not yet started on the server
/// (a sub-millisecond window) finds nothing to kill. When the pinned server cannot be selected
/// (it left the topology, is unreachable, or the `find` failed at connection checkout after
/// its server was selected) every kill fails, so it is sent again every
/// [`KILL_SESSION_BOUND`] + [`KILL_SESSION_RETRY`] (about 15 s) and the session is held out of
/// the pool up to [`KILL_SESSION_HOLD`] (31 min). A `find` the driver retried on another member
/// (a retryable read error) leaves the first member's operation, if it still runs, unkilled:
/// only the latest server is recorded.
struct ExportSession {
    admin: Database,
    session: Option<Box<ClientSession>>,
    armed: bool,
}

impl ExportSession {
    fn new(db: &Database, session: ClientSession) -> Self {
        Self {
            admin: db.client().database("admin"),
            session: Some(Box::new(session)),
            armed: true,
        }
    }

    fn get(&mut self) -> &mut ClientSession {
        self.session
            .as_deref_mut()
            .expect("the session is only taken when dropped")
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    /// The command sent for `lsid` (the session's id document, `{id: <UUID>}`).
    fn command(lsid: Document) -> Document {
        doc! { "killSessions": [lsid] }
    }
}

impl Drop for ExportSession {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if !self.armed {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let admin = self.admin.clone();
        let lsid = session.id().clone();
        let criteria = kill_criteria(
            session.tablemax_last_server().cloned(),
            admin.selection_criteria().cloned(),
        );
        runtime.spawn(async move {
            let held_since = tokio::time::Instant::now();
            loop {
                let mut kill = admin.run_command(ExportSession::command(lsid.clone()));
                if let Some(criteria) = criteria.clone() {
                    kill = kill.selection_criteria(criteria);
                }
                let answer = tokio::time::timeout(KILL_SESSION_BOUND, kill).await.ok();
                if answer.as_ref().is_some_and(kill_answered)
                    || held_since.elapsed() >= KILL_SESSION_HOLD
                {
                    break;
                }
                tokio::time::sleep(KILL_SESSION_RETRY).await;
            }
            drop(session);
        });
    }
}

/// Where a cancelled export's `killSessions` goes: exactly the server at `address` (the one
/// its session's last operation was sent to) when it is known, else `fallback` (the
/// client's read preference).
fn kill_criteria(
    address: Option<ServerAddress>,
    fallback: Option<SelectionCriteria>,
) -> Option<SelectionCriteria> {
    match address {
        Some(address) => Some(SelectionCriteria::Predicate(Arc::new(
            move |server: &ServerInfo| same_server(server.address(), &address),
        ))),
        None => fallback,
    }
}

/// Whether `candidate` is the server at `pinned` (the driver's own equality: same host, same
/// port, 27017 when none is written).
fn same_server(candidate: &ServerAddress, pinned: &ServerAddress) -> bool {
    candidate == pinned
}

/// Whether the outcome of a `killSessions` is known, so its session may go back to the
/// pool: the server answered (done, or refused it: nothing will be killed), or the client
/// is shut down (no pool to go back to). A network error leaves it unknown: the command may
/// have reached the server.
fn kill_answered(answer: &mongodb::error::Result<Document>) -> bool {
    use mongodb::error::ErrorKind as K;
    match answer {
        Ok(_) => true,
        Err(e) => matches!(e.kind.as_ref(), K::Command(_) | K::Shutdown),
    }
}

/// How the read of the cursor ended.
enum ReadEnd {
    /// Every document was handed over, then the end.
    Done,
    /// The writer stopped first: its own result says why.
    WriterGone,
}

impl MongoSession {
    /// See `DocumentSession::export` and the module's documentation.
    pub(super) async fn export_documents(
        &self,
        obj: &ObjectRef,
        q: &DocumentQuery,
        scope: ExportScope,
        format: &DocExportFormat,
        out: ChunkSender,
        written: Arc<AtomicU64>,
    ) -> AppResult<ExportSummary> {
        let name = collection_name(obj)?.to_string();
        check_format(format)?;
        let mut c = compile(q).await?;
        if q.max_time_ms.is_none() {
            c.max_time = Duration::from_millis(EXPORT_MAX_TIME_MS);
        }
        let db = self.db_of(obj)?;
        let format = format.clone();
        self.run(async move {
            let range = match scope {
                ExportScope::All {} => Some((c.skip, c.limit)),
                ExportScope::Page { offset, limit } => {
                    window(&c, offset, limit)?.map(|(skip, n)| (skip, Some(u64::from(n))))
                }
            };
            let spec = match range {
                Some((skip, limit)) => {
                    let by_id = self.plain_collection(&db, obj).await?;
                    Some(FindSpec::new(&c, by_id, skip, limit))
                }
                // A page past the query's limit: an empty file.
                None => None,
            };
            let (tx, rx) = mpsc::channel(QUEUED_DOCS);
            let room = Arc::new(Semaphore::new(MAX_QUEUED_BYTES));
            let failed = |e: mongodb::error::Error| read_error(&e, c.max_time);
            let read = async move {
                if let Some(spec) = spec {
                    let coll = db.collection::<RawDocumentBuf>(&name);
                    let session = db
                        .client()
                        .start_session()
                        .causal_consistency(false)
                        .await
                        .map_err(failed)?;
                    // Armed before the `find` is sent: see `ExportSession`.
                    let mut session = ExportSession::new(&db, session);
                    let mut cursor = match find_of(&coll, &spec).session(session.get()).await {
                        Ok(cursor) => ExportCursor::InSession(cursor, session),
                        Err(e) if is_sessionless(&e) => {
                            session.disarm();
                            drop(session);
                            ExportCursor::Plain(find_of(&coll, &spec).await.map_err(failed)?)
                        }
                        Err(e) => return Err(failed(e)),
                    };
                    while cursor.advance().await.map_err(failed)? {
                        let raw = cursor.current().to_raw_document_buf();
                        let need = raw.as_bytes().len().clamp(1, MAX_QUEUED_BYTES);
                        let held = room
                            .clone()
                            .acquire_many_owned(u32::try_from(need).unwrap_or(u32::MAX))
                            .await
                            .map_err(|_| cancelled())?;
                        if tx.send(Item::Doc(raw, held)).await.is_err() {
                            return Ok(ReadEnd::WriterGone);
                        }
                    }
                    cursor.exhausted();
                }
                Ok::<_, AppError>(match tx.send(Item::End).await {
                    Ok(()) => ReadEnd::Done,
                    Err(_) => ReadEnd::WriterGone,
                })
            };
            let (read, wrote) = tokio::join!(read, writer_thread(format, rx, out, written));
            match read? {
                ReadEnd::Done | ReadEnd::WriterGone => wrote,
            }
        })
        .await
        .map_err(clean_error)
    }
}

#[cfg(test)]
mod tests {
    use mongodb::bson::{Binary, DateTime, Decimal128, doc, oid::ObjectId};

    use super::*;

    /// Writes `docs` in `format` through the writer thread's code, as the export does.
    fn written(format: DocExportFormat, docs: Vec<Document>) -> (String, ExportSummary) {
        check_format(&format).unwrap();
        let (tx, rx) = mpsc::channel(docs.len() + 1);
        let room = Arc::new(Semaphore::new(MAX_QUEUED_BYTES));
        for d in docs {
            let raw = RawDocumentBuf::from_document(&d).unwrap();
            let held = room.clone().try_acquire_many_owned(1).unwrap();
            tx.try_send(Item::Doc(raw, held)).unwrap();
        }
        tx.try_send(Item::End).unwrap();
        let (out, mut chunks) = mpsc::channel(1);
        let count = AtomicU64::new(0);
        let thread = std::thread::spawn(move || write_all(&format, rx, out, &count));
        let mut text = Vec::new();
        while let Some(chunk) = chunks.blocking_recv() {
            assert!(chunk.len() <= CHUNK_BYTES);
            text.extend(chunk);
        }
        let summary = thread.join().unwrap().unwrap();
        (String::from_utf8(text).unwrap(), summary)
    }

    fn csv(fields: &[&str]) -> DocExportFormat {
        DocExportFormat::Csv {
            fields: fields.iter().map(|f| f.to_string()).collect(),
        }
    }

    /// Every method `export.rs` calls. The driver's: `collection`, `find`, `with_options`,
    /// `advance`, `current` (the cursor); `client`, `start_session`, `causal_consistency`,
    /// `session`, `id`, `tablemax_last_server` (the export's own session and its server);
    /// `database`, `selection_criteria`, `run_command` (its `killSessions`, #912), `address`
    /// (of a server it may go to, #915); the session's `plain_collection` (a cached
    /// `listCollections`), `run`, `db_of`. The rest are std / bson / tokio accessors.
    const ALLOWED_METHODS: &[&str] = &[
        "acquire_many_owned",
        "address",
        "advance",
        "all",
        "any",
        "as_bytes",
        "as_deref_mut",
        "as_ref",
        "as_str",
        "blocking_recv",
        "blocking_send",
        "causal_consistency",
        "clamp",
        "client",
        "clone",
        "cloned",
        "collect",
        "collection",
        "contains",
        "current",
        "database",
        "db_of",
        "disarm",
        "document",
        "elapsed",
        "end",
        "exhausted",
        "expect",
        "extend_from_slice",
        "find",
        "find_options",
        "flush",
        "get",
        "header",
        "id",
        "insert",
        "into",
        "into_canonical_extjson",
        "into_relaxed_extjson",
        "is_empty",
        "is_err",
        "is_none",
        "is_some_and",
        "iter",
        "keys",
        "len",
        "map",
        "map_err",
        "min",
        "name",
        "ok",
        "plain_collection",
        "push",
        "push_str",
        "run",
        "run_command",
        "saturating_add",
        "selection_criteria",
        "send",
        "session",
        "spawn",
        "stack_size",
        "start",
        "start_session",
        "store",
        "tablemax_last_server",
        "take",
        "timestamp_millis",
        "to_hex",
        "to_raw_document_buf",
        "to_string",
        "to_uuid",
        "unwrap_or",
        "with_options",
        "write_all",
        "write_record",
    ];

    #[test]
    fn a_session_goes_back_only_once_its_kill_is_answered() {
        use mongodb::error::{CommandError, Error, ErrorKind as K};
        let refused: CommandError = mongodb::bson::from_document(
            doc! {"code": 13, "codeName": "Unauthorized", "errmsg": "not authorized"},
        )
        .unwrap();
        assert!(kill_answered(&Ok(doc! {"ok": 1})));
        assert!(kill_answered(&Err(Error::from(K::Command(refused)))));
        assert!(kill_answered(&Err(Error::from(K::Shutdown))));
        // The command may have reached the server: hold the session.
        let lost = std::io::Error::new(std::io::ErrorKind::ConnectionReset, "reset");
        assert!(!kill_answered(&Err(Error::from(K::Io(Arc::new(lost))))));
        // Held past the server's default session timeout, the pool drops it.
        assert!(KILL_SESSION_HOLD > Duration::from_secs(30 * 60));
    }

    #[test]
    fn the_kill_goes_to_the_finds_server() {
        use mongodb::options::ReadPreference;
        let at = |s: &str| ServerAddress::parse(s).unwrap();
        let secondary: SelectionCriteria = ReadPreference::Secondary {
            options: Default::default(),
        }
        .into();
        // Known: a predicate, whatever the client's read preference.
        let pinned = kill_criteria(Some(at("db2.test:27018")), Some(secondary.clone()));
        assert!(matches!(pinned, Some(SelectionCriteria::Predicate(_))));
        let pinned = kill_criteria(Some(at("db2.test:27018")), None);
        assert!(matches!(pinned, Some(SelectionCriteria::Predicate(_))));
        // That predicate selects exactly the find's server.
        assert!(same_server(&at("db2.test:27018"), &at("db2.test:27018")));
        assert!(same_server(&at("db2.test"), &at("db2.test:27017")));
        assert!(!same_server(&at("db1.test:27018"), &at("db2.test:27018")));
        assert!(!same_server(&at("db2.test:27019"), &at("db2.test:27018")));
        // Unknown (nothing sent): the client's read preference, as before #915.
        assert_eq!(kill_criteria(None, Some(secondary.clone())), Some(secondary));
        assert!(kill_criteria(None, None).is_none());
    }

    #[test]
    fn sends_only_the_find() {
        let source = include_str!("export.rs");
        let code = &source[..source.find("#[cfg(test)]").unwrap()];
        assert_eq!(code.matches(".find(").count(), 1);
        assert_eq!(code.matches(".find(spec.filter.clone())").count(), 1);
        assert_eq!(code.matches(".with_options(spec.find_options(EXPORT_BATCH_DOCS))").count(), 1);
        // The other command: the cancelled export's `killSessions`.
        assert_eq!(code.matches(".run_command(").count(), 1);
        assert_eq!(code.matches(".run_command(ExportSession::command(lsid.clone()))").count(), 1);
        let lsid = doc! {"id": Binary { subtype: BinarySubtype::Uuid, bytes: vec![7; 16] }};
        assert_eq!(
            ExportSession::command(lsid.clone()),
            doc! {"killSessions": [lsid]}
        );
        // Every method the file calls is on this list: a new driver call fails here first.
        let called = crate::driver::mongo::explain::tests::method_calls(code);
        let allowed: std::collections::BTreeSet<String> =
            ALLOWED_METHODS.iter().map(|m| m.to_string()).collect();
        assert_eq!(called, allowed, "methods called by export.rs");
        // The export's options are the page's: only the batch size differs.
        let q = DocumentQuery {
            filter: "{a: 1}".into(),
            sort: "{b: -1}".into(),
            ..Default::default()
        };
        let spec = FindSpec::new(&q.compile().unwrap(), true, 3, None);
        let o = spec.find_options(EXPORT_BATCH_DOCS);
        assert_eq!(o.sort, Some(doc! {"b": -1}));
        assert_eq!((o.skip, o.limit), (Some(3), None));
        assert_eq!(o.batch_size, Some(EXPORT_BATCH_DOCS));
        assert_eq!(o.no_cursor_timeout, None);
    }

    #[test]
    fn json_canonical_round_trips_every_type() {
        let docs = vec![
            doc! {
                "_id": ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap(),
                "i32": 7, "i64": 9_007_199_254_740_993_i64, "f": 1.5, "nan": f64::NAN,
                "dec": "1234.5678E-3".parse::<Decimal128>().unwrap(),
                "at": DateTime::from_millis(1_700_000_000_123),
                "bin": Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 1, 255] },
                "nested": {"a": [1, {"b": null}], "é\u{202E}": "x\ny"},
            },
            doc! {"_id": "two", "s": "=SUM(A1)"},
        ];
        let (text, summary) = written(DocExportFormat::JsonCanonical {}, docs.clone());
        assert_eq!(summary.documents, 2);
        assert!(text.starts_with("[\n{"));
        assert!(text.ends_with("}\n]\n"));
        assert_eq!(text.lines().count(), 4, "one document per line: {text}");
        let values: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
        let back: Vec<Bson> = values
            .into_iter()
            .map(|v| Bson::try_from(v).unwrap())
            .collect();
        // NaN is not equal to itself: compared apart.
        let mut first = docs[0].clone();
        first.remove("nan");
        let mut got = back[0].as_document().unwrap().clone();
        assert!(matches!(got.remove("nan"), Some(Bson::Double(f)) if f.is_nan()));
        assert_eq!(got, first);
        // Key order is kept.
        assert_eq!(
            back[0].as_document().unwrap().keys().collect::<Vec<_>>(),
            docs[0].keys().collect::<Vec<_>>()
        );
        assert_eq!(back[1], Bson::Document(docs[1].clone()));
    }

    #[test]
    fn json_relaxed_and_empty() {
        let (text, _) = written(
            DocExportFormat::JsonRelaxed {},
            vec![doc! {"a": 1_i64, "d": DateTime::from_millis(0)}],
        );
        assert_eq!(
            text,
            "[\n{\"a\":1,\"d\":{\"$date\":\"1970-01-01T00:00:00Z\"}}\n]\n"
        );
        let (text, summary) = written(DocExportFormat::JsonCanonical {}, vec![]);
        assert_eq!(text, "[]\n");
        assert_eq!(summary.documents, 0);
        let (text, _) = written(csv(&["a", "b"]), vec![]);
        assert_eq!(text, "a,b\r\n");
    }

    #[test]
    fn csv_flattens_and_escapes() {
        let docs = vec![
            doc! {
                "_id": 1, "name": "a, \"quoted\"\nline", "tags": ["x", 2], "addr": {"city": "Lyon", "zip": 69001},
                "formula": "=1+1", "n": null, "big": 9_007_199_254_740_993_i64, "f": 0.1,
                "a.b": "dotted", "extra": true,
            },
            doc! {
                "_id": ObjectId::parse_str("65a1b2c3d4e5f60718293a4b").unwrap(),
                "at": DateTime::from_millis(1_700_000_000_123),
                "u": Binary { subtype: BinarySubtype::Uuid, bytes: vec![0x12; 16] },
                "bin": Binary { subtype: BinarySubtype::Generic, bytes: vec![0, 0xab] },
                "dec": Decimal128::from_bytes([0x30; 16]),
            },
        ];
        let fields = [
            "_id", "name", "tags", "addr", "formula", "n", "missing", "big", "f", "a.b", "at", "u",
            "bin",
        ];
        let (text, summary) = written(csv(&fields), docs);
        assert_eq!(summary.documents, 2);
        // The first has `extra`, the second `dec`: neither is a column.
        assert_eq!(summary.documents_with_other_fields, 2);
        let mut lines = text.split("\r\n");
        assert_eq!(
            lines.next().unwrap(),
            "_id,name,tags,addr,formula,n,missing,big,f,a.b,at,u,bin"
        );
        let rest: Vec<&str> = lines.collect();
        assert_eq!(
            rest[0],
            "1,\"a, \"\"quoted\"\"\nline\",\"[\"\"x\"\", 2]\",\"{\"\"city\"\": \"\"Lyon\"\", \"\"zip\"\": 69001}\",=1+1,,,9007199254740993,0.1,dotted,,,"
        );
        assert_eq!(
            rest[1],
            "65a1b2c3d4e5f60718293a4b,,,,,,,,,,2023-11-14T22:13:20.123Z,12121212-1212-1212-1212-121212121212,0x00ab"
        );
        assert_eq!(rest[2], "");
        assert_eq!(rest.len(), 3, "each record ends with CRLF");
    }

    #[test]
    fn formats_are_checked() {
        for (format, ok) in [
            (csv(&["a"]), true),
            (csv(&[]), false),
            (csv(&["a", "a"]), false),
            (
                DocExportFormat::Csv {
                    fields: (0..=MAX_CSV_FIELDS).map(|i| i.to_string()).collect(),
                },
                false,
            ),
            (DocExportFormat::JsonRelaxed {}, true),
        ] {
            assert_eq!(check_format(&format).is_ok(), ok, "{format:?}");
        }
    }

    #[test]
    fn large_documents_go_in_bounded_chunks() {
        let big = "é".repeat(400_000);
        let (text, _) = written(
            DocExportFormat::JsonRelaxed {},
            vec![doc! {"s": big.as_str()}],
        );
        assert!(text.contains(&big));
    }

    #[test]
    fn a_reader_that_goes_away_stops_the_writer() {
        let (tx, rx) = mpsc::channel(4);
        let room = Arc::new(Semaphore::new(MAX_QUEUED_BYTES));
        let raw = RawDocumentBuf::from_document(&doc! {"s": "x".repeat(CHUNK_BYTES * 3)}).unwrap();
        tx.try_send(Item::Doc(raw, room.try_acquire_many_owned(1).unwrap()))
            .unwrap();
        let (out, chunks) = mpsc::channel(1);
        drop(chunks);
        let count = AtomicU64::new(0);
        let e = write_all(&DocExportFormat::JsonRelaxed {}, rx, out, &count).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        // No end sent: the channel closing is an abandoned export, not a complete one.
        let (tx2, rx2) = mpsc::channel::<Item>(1);
        drop(tx2);
        let (out, mut chunks) = mpsc::channel(8);
        let e = write_all(&DocExportFormat::JsonRelaxed {}, rx2, out, &count).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        let mut sent = Vec::new();
        while let Ok(c) = chunks.try_recv() {
            sent.extend(c);
        }
        assert!(!sent.ends_with(b"]\n"));
        drop(tx);
    }

    #[test]
    fn export_wire_names() {
        // Mirrored by the DocExportRequest fixture of src/lib/types.shape.test.ts.
        let scope: ExportScope =
            serde_json::from_str(r#"{"kind":"page","offset":50,"limit":25}"#).unwrap();
        assert_eq!(
            scope,
            ExportScope::Page {
                offset: 50,
                limit: 25
            }
        );
        let all: ExportScope = serde_json::from_str(r#"{"kind":"all"}"#).unwrap();
        assert_eq!(all, ExportScope::All {});
        let f: DocExportFormat =
            serde_json::from_str(r#"{"kind":"csv","fields":["a","b.c"]}"#).unwrap();
        assert_eq!(f, csv(&["a", "b.c"]));
        for kind in ["jsonRelaxed", "jsonCanonical"] {
            assert!(
                serde_json::from_str::<DocExportFormat>(&format!(r#"{{"kind":"{kind}"}}"#)).is_ok()
            );
        }
        for bad in [
            r#"{"kind":"csv","fields":["a"],"path":"/tmp/x"}"#,
            r#"{"kind":"jsonRelaxed","path":"/tmp/x"}"#,
            r#"{"kind":"xml"}"#,
        ] {
            assert!(
                serde_json::from_str::<DocExportFormat>(bad).is_err(),
                "{bad}"
            );
        }
        assert!(serde_json::from_str::<ExportScope>(r#"{"kind":"all","limit":1}"#).is_err());
    }
}
