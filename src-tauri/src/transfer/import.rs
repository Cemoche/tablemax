//! CSV import into an existing table (plan `2026-12-08-tablemax-import-export-01.md`,
//! Task 10): the file chosen in the native open dialog, its preview, the SQL the
//! confirmation shows, and the import job.
//!
//! - **No path from the webview.** `import_csv_pick` opens the dialog from Rust; the chosen
//!   path stays here behind an opaque id bound to the workspace it was picked for
//!   ([`super::jobs::Transfers::remember_pick`], [`super::jobs::PICK_TTL`]). Every other
//!   command names that id and its workspace, and the window guard lets only the window that
//!   owns the workspace do so. Requests refuse unknown fields at every level.
//! - **Refused before anything** ([`prepare`]): a connection that cannot import, a view or
//!   an unknown table (`NotFound`), an empty mapping, an unknown, generated or repeated
//!   column, a field beyond the file's header, invalid read options, a NULL text above
//!   [`MAX_NULL_TEXT_CHARS`].
//! - **Safe mode before any connection** ([`start_import`]): every import writes, so on a
//!   connection whose mode confirms writes an unconfirmed request is refused with
//!   `ConfirmationRequired` (`"0"`) before a job is registered, a connection opened or the
//!   file read past its header.
//! - **One transaction, all or nothing** (`Session::insert_batches`, `driver::bulk`), on the
//!   job's own connection (`SessionManager::open_job_session_on`): a failure, a reader
//!   error or a cancel rolls everything back, and the failure names the file line (or the
//!   line range of a statement no single row of which fails). An interrupted `COMMIT` is
//!   reported as such (`bulk::outcome_unknown`): check the table.
//! - **Bounded memory.** The file is read in a blocking thread ([`read_file`]) through
//!   `CsvRecords` (records of at most `csv_in::MAX_RECORD_BYTES`, `csv_in::MAX_FIELDS`
//!   fields), its rows batched by `bulk::BulkBatcher` (at most `rows_per_batch` rows, closed
//!   once their text reaches `bulk::MAX_BATCH_BYTES`) into a channel of [`IMPORT_QUEUE`]
//!   batch: at most three batches are alive at once (one being built, one queued, one the
//!   driver writes), each under 4 MiB plus one record. The reader checks the job's cancel
//!   flag between records.
//! - **Values as written, checked where MySQL would change them.** Fields are bound as text
//!   (NULL for the NULL text); MySQL / MariaDB round `1.5` into an integer column and turn
//!   `'1'` into the byte 0x31 of a `BIT` column even in strict mode, so on those engines an
//!   integer column takes only an integer, a decimal column no more decimals than its
//!   scale, and a `BIT` column only `0x<hex>` ([`ValueRule`]). Such a refusal names the
//!   line and the column, never the value.
//! - **Messages without values** of our own; a database's own message (which may quote the
//!   refused value) is cut by `driver::bulk` to `bulk::MAX_MESSAGE_BYTES`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::csv_in::{self, CsvPreview, CsvReadOptions, CsvRecords, Record};
use super::export::{FinalEvent, Idle, failed, strict};
use super::jobs::{Job, JobGuard, JobKind, Throttle, Transfers};
use super::{EventSink, TransferEvent, TransferStart};
use crate::driver::bulk::{
    self, BulkBatcher, BulkColumn, BulkFailure, BulkItem, BulkRow, BulkTarget,
};
use crate::driver::dml::render_preview;
use crate::driver::meta::TableInfo;
use crate::driver::{AnySession, Dialect, ObjectKind, ObjectRef, Session};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{CLOSE_TIMEOUT, SessionManager};
use crate::safety::{self, StatementClass};

/// Rows a preview shows.
pub const PREVIEW_ROWS: usize = 100;
/// Longest NULL text, in characters (the export's bound).
pub const MAX_NULL_TEXT_CHARS: usize = super::export::MAX_NULL_TEXT_CHARS;
/// Batches the file reader may have ready ahead of the database.
pub const IMPORT_QUEUE: usize = 1;
/// A value longer than this is shortened in the SQL preview (display only).
pub const SQL_PREVIEW_VALUE_CHARS: usize = 1_000;
/// Characters of a column name quoted in a message.
const NAME_CHARS: usize = 64;

pub const NOT_IMPORTABLE: &str = "import is not supported by this connection";
pub const NO_MAPPING: &str = "choose at least one column to import";
pub const VIEW_TARGET: &str = "a view cannot be imported into: choose a table";

/// An import as the import window asks for it. No path: the file is the one picked under
/// the import id. Unknown fields are refused, at every level.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImportRequest {
    pub options: CsvReadOptions,
    /// A field equal to this text is NULL (empty: an empty field is NULL).
    pub null_text: String,
    pub target: ImportTarget,
    /// Which field of the file goes to which column; columns not listed get their default.
    pub mapping: Vec<ColumnMapping>,
}

/// Where the rows go.
#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum ImportTarget {
    /// A table that exists.
    Existing {
        #[serde(deserialize_with = "strict::object")]
        object: ObjectRef,
    },
}

/// The column `column` receives field `field` of each record (0 = the first).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ColumnMapping {
    pub column: String,
    pub field: usize,
}

/// A file picked for an import: its id (for the other import commands), its name (shown),
/// and a first preview with the detected options.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvPick {
    pub import_id: String,
    pub file_name: String,
    /// False when the encoding is a guess (Windows-1252 assumed: `csv_in::detect`).
    pub encoding_certain: bool,
    pub preview: CsvPreview,
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "import cancelled")
}

/// A name for a message: at most [`NAME_CHARS`] characters, controls replaced.
fn shown(name: &str) -> String {
    let mut out: String = name
        .chars()
        .take(NAME_CHARS)
        .map(|c| if c.is_control() { '_' } else { c })
        .collect();
    if name.chars().count() > NAME_CHARS {
        out.push('…');
    }
    out
}

/// The name of a picked file, for display.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The dialect of a connection an import can write to (`Session::insert_batches`).
fn importable_dialect(d: Dialect) -> AppResult<Dialect> {
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => Ok(d),
        Dialect::SqlServer | Dialect::ClickHouse => Err(invalid(NOT_IMPORTABLE)),
    }
}

fn importable(browse: &AnySession) -> AppResult<Dialect> {
    match browse {
        AnySession::Sql(s) => importable_dialect(s.dialect()),
        AnySession::Documents(_) | AnySession::KeyValue(_) => Err(invalid(NOT_IMPORTABLE)),
    }
}

/// Refuses a workspace that cannot import, before the open dialog.
pub async fn check_workspace(mgr: &SessionManager, workspace_id: &str) -> AppResult<()> {
    importable(&mgr.browse_any(workspace_id).await?).map(|_| ())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(AppError::from)?
}

// ---------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------

/// What a field must look like to reach its column unchanged. Only MySQL / MariaDB need
/// one: they change such values without an error even in strict mode, where PostgreSQL
/// and SQLite either refuse or keep them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueRule {
    Any,
    /// `[+-]digits`: MySQL rounds `1.5` to 2 and reads `1e3` as 1000.
    Integer,
    /// `[+-]digits[.digits]` with at most `scale` significant decimals: MySQL rounds the
    /// others away.
    Decimal { scale: u32 },
    /// `0x<hex pairs>`: MySQL stores the text's own bytes (`'1'` is 0x31).
    BitHex,
}

/// The rule of a column of `d` whose type is `base_type`.
pub fn value_rule(d: Dialect, base_type: &str) -> ValueRule {
    if d != Dialect::MySql {
        return ValueRule::Any;
    }
    let ty = base_type.trim().to_ascii_lowercase();
    let word = ty
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    match word {
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "bool"
        | "boolean" => ValueRule::Integer,
        "decimal" | "numeric" | "dec" | "fixed" => {
            // `decimal(p,s)`; `decimal(p)` and `decimal` have scale 0.
            let scale = ty
                .split_once('(')
                .and_then(|(_, args)| args.split_once(')'))
                .and_then(|(args, _)| args.split_once(','))
                .and_then(|(_, s)| s.trim().parse().ok())
                .unwrap_or(0);
            ValueRule::Decimal { scale }
        }
        "bit" => ValueRule::BitHex,
        _ => ValueRule::Any,
    }
}

/// Why `text` does not fit `rule` (never quoting it).
pub fn rule_refusal(rule: ValueRule, text: &str) -> Option<String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = |s: &str| s.strip_prefix(['+', '-']).unwrap_or(s).to_string();
    match rule {
        ValueRule::Any => None,
        ValueRule::Integer => {
            (!digits(&unsigned(text))).then(|| "not a whole number".to_string())
        }
        ValueRule::Decimal { scale } => {
            let body = unsigned(text);
            let (int, frac) = body.split_once('.').unwrap_or((&body, ""));
            let ok = (digits(int) || (int.is_empty() && digits(frac)))
                && (frac.is_empty() || digits(frac));
            if !ok {
                return Some("not a decimal number".to_string());
            }
            let kept = frac.trim_end_matches('0').len();
            (kept > scale as usize).then(|| {
                format!("more decimals than the column keeps ({scale}): it would be rounded")
            })
        }
        ValueRule::BitHex => {
            let hex = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"));
            let ok = hex.is_some_and(|h| {
                !h.is_empty() && h.len() % 2 == 0 && h.bytes().all(|b| b.is_ascii_hexdigit())
            });
            (!ok).then(|| "a BIT value must be written 0x followed by hex digits".to_string())
        }
    }
}

// ---------------------------------------------------------------------------------------
// The plan of an import
// ---------------------------------------------------------------------------------------

/// What the job writes: the target, and for each of its columns the field and the rule.
#[derive(Debug, Clone)]
pub struct Plan {
    pub dialect: Dialect,
    pub target: BulkTarget,
    pub fields: Vec<usize>,
    pub rules: Vec<ValueRule>,
    pub null_text: String,
    pub options: CsvReadOptions,
}

/// Checks `req` against the table (`info`) and a file of `header_len` fields: see the
/// module docs for what is refused.
pub fn plan(d: Dialect, req: &ImportRequest, info: &TableInfo, header_len: usize) -> AppResult<Plan> {
    let d = importable_dialect(d)?;
    req.options.check()?;
    if req.null_text.chars().count() > MAX_NULL_TEXT_CHARS {
        return Err(invalid(format!(
            "the NULL text is longer than {MAX_NULL_TEXT_CHARS} characters"
        )));
    }
    if req.mapping.is_empty() {
        return Err(invalid(NO_MAPPING));
    }
    if req.mapping.len() > csv_in::MAX_FIELDS {
        return Err(invalid(format!(
            "more than {} columns to import",
            csv_in::MAX_FIELDS
        )));
    }
    if info.kind == ObjectKind::View {
        return Err(invalid(VIEW_TARGET));
    }
    let mut columns = Vec::with_capacity(req.mapping.len());
    let mut fields = Vec::with_capacity(req.mapping.len());
    let mut rules = Vec::with_capacity(req.mapping.len());
    for m in &req.mapping {
        let Some(col) = info.columns.iter().find(|c| c.name == m.column) else {
            return Err(invalid(format!("the table has no column {}", shown(&m.column))));
        };
        if col.generated {
            return Err(invalid(format!(
                "the column {} is generated by the database: it cannot be imported into",
                shown(&col.name)
            )));
        }
        if columns.iter().any(|c: &BulkColumn| c.name == col.name) {
            return Err(invalid(format!(
                "the column {} is chosen twice",
                shown(&col.name)
            )));
        }
        if m.field >= header_len {
            return Err(invalid(format!(
                "field {} is beyond the file's {header_len} fields",
                m.field + 1
            )));
        }
        columns.push(BulkColumn {
            name: col.name.clone(),
            base_type: col.base_type.clone(),
            binary: col.binary,
        });
        fields.push(m.field);
        rules.push(value_rule(d, &col.base_type));
    }
    let target = BulkTarget {
        object: info.object.clone(),
        columns,
    };
    bulk::check_target(d, &target)?;
    Ok(Plan {
        dialect: d,
        target,
        fields,
        rules,
        null_text: req.null_text.clone(),
        options: req.options.clone(),
    })
}

impl Plan {
    /// The row of `record`: its mapped fields, the NULL text as NULL, each value checked
    /// against its column's rule. A refusal names the line and the column.
    pub fn row(&self, record: Record) -> Result<BulkRow, Box<BulkFailure>> {
        let Record { line, mut fields } = record;
        let mut values = Vec::with_capacity(self.fields.len());
        for (i, &field) in self.fields.iter().enumerate() {
            let Some(text) = fields.get_mut(field) else {
                return Err(Box::new(BulkFailure {
                    line: Some(line),
                    lines: None,
                    error: invalid(format!("line {line}: field {} is missing", field + 1)),
                }));
            };
            if *text == self.null_text {
                values.push(None);
                continue;
            }
            if let Some(why) = rule_refusal(self.rules[i], text) {
                return Err(Box::new(BulkFailure {
                    line: Some(line),
                    lines: None,
                    error: invalid(format!(
                        "line {line}, column {}: {why}",
                        shown(&self.target.columns[i].name)
                    )),
                }));
            }
            // A field mapped once is moved, one mapped again is copied.
            let again = self.fields[i + 1..].contains(&field);
            values.push(Some(if again {
                text.clone()
            } else {
                std::mem::take(text)
            }));
        }
        Ok(BulkRow { line, values })
    }
}

/// What every import command checks first: the picked file (`NotFound` when expired or
/// another workspace's), the connection, the file's header, the table, the request.
/// Returns the path, the plan and the file size.
pub async fn prepare(
    mgr: &SessionManager,
    workspace_id: &str,
    import_id: &str,
    req: &ImportRequest,
) -> AppResult<(PathBuf, Plan, u64)> {
    let path = mgr.transfers().pick(workspace_id, import_id)?;
    let d = importable(&mgr.browse_any(workspace_id).await?)?;
    req.options.check()?;
    let ImportTarget::Existing { object } = &req.target;
    let (header_len, size) = header_of(&path, &req.options).await?;
    let info = mgr.table_info(workspace_id, object).await?;
    let plan = plan(d, req, &info, header_len)?;
    Ok((path, plan, size))
}

/// The field count of the file's first record and the file size (blocking reads).
async fn header_of(path: &Path, options: &CsvReadOptions) -> AppResult<(usize, u64)> {
    let (path, options) = (path.to_path_buf(), options.clone());
    blocking(move || {
        let records = CsvRecords::open(&path, &options)?;
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        Ok((records.headers().len(), size))
    })
    .await
}

// ---------------------------------------------------------------------------------------
// Pick, preview, SQL preview
// ---------------------------------------------------------------------------------------

/// After the open dialog: detects how to read `path`, previews its first
/// [`PREVIEW_ROWS`] records, and keeps the path for `workspace_id` behind a new id.
pub async fn pick_preview(
    transfers: &Transfers,
    workspace_id: &str,
    path: PathBuf,
) -> AppResult<CsvPick> {
    let read = path.clone();
    let (detection, preview) = blocking(move || {
        let head = csv_in::read_head(&read)?;
        let detection = csv_in::detect(&head);
        let preview = csv_in::preview(&read, &detection.options, PREVIEW_ROWS)?;
        Ok((detection, preview))
    })
    .await?;
    let file_name = file_name(&path);
    let import_id = transfers.remember_pick(workspace_id, path);
    Ok(CsvPick {
        import_id,
        file_name,
        encoding_certain: detection.encoding_certain,
        preview,
    })
}

/// The preview of the picked file read with other `options`.
pub async fn preview_again(
    transfers: &Transfers,
    workspace_id: &str,
    import_id: &str,
    options: CsvReadOptions,
) -> AppResult<CsvPreview> {
    let path = transfers.pick(workspace_id, import_id)?;
    options.check()?;
    blocking(move || csv_in::preview(&path, &options, PREVIEW_ROWS)).await
}

/// The first record of the file (`None` for a file without one), read like the import
/// reads it.
async fn first_record(path: &Path, options: &CsvReadOptions) -> AppResult<Option<Record>> {
    let (path, options) = (path.to_path_buf(), options.clone());
    blocking(move || CsvRecords::open(&path, &options)?.next_record()).await
}

/// `value` cut for display: at most [`SQL_PREVIEW_VALUE_CHARS`] characters (hex digits
/// of a binary column, kept in pairs). True when cut.
fn display_value(text: &mut String, binary: bool) -> bool {
    if text.chars().count() <= SQL_PREVIEW_VALUE_CHARS {
        return false;
    }
    if binary && (text.starts_with("0x") || text.starts_with("0X")) {
        text.truncate(2 + SQL_PREVIEW_VALUE_CHARS);
    } else {
        *text = text.chars().take(SQL_PREVIEW_VALUE_CHARS).collect();
    }
    true
}

/// What the confirmation shows: the first `INSERT` with the file's first record, then a
/// comment for the rest. Display only: values longer than [`SQL_PREVIEW_VALUE_CHARS`] are
/// shortened (a comment says so).
pub async fn sql_preview(
    mgr: &SessionManager,
    workspace_id: &str,
    import_id: &str,
    req: &ImportRequest,
) -> AppResult<Vec<String>> {
    let (path, plan, _) = prepare(mgr, workspace_id, import_id, req).await?;
    let name = shown(&file_name(&path));
    let Some(record) = first_record(&path, &plan.options).await? else {
        return Ok(vec![format!("-- {name} has no row to import")]);
    };
    let mut row = plan.row(record).map_err(|f| f.error)?;
    let mut cut = false;
    for (value, col) in row.values.iter_mut().zip(&plan.target.columns) {
        if let Some(text) = value {
            cut |= display_value(text, col.binary);
        }
    }
    let stmt = bulk::build_insert(plan.dialect, &plan.target, std::slice::from_ref(&row))?;
    let escapes = match mgr.browse_any(workspace_id).await? {
        AnySession::Sql(s) if plan.dialect == Dialect::MySql => s.backslash_escapes().await,
        _ => true,
    };
    let mut out = vec![render_preview(plan.dialect, &stmt, escapes)];
    if cut {
        out.push(format!(
            "-- values longer than {SQL_PREVIEW_VALUE_CHARS} characters are shortened in this preview"
        ));
    }
    out.push(format!(
        "-- and the other rows of {name} in the same transaction"
    ));
    Ok(out)
}

// ---------------------------------------------------------------------------------------
// The job
// ---------------------------------------------------------------------------------------

/// Starts the import of the picked file: the request checked ([`prepare`]), then safe
/// mode (`ConfirmationRequired` `"0"` without `confirmed` on a mode that confirms writes,
/// before any job, connection or read past the header), then a job registered, the job's
/// own connection opened on the workspace's current database and the request checked
/// again against the table there. Each of these errors is returned and leaves nothing
/// behind. The rest runs in the job's task, which reports on `sink`.
pub async fn start_import(
    mgr: &SessionManager,
    workspace_id: &str,
    import_id: &str,
    req: ImportRequest,
    confirmed: bool,
    sink: EventSink,
) -> AppResult<TransferStart> {
    let (path, _, size) = prepare(mgr, workspace_id, import_id, &req).await?;
    if !confirmed {
        let mode = mgr.workspace_safe_mode(workspace_id).await?;
        if !safety::needs_confirmation(mode, &[StatementClass::Write]).is_empty() {
            return Err(AppError::new(ErrorKind::ConfirmationRequired, "0"));
        }
    }
    let transfers = mgr.transfers();
    let job = transfers.begin(workspace_id, JobKind::Import)?;
    let database = mgr.workspace_database(workspace_id)?;
    let session = mgr
        .open_job_session_on(workspace_id, database.as_deref())
        .await?;
    let planned = async {
        let ImportTarget::Existing { object } = &req.target;
        let info = session.table_info(object).await?;
        let (header_len, _) = header_of(&path, &req.options).await?;
        plan(session.dialect(), &req, &info, header_len)
    };
    let plan = match planned.await {
        Ok(plan) => plan,
        Err(e) => {
            close(session).await;
            return Err(e);
        }
    };
    // A cancel requested before this only raised the flag: the task checks it.
    job.set_canceller(session.canceller());
    let start = TransferStart {
        job_id: job.id.clone(),
        file_name: file_name(&path),
        path: path.to_string_lossy().into_owned(),
    };
    let pick = (transfers, workspace_id.to_string(), import_id.to_string());
    tokio::spawn(run_job(job, session, plan, path, size, pick, sink));
    Ok(start)
}

/// Forgets the picked file (the import window closed without importing).
pub fn discard(transfers: &Transfers, workspace_id: &str, import_id: &str) {
    transfers.forget_pick(workspace_id, import_id);
}

/// Closes the job's connection, bounded (past the bound it goes on in the background).
async fn close(session: Arc<dyn Session>) {
    let close = tokio::spawn(async move { session.close().await });
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, close).await;
}

/// The final event of an import that ended with a failure (nothing written).
fn failure_event(f: BulkFailure) -> TransferEvent {
    let mut error = f.error;
    if f.line.is_none()
        && let Some((first, last)) = f.lines
    {
        error.message = format!("lines {first}–{last}: {}", error.message);
    }
    match failed(0, error) {
        TransferEvent::Failed { rows, error, .. } => TransferEvent::Failed {
            rows,
            line: f.line,
            error,
        },
        other => other,
    }
}

fn warning_note(count: u64, samples: &[String]) -> String {
    let noun = if count == 1 { "value was" } else { "values were" };
    let mut note = format!("{count} {noun} adjusted by the server");
    if !samples.is_empty() {
        note.push_str(": ");
        note.push_str(&samples.join("; "));
    }
    note
}

/// The job's task: the reader thread and the bulk insert, then the connection closed, then
/// the job unregistered and its one final event.
async fn run_job(
    job: JobGuard,
    session: Arc<dyn Session>,
    plan: Plan,
    path: PathBuf,
    size: u64,
    pick: (Arc<Transfers>, String, String),
    sink: EventSink,
) {
    let shared: Arc<Job> = Arc::clone(&job);
    let rows = Arc::new(AtomicU64::new(0));
    let last = FinalEvent::new(job, sink.clone(), rows.clone());
    let bytes = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel::<BulkItem>(IMPORT_QUEUE);
    let plan = Arc::new(plan);
    let reader = {
        let (plan, job, bytes) = (plan.clone(), shared.clone(), bytes.clone());
        tokio::task::spawn_blocking(move || read_file(&path, &plan, &tx, &job, &bytes))
    };
    let throttle = Mutex::new(Throttle::new());
    let progress = |n: u64| {
        rows.store(n, SeqCst);
        let due = throttle.lock().map(|mut t| t.due()).unwrap_or(false);
        if due {
            sink(TransferEvent::Progress {
                rows: n,
                bytes: bytes.load(SeqCst),
                total_bytes: Some(size),
            });
        }
    };
    let is_cancelled = || shared.is_cancelled();
    let outcome = if shared.is_cancelled() {
        Err(cancelled())
    } else {
        session
            .insert_batches(&[], &plan.target, rx, &is_cancelled, &progress)
            .await
    };
    // The reader stops at its next send (the channel is gone) or its next record.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, reader).await;
    // From here a cancel only raises the flag: nothing runs on the connection any more.
    shared.set_canceller(Arc::new(Idle));
    close(session).await;
    let event = match outcome {
        Ok(o) => match o.failure {
            None => {
                let (transfers, ws, id) = pick;
                transfers.forget_pick(&ws, &id);
                let notes = if o.warnings > 0 {
                    vec![warning_note(o.warnings, &o.warning_samples)]
                } else {
                    Vec::new()
                };
                TransferEvent::Finished {
                    rows: o.inserted,
                    bytes: size,
                    notes,
                }
            }
            Some(f) => failure_event(f),
        },
        Err(e) if bulk::outcome_unknown(&e) => failed(0, e),
        Err(e) if e.kind == ErrorKind::Cancelled || shared.is_cancelled() => {
            TransferEvent::Cancelled { rows: 0 }
        }
        Err(e) => failed(0, e),
    };
    last.send(event);
}

/// The reader thread: the file's records as rows, in batches, into `tx`. Stops at the end
/// of the file, at the first record it cannot read or map (sent as the failure), when the
/// job is cancelled (the bulk insert sees the same flag and rolls back), or when the
/// receiver is gone.
fn read_file(
    path: &Path,
    plan: &Plan,
    tx: &mpsc::Sender<BulkItem>,
    job: &Job,
    bytes: &AtomicU64,
) {
    let fail = |error: AppError, line: Option<u64>| {
        let _ = tx.blocking_send(Err(BulkFailure {
            line,
            lines: None,
            error,
        }));
    };
    let mut records = match CsvRecords::open(path, &plan.options) {
        Ok(records) => records,
        Err(e) => return fail(e, None),
    };
    let mut batcher = BulkBatcher::new(plan.target.columns.len());
    loop {
        if job.is_cancelled() {
            return;
        }
        let record = match records.next_record() {
            Ok(Some(record)) => record,
            Ok(None) => break,
            Err(e) => {
                let line = records.failed_line();
                return fail(e, line);
            }
        };
        bytes.store(records.bytes_read(), SeqCst);
        let row = match plan.row(record) {
            Ok(row) => row,
            Err(f) => {
                let _ = tx.blocking_send(Err(*f));
                return;
            }
        };
        if let Some(batch) = batcher.push(row)
            && tx.blocking_send(Ok(batch)).is_err()
        {
            return;
        }
    }
    bytes.store(records.bytes_read(), SeqCst);
    if let Some(batch) = batcher.finish() {
        let _ = tx.blocking_send(Ok(batch));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::meta::ColumnInfo;

    fn col(name: &str, ty: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: ty.into(),
            base_type: ty.into(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: ty == "bytea" || ty.starts_with("bit"),
            comment: None,
        }
    }

    fn info(kind: ObjectKind, columns: Vec<ColumnInfo>) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some("s".into()),
                name: "t".into(),
            },
            kind,
            columns,
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
            order_key: vec![],
        }
    }

    fn options() -> CsvReadOptions {
        CsvReadOptions {
            delimiter: ',',
            quote: '"',
            encoding: csv_in::CsvEncoding::Utf8,
            header: true,
        }
    }

    fn request(mapping: &[(&str, usize)]) -> ImportRequest {
        ImportRequest {
            options: options(),
            null_text: "\\N".into(),
            target: ImportTarget::Existing {
                object: ObjectRef {
                    schema: Some("s".into()),
                    name: "t".into(),
                },
            },
            mapping: mapping
                .iter()
                .map(|(c, f)| ColumnMapping {
                    column: (*c).into(),
                    field: *f,
                })
                .collect(),
        }
    }

    #[test]
    fn requests_reject_unknown_fields() {
        let good = serde_json::json!({
            "options": {"delimiter": ";", "quote": "\"", "encoding": "windows1252", "header": true},
            "nullText": "\\N",
            "target": {"kind": "existing", "object": {"schema": "public", "name": "items"}},
            "mapping": [{"column": "id", "field": 0}, {"column": "name", "field": 2}]
        });
        let req: ImportRequest = serde_json::from_value(good.clone()).unwrap();
        assert_eq!(req.mapping[1], ColumnMapping { column: "name".into(), field: 2 });
        let ImportTarget::Existing { object } = &req.target;
        assert_eq!(object.name, "items");
        assert_eq!(req.options.delimiter, ';');
        // A path slipped in anywhere is refused, as is any other unknown field.
        let with = |pointer: &str, key: &str| {
            let mut v = good.clone();
            v.pointer_mut(pointer).unwrap().as_object_mut().unwrap().insert(key.into(), "/etc/passwd".into());
            serde_json::from_value::<ImportRequest>(v).is_err()
        };
        assert!(with("", "path"));
        assert!(with("/options", "path"));
        assert!(with("/target", "path"));
        assert!(with("/target/object", "path"));
        assert!(with("/mapping/0", "path"));
        // An unknown target kind.
        let mut v = good.clone();
        v["target"]["kind"] = "file".into();
        assert!(serde_json::from_value::<ImportRequest>(v).is_err());
    }

    #[test]
    fn mapping_validation_errors() {
        let mut generated = col("total", "integer");
        generated.generated = true;
        let table = info(
            ObjectKind::Table,
            vec![col("id", "integer"), col("name", "text"), generated],
        );
        let pg = Dialect::Postgres;
        let message = |r: ImportRequest, info: &TableInfo, d: Dialect| {
            plan(d, &r, info, 3).unwrap_err().message
        };
        let ok = plan(pg, &request(&[("name", 2), ("id", 0)]), &table, 3).unwrap();
        assert_eq!(ok.fields, [2, 0]);
        assert_eq!(
            ok.target.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            ["name", "id"]
        );
        assert_eq!(message(request(&[]), &table, pg), NO_MAPPING);
        assert_eq!(message(request(&[("nope", 0)]), &table, pg), "the table has no column nope");
        assert!(message(request(&[("total", 0)]), &table, pg).contains("generated"));
        assert_eq!(
            message(request(&[("id", 0), ("id", 1)]), &table, pg),
            "the column id is chosen twice"
        );
        assert_eq!(
            message(request(&[("id", 3)]), &table, pg),
            "field 4 is beyond the file's 3 fields"
        );
        let view = info(ObjectKind::View, vec![col("id", "integer")]);
        assert_eq!(message(request(&[("id", 0)]), &view, pg), VIEW_TARGET);
        let mut bad = request(&[("id", 0)]);
        bad.options.delimiter = '"';
        assert_eq!(plan(pg, &bad, &table, 3).unwrap_err().kind, ErrorKind::Invalid);
        let mut long = request(&[("id", 0)]);
        long.null_text = "x".repeat(MAX_NULL_TEXT_CHARS + 1);
        assert!(message(long, &table, pg).contains("NULL text"));
        for d in [Dialect::SqlServer, Dialect::ClickHouse] {
            assert_eq!(message(request(&[("id", 0)]), &table, d), NOT_IMPORTABLE);
        }
        // A name is never quoted at length, nor with its control characters.
        let odd = format!("a\nb{}", "x".repeat(100));
        let m = message(request(&[(&odd, 0)]), &table, pg);
        assert!(!m.contains('\n') && m.chars().count() < 100, "{m}");
    }

    #[test]
    fn mysql_value_rules() {
        let my = Dialect::MySql;
        assert_eq!(value_rule(my, "int"), ValueRule::Integer);
        assert_eq!(value_rule(my, "bigint unsigned"), ValueRule::Integer);
        assert_eq!(value_rule(my, "tinyint(1)"), ValueRule::Integer);
        assert_eq!(value_rule(my, "decimal(12,2)"), ValueRule::Decimal { scale: 2 });
        assert_eq!(value_rule(my, "decimal(10)"), ValueRule::Decimal { scale: 0 });
        assert_eq!(value_rule(my, "bit(8)"), ValueRule::BitHex);
        assert_eq!(value_rule(my, "varchar(20)"), ValueRule::Any);
        assert_eq!(value_rule(my, "double"), ValueRule::Any);
        for d in [Dialect::Postgres, Dialect::Sqlite] {
            assert_eq!(value_rule(d, "integer"), ValueRule::Any);
        }
        let int = ValueRule::Integer;
        for ok in ["0", "-12", "+7", "18446744073709551615"] {
            assert_eq!(rule_refusal(int, ok), None, "{ok}");
        }
        for bad in ["1.5", "1e3", "true", "", " 1", "0x10", "-"] {
            assert!(rule_refusal(int, bad).is_some(), "{bad}");
        }
        let dec = ValueRule::Decimal { scale: 2 };
        for ok in ["1", "-1.5", "1.25", "1.250", ".5", "3."] {
            assert_eq!(rule_refusal(dec, ok), None, "{ok}");
        }
        for bad in ["1.255", "1e3", "abc", ".", "1.2.3", ""] {
            assert!(rule_refusal(dec, bad).is_some(), "{bad}");
        }
        let bit = ValueRule::BitHex;
        assert_eq!(rule_refusal(bit, "0x0F"), None);
        for bad in ["1", "0x", "0x1", "0xZZ", "b'1'"] {
            assert!(rule_refusal(bit, bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn rows_map_fields_null_text_and_rules() {
        let table = info(
            ObjectKind::Table,
            vec![col("id", "int"), col("name", "varchar(20)"), col("copy", "varchar(20)")],
        );
        let p = plan(
            Dialect::MySql,
            &request(&[("name", 1), ("id", 0), ("copy", 1)]),
            &table,
            2,
        )
        .unwrap();
        let rec = |fields: &[&str]| Record {
            line: 7,
            fields: fields.iter().map(|f| f.to_string()).collect(),
        };
        let row = p.row(rec(&["5", "pear"])).unwrap();
        assert_eq!(row.line, 7);
        assert_eq!(
            row.values,
            [Some("pear".to_string()), Some("5".to_string()), Some("pear".to_string())]
        );
        let row = p.row(rec(&["\\N", ""])).unwrap();
        assert_eq!(row.values, [Some(String::new()), None, Some(String::new())]);
        let f = p.row(rec(&["1.5", "secret value"])).unwrap_err();
        assert_eq!(f.line, Some(7));
        assert_eq!(f.error.message, "line 7, column id: not a whole number");
        assert!(!f.error.message.contains("1.5"));
    }

    #[test]
    fn failure_events_name_the_line_or_range() {
        let e = |m: &str| AppError::new(ErrorKind::Query, m);
        let line = failure_event(BulkFailure { line: Some(12), lines: None, error: e("bad") });
        assert!(matches!(&line, TransferEvent::Failed { rows: 0, line: Some(12), error } if error.message == "bad"));
        let range = failure_event(BulkFailure { line: None, lines: Some((3, 9)), error: e("dup") });
        assert!(matches!(&range, TransferEvent::Failed { line: None, error, .. } if error.message == "lines 3–9: dup"));
    }

    #[test]
    fn preview_values_are_cut_for_display_only() {
        let mut long = "é".repeat(SQL_PREVIEW_VALUE_CHARS + 5);
        assert!(display_value(&mut long, false));
        assert_eq!(long.chars().count(), SQL_PREVIEW_VALUE_CHARS);
        let mut hex = format!("0x{}", "ab".repeat(SQL_PREVIEW_VALUE_CHARS));
        assert!(display_value(&mut hex, true));
        assert_eq!(hex.len(), 2 + SQL_PREVIEW_VALUE_CHARS);
        let mut short = "abc".to_string();
        assert!(!display_value(&mut short, false));
    }

    #[test]
    fn pick_serde_shape() {
        let pick = CsvPick {
            import_id: "i".into(),
            file_name: "items.csv".into(),
            encoding_certain: true,
            preview: CsvPreview {
                options: options(),
                headers: vec!["id".into()],
                rows: vec![vec!["1".into()]],
                lines: vec![2],
                size_bytes: 5,
                header_issues: vec![],
                problem: None,
                truncated: false,
            },
        };
        let v = serde_json::to_value(pick).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"importId": "i", "fileName": "items.csv", "encodingCertain": true,
                "preview": {"options": {"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true},
                "headers": ["id"], "rows": [["1"]], "lines": [2], "sizeBytes": 5,
                "headerIssues": [], "problem": null, "truncated": false}})
        );
    }
}
