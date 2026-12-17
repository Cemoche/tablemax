//! Bulk INSERT in one transaction, for file imports: the driver side of
//! [`Session::insert_batches`](super::Session::insert_batches).
//!
//! Rows arrive in batches through a bounded channel ([`BulkReceiver`]); [`run_bulk`] opens
//! one transaction, writes each batch as multi-row `INSERT` statements and commits at the
//! end. All or nothing: any failure, a cancel or a reader error rolls everything back.
//!
//! - **Values are always bound parameters** ([`build_insert`]): text as text (PostgreSQL
//!   casts it to the column's type on the server, `CAST($n::text AS <base type>)`; MySQL
//!   and SQLite convert it themselves), the field of a binary column as bytes, NULL as the
//!   keyword. No value is ever written into the SQL text, and none goes through a float.
//!   Table and column names are quoted by [`quote_ident`]; a name with a NUL byte and, on
//!   PostgreSQL, a base type that is not a plain type name are refused before anything
//!   runs ([`check_target`]).
//! - **Bounded batches**: the producer builds its batches with [`BulkBatcher`]: at most
//!   [`rows_per_batch`] rows and, as soon as their text reaches [`MAX_BATCH_BYTES`], no
//!   more (records can be tens of MiB: a row count alone bounds nothing). [`run_bulk`]
//!   refuses a batch that breaks that rule instead of trusting the producer. With a
//!   channel of [`BULK_QUEUE`] batches, what waits in memory is a few times
//!   `MAX_BATCH_BYTES`, plus one record per batch at most.
//! - **Bounded statements**: a received batch is cut into statements of at most
//!   [`BulkLimits::max_rows`] rows, `max_params` parameters and `max_bytes` bytes of values
//!   (a single larger row goes alone). Each driver gives its engine's limits once the
//!   transaction is open ([`TxExec::limits`]). The next batch is taken from the channel
//!   only once the server accepted the previous one, so the producer is never read faster
//!   than the server writes.
//! - **The failing line**: no savepoint. A statement that fails rolls everything back,
//!   then its rows are replayed one by one in a second transaction that is always rolled
//!   back, to find the first row that fails alone ([`BulkFailure::line`]); when none does
//!   (a conflict with a row of an earlier statement), the failure gives the statement's
//!   line range ([`BulkFailure::lines`]).
//! - **Cancel**: `cancelled` is polled between statements and while waiting for rows (every
//!   [`CANCEL_POLL`]); the driver's canceller interrupts a statement in flight. Either way
//!   the transaction is rolled back and the call returns `Cancelled`.
//! - **Unknown outcome**: when the `COMMIT` itself is interrupted (lost connection, cancel
//!   landing on it), nobody knows whether the rows were written. That is returned as an
//!   error for which [`outcome_unknown`] is true: never a failure, never a success. So is
//!   a rollback that could not be confirmed: the connection is abandoned at once (the
//!   server discards the transaction when it sees the connection close) and **nothing
//!   more is sent on it**, in particular no diagnosis.
//! - **Short messages**: a database quotes the value it refuses, and a value can be tens
//!   of MiB. Every error and failure message leaves [`run_bulk`] cut to
//!   [`MAX_MESSAGE_BYTES`].
//! - **Rows written** are the server's own count per statement (a trigger or a conflict
//!   rule can skip rows), not the rows sent.

use std::collections::HashSet;
use std::time::Duration;

use async_trait::async_trait;

use super::dml;
use super::mysql::COMMIT_NO_CHAIN;
use super::query::{Builder, Statement};
use super::readonly::MYSQL_ROLLBACK;
use super::retry;
use super::sql::{qualified, quote_ident};
use super::{Dialect, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::decode_hex;

/// A column that receives values. `base_type` is the column's type without its modifier
/// (`ColumnInfo::base_type`; only PostgreSQL writes it, in its cast); `binary` columns get
/// bytes (see [`binary_field`]).
#[derive(Debug, Clone, PartialEq)]
pub struct BulkColumn {
    pub name: String,
    pub base_type: String,
    pub binary: bool,
}

/// The table and the columns the rows are written to, in the order of
/// [`BulkRow::values`]. A column of the table that is not listed gets its default
/// (identity, sequence, generated value, `DEFAULT`).
#[derive(Debug, Clone, PartialEq)]
pub struct BulkTarget {
    pub object: ObjectRef,
    pub columns: Vec<BulkColumn>,
}

/// One row: its values as text (`None` = NULL), one per target column, and the line of the
/// file it comes from (what a failure reports).
#[derive(Clone, PartialEq)]
pub struct BulkRow {
    pub line: u64,
    pub values: Vec<Option<String>>,
}

/// Prints the line and the number of values only: values are user data.
impl std::fmt::Debug for BulkRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "BulkRow {{ line: {}, values: <{}> }}",
            self.line,
            self.values.len()
        )
    }
}

/// Why nothing was written: the row that fails (`line`), or the line range of the
/// statement that failed when no row of it fails alone (`lines`, first and last), or
/// neither (a refused `COMMIT`).
#[derive(Debug, Clone)]
pub struct BulkFailure {
    pub line: Option<u64>,
    pub lines: Option<(u64, u64)>,
    pub error: AppError,
}

/// What the producer sends: the next rows, or why it stops (a line it could not read).
pub type BulkItem = Result<Vec<BulkRow>, BulkFailure>;
pub type BulkReceiver = tokio::sync::mpsc::Receiver<BulkItem>;

/// The result of a bulk insert that ended in a known state: committed when `failure` is
/// `None` (`inserted` rows written, as the server counted them: fewer than the rows sent
/// when a trigger, a rule or a conflict clause skipped some), rolled back otherwise
/// (`inserted` is 0).
#[derive(Debug, Clone, Default)]
pub struct BulkOutcome {
    pub inserted: u64,
    pub failure: Option<BulkFailure>,
    /// Warnings the server raised for the committed rows (MySQL / MariaDB: a value it
    /// adjusted instead of refusing, e.g. truncated in a non-strict `sql_mode`). 0 on the
    /// other engines and after a failure.
    pub warnings: u64,
    /// The first of those warnings, as the server words them (at most
    /// [`MAX_WARNING_SAMPLES`]).
    pub warning_samples: Vec<String>,
}

/// Rows per `INSERT` at most.
pub const MAX_BATCH_ROWS: usize = 500;
/// Bound parameters per `INSERT` at most: under PostgreSQL's 65,535, MySQL's 65,535 and
/// SQLite's default 32,766. Each driver lowers it to what its server allows.
pub const MAX_BATCH_PARAMS: usize = 30_000;
/// Bytes of values per `INSERT` at most; a single larger row goes alone.
pub const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Batches the producer's channel should hold (with [`rows_per_batch`], what may wait in
/// memory between the file reader and the driver).
pub const BULK_QUEUE: usize = 4;
/// Warning messages kept in [`BulkOutcome::warning_samples`].
pub const MAX_WARNING_SAMPLES: usize = 5;
/// How often `cancelled` is checked while no row arrives.
pub const CANCEL_POLL: Duration = Duration::from_millis(100);
/// Bytes counted per bound value on top of its own (length prefix, type, NULL bit).
const PARAM_OVERHEAD: usize = 12;

/// Rows the producer puts in one batch for a target of `ncols` columns.
pub fn rows_per_batch(ncols: usize) -> usize {
    (MAX_BATCH_PARAMS / ncols.max(1)).clamp(1, MAX_BATCH_ROWS)
}

/// Bytes of text in `row` (what a batch is measured by; NULL counts nothing).
pub fn row_text_bytes(row: &BulkRow) -> usize {
    row.values
        .iter()
        .map(|v| v.as_ref().map_or(0, String::len))
        .sum()
}

/// Builds the batches a producer sends: a batch is closed at [`rows_per_batch`] rows, or
/// as soon as its text reaches [`MAX_BATCH_BYTES`] (so it holds less than that plus one
/// row). [`run_bulk`] refuses a batch that holds more.
#[derive(Debug)]
pub struct BulkBatcher {
    rows: Vec<BulkRow>,
    bytes: usize,
    per: usize,
}

impl BulkBatcher {
    /// For rows of `ncols` values.
    pub fn new(ncols: usize) -> Self {
        BulkBatcher {
            rows: Vec::new(),
            bytes: 0,
            per: rows_per_batch(ncols),
        }
    }

    /// Adds a row; returns the batch to send once it is full.
    pub fn push(&mut self, row: BulkRow) -> Option<Vec<BulkRow>> {
        self.bytes = self.bytes.saturating_add(row_text_bytes(&row));
        self.rows.push(row);
        (self.rows.len() >= self.per || self.bytes >= MAX_BATCH_BYTES).then(|| {
            self.bytes = 0;
            std::mem::take(&mut self.rows)
        })
    }

    /// The last, partial batch (`None` when nothing is left).
    pub fn finish(self) -> Option<Vec<BulkRow>> {
        (!self.rows.is_empty()).then_some(self.rows)
    }
}

/// Whether `rows` is a batch [`BulkBatcher`] could have built: without its last row, its
/// text is under [`MAX_BATCH_BYTES`].
fn batch_is_bounded(rows: &[BulkRow]) -> bool {
    let Some((_, before)) = rows.split_last() else {
        return true;
    };
    let mut bytes = 0usize;
    for row in before {
        bytes = bytes.saturating_add(row_text_bytes(row));
        if bytes >= MAX_BATCH_BYTES {
            return false;
        }
    }
    true
}

/// The largest row a server takes, and the setting that says so.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowLimit {
    pub bytes: usize,
    pub setting: &'static str,
}

/// What one `INSERT` may hold on this connection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BulkLimits {
    pub max_rows: usize,
    pub max_params: usize,
    pub max_bytes: usize,
    /// A row above it is refused before it is sent (MySQL / MariaDB `max_allowed_packet`:
    /// the server would close the connection).
    pub row_limit: Option<RowLimit>,
}

impl Default for BulkLimits {
    fn default() -> Self {
        BulkLimits {
            max_rows: MAX_BATCH_ROWS,
            max_params: MAX_BATCH_PARAMS,
            max_bytes: MAX_BATCH_BYTES,
            row_limit: None,
        }
    }
}

/// Warnings of the statements run so far (see [`BulkOutcome::warnings`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BulkWarnings {
    pub count: u64,
    pub samples: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, msg)
}

/// Why a bulk insert is refused on a dialect that has none (ClickHouse: no transaction to
/// roll a failed import back), before anything is sent.
pub const BULK_NOT_SUPPORTED: &str = "importing rows is not supported on this connection";

/// `Invalid` ([`BULK_NOT_SUPPORTED`]) for a dialect without bulk inserts.
fn bulk_dialect(d: Dialect) -> AppResult<()> {
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => Ok(()),
        Dialect::ClickHouse => Err(invalid(BULK_NOT_SUPPORTED)),
    }
}

fn cancelled_error() -> AppError {
    AppError::new(ErrorKind::Cancelled, "import cancelled")
}

/// Longest message of an error or failure returned by [`run_bulk`], in bytes.
pub const MAX_MESSAGE_BYTES: usize = 512;
/// Bytes of a cause quoted inside another message.
const MAX_CAUSE_BYTES: usize = 200;

/// The start of `text`, at most `max` bytes, cut between two characters.
fn start_of(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}

/// Cuts `message` to [`MAX_MESSAGE_BYTES`] (an ellipsis says so).
fn cap(message: &mut String) {
    const ELLIPSIS: char = '…';
    if message.len() > MAX_MESSAGE_BYTES {
        let keep = start_of(message, MAX_MESSAGE_BYTES - ELLIPSIS.len_utf8()).len();
        message.truncate(keep);
        message.push(ELLIPSIS);
    }
}

/// Message start of the error of an interrupted `COMMIT` (see [`outcome_unknown`]).
pub const COMMIT_UNKNOWN: &str = "the commit of the import was interrupted: whether the rows \
     were written is unknown, check the table before importing again";

/// Message start of the error of a rollback that could not be confirmed (see
/// [`outcome_unknown`]).
pub const ROLLBACK_UNCONFIRMED: &str = "the import was stopped but its rollback could not be \
     confirmed: the connection was closed so that the server discards the transaction, \
     check the table before importing again";

fn commit_unknown(cause: &AppError) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!(
            "{COMMIT_UNKNOWN} ({})",
            start_of(&cause.message, MAX_CAUSE_BYTES)
        ),
    )
}

fn rollback_unconfirmed(cause: &AppError) -> AppError {
    AppError::new(
        ErrorKind::Connection,
        format!(
            "{ROLLBACK_UNCONFIRMED} ({})",
            start_of(&cause.message, MAX_CAUSE_BYTES)
        ),
    )
}

/// True for the error of a bulk insert that did not end in a known state: its `COMMIT`
/// was interrupted (the rows may or may not be written), or its rollback could not be
/// confirmed (the connection was abandoned with the transaction open). Every other `Err`
/// of `insert_batches` means nothing was written.
pub fn outcome_unknown(e: &AppError) -> bool {
    e.kind == ErrorKind::Connection
        && (e.message.starts_with(COMMIT_UNKNOWN) || e.message.starts_with(ROLLBACK_UNCONFIRMED))
}

/// Errors that are not about a row: the link, a cancel, or a statement the driver itself
/// refuses to send. They end the insert with `Err`; the others are diagnosed.
fn aborts(e: &AppError) -> bool {
    matches!(
        e.kind,
        ErrorKind::ConnectionLost | ErrorKind::Connection | ErrorKind::Cancelled | ErrorKind::Invalid
    )
}

fn check_name(name: &str) -> AppResult<()> {
    if name.is_empty() {
        return Err(invalid("a table or column name is empty"));
    }
    if name.contains('\0') {
        return Err(invalid("a table or column name contains a NUL byte"));
    }
    Ok(())
}

/// A PostgreSQL type name as `format_type` writes it, the only thing [`build_insert`]
/// writes into the SQL besides quoted names: words (`timestamp with time zone`), dotted
/// and quoted names (`"My Schema"."t"`), array brackets (`integer[]`). Anything else
/// (parentheses, quotes, operators, comments, `;`) is refused: the type sits inside
/// `CAST(… AS <type>)` and must not be able to leave it. So are the spellings that would
/// cut a value to one character ([`ONE_CHARACTER_TYPES`]).
fn check_type_name(ty: &str) -> AppResult<()> {
    let bad = || invalid("a column type is not a plain type name");
    if ty.trim().is_empty() {
        return Err(bad());
    }
    let mut chars = ty.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // A quoted identifier, to its closing quote (`""` is a quote inside it).
            '"' => loop {
                match chars.next() {
                    None | Some('\0') => return Err(bad()),
                    Some('"') if chars.peek() == Some(&'"') => {
                        chars.next();
                    }
                    Some('"') => break,
                    Some(_) => {}
                }
            },
            '[' if chars.next() == Some(']') => {}
            // No `$` outside quotes: `$tag$` would open a dollar-quoted string, and
            // `format_type` quotes a name that holds one.
            c if c.is_alphanumeric() || matches!(c, '_' | '.' | ' ') => {}
            _ => return Err(bad()),
        }
    }
    let spelled = ty
        .trim()
        .trim_end_matches("[]")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if ONE_CHARACTER_TYPES.contains(&spelled.as_str()) {
        return Err(invalid(
            "a column type spelled without its length would cut the value: use the base \
             type's own name (bpchar, \"bit\")",
        ));
    }
    Ok(())
}

/// Spellings PostgreSQL reads as a length of 1: `CAST('hello'::text AS character)` is
/// `'h'`, without an error. `format_type(oid, -1)`, where base types come from, never
/// writes them (`bpchar`, `"bit"`).
const ONE_CHARACTER_TYPES: [&str; 6] = [
    "character",
    "char",
    "bit",
    "nchar",
    "national character",
    "national char",
];

/// Refuses a target no statement may be built for: a dialect without bulk inserts
/// ([`BULK_NOT_SUPPORTED`]), no column, an empty name or one with a NUL byte (no engine has
/// such a name, and a driver could cut the text there), a column listed twice and, on
/// PostgreSQL, a base type that is not a plain type name.
pub fn check_target(d: Dialect, t: &BulkTarget) -> AppResult<()> {
    bulk_dialect(d)?;
    if t.columns.is_empty() {
        return Err(invalid("no column to insert into"));
    }
    if let Some(schema) = &t.object.schema {
        check_name(schema)?;
    }
    check_name(&t.object.name)?;
    let mut seen = HashSet::with_capacity(t.columns.len());
    for c in &t.columns {
        check_name(&c.name)?;
        if !seen.insert(c.name.as_str()) {
            return Err(invalid("a column is listed twice"));
        }
        if d == Dialect::Postgres && !c.binary {
            check_type_name(&c.base_type)?;
        }
    }
    Ok(())
}

/// The hex digits of a `0x<hex pairs>` field (`None` for anything else).
fn hex_digits(text: &str) -> Option<&str> {
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    (digits.len().is_multiple_of(2) && digits.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(digits)
}

/// The bytes a binary column gets for a field: those of `0x<hex pairs>` (what the export
/// writes), else the UTF-8 bytes of the text.
pub fn binary_field(text: &str) -> Vec<u8> {
    hex_digits(text)
        .and_then(decode_hex)
        .unwrap_or_else(|| text.as_bytes().to_vec())
}

/// Bytes `row` takes in a statement (its values plus [`PARAM_OVERHEAD`] each).
fn row_bytes(t: &BulkTarget, row: &BulkRow) -> usize {
    row.values
        .iter()
        .zip(&t.columns)
        .map(|(v, c)| match v {
            None => 1,
            Some(text) if c.binary => {
                PARAM_OVERHEAD + hex_digits(text).map_or(text.len(), |h| h.len() / 2)
            }
            Some(text) => PARAM_OVERHEAD + text.len(),
        })
        .sum()
}

/// `INSERT INTO <t> (<cols>) VALUES (…), (…)` for `rows`, every value a bound parameter
/// (see the module docs). `Invalid` for a target [`check_target`] refuses, no row, or a
/// row without exactly one value per column.
pub fn build_insert(d: Dialect, t: &BulkTarget, rows: &[BulkRow]) -> AppResult<Statement> {
    check_target(d, t)?;
    if rows.is_empty() {
        return Err(invalid("no row to insert"));
    }
    let mut b = Builder::new(d);
    b.sql.push_str("INSERT INTO ");
    b.sql.push_str(&qualified(d, &t.object));
    b.sql.push_str(" (");
    for (i, c) in t.columns.iter().enumerate() {
        if i > 0 {
            b.sql.push_str(", ");
        }
        b.sql.push_str(&quote_ident(d, &c.name));
    }
    b.sql.push_str(") VALUES ");
    for (i, row) in rows.iter().enumerate() {
        if row.values.len() != t.columns.len() {
            return Err(wrong_value_count(t, row));
        }
        b.sql.push_str(if i > 0 { ", (" } else { "(" });
        for (j, (value, column)) in row.values.iter().zip(&t.columns).enumerate() {
            if j > 0 {
                b.sql.push_str(", ");
            }
            let piece = match value {
                None => "NULL".to_string(),
                Some(text) if column.binary => {
                    let p = b.bytes(binary_field(text));
                    // The parameter is `bytea` whatever the column is (a domain over it).
                    if d == Dialect::Postgres {
                        format!("CAST({p} AS bytea)")
                    } else {
                        p
                    }
                }
                Some(text) => b.typed(text, &column.base_type),
            };
            b.sql.push_str(&piece);
        }
        b.sql.push(')');
    }
    Ok(b.finish())
}

fn wrong_value_count(t: &BulkTarget, row: &BulkRow) -> AppError {
    invalid(format!(
        "{} values for {} columns",
        row.values.len(),
        t.columns.len()
    ))
}

/// The statements around the inserts. `begin` opens the transaction; `after_prelude` runs
/// after a prelude (MySQL: DDL commits and leaves the session in autocommit, so the
/// transaction is opened again before the first row).
#[derive(Debug, Clone, PartialEq)]
pub struct TxScript {
    pub begin: Vec<String>,
    pub after_prelude: Vec<String>,
    pub commit: String,
    pub rollback: String,
}

/// The transaction script of a dialect. Lock waits are bounded like a grid commit
/// (`dml::apply_lock_timeout_secs`); MySQL / MariaDB get `STRICT_ALL_TABLES` on top of the
/// session's `sql_mode` (no silent conversion), SQLite takes its write lock at once.
pub fn tx_script(d: Dialect) -> AppResult<TxScript> {
    let secs = dml::apply_lock_timeout_secs();
    let (begin, after_prelude) = match d {
        Dialect::Postgres => (
            vec![
                "BEGIN".to_string(),
                format!("SET LOCAL lock_timeout = '{secs}s'"),
            ],
            vec![],
        ),
        Dialect::MySql => (
            vec![
                format!("SET SESSION innodb_lock_wait_timeout = {secs}"),
                // NULLIF: an empty sql_mode must not leave an empty element in the list.
                "SET SESSION sql_mode = CONCAT_WS(',', NULLIF(@@SESSION.sql_mode, ''), \
                 'STRICT_ALL_TABLES')"
                    .to_string(),
                "START TRANSACTION".to_string(),
            ],
            vec!["START TRANSACTION".to_string()],
        ),
        Dialect::Sqlite => (vec!["BEGIN IMMEDIATE".to_string()], vec![]),
        Dialect::SqlServer => (vec!["BEGIN TRANSACTION".to_string()], vec![]),
        Dialect::ClickHouse => return Err(invalid(BULK_NOT_SUPPORTED)),
    };
    // MySQL / MariaDB: a plain COMMIT / ROLLBACK follows the session's `completion_type`
    // (CHAIN opens a new transaction, RELEASE drops the connection, #826).
    let (commit, rollback) = match d {
        Dialect::MySql => (COMMIT_NO_CHAIN, MYSQL_ROLLBACK),
        _ => ("COMMIT", "ROLLBACK"),
    };
    Ok(TxScript {
        begin,
        after_prelude,
        commit: commit.to_string(),
        rollback: rollback.to_string(),
    })
}

/// A connection held for the whole bulk insert: what [`run_bulk`] runs its statements on.
/// Each driver implements it under its own lock.
#[async_trait]
pub trait TxExec: Send {
    /// One statement of the [`TxScript`]: no parameter, no row kept.
    async fn batch(&mut self, sql: &str) -> AppResult<()>;
    /// One `INSERT` of [`build_insert`]: the rows it wrote.
    async fn run(&mut self, stmt: &Statement) -> AppResult<u64>;
    /// One statement of the caller's prelude (exactly one: the driver refuses more).
    async fn prelude(&mut self, sql: &str) -> AppResult<()> {
        self.batch(sql).await
    }
    /// Called once, when the transaction is open and the prelude ran: the engine's limits,
    /// read from the server. May refuse the target (`Invalid`).
    async fn limits(&mut self, _target: &BulkTarget) -> AppResult<BulkLimits> {
        Ok(BulkLimits::default())
    }
    /// The warnings of the `run` calls so far, taken once after the commit.
    fn take_warnings(&mut self) -> BulkWarnings {
        BulkWarnings::default()
    }
    /// After a `COMMIT` that returned an error: true when the engine guarantees that
    /// nothing was committed, whatever the error was (SQLite). `false`: only the error
    /// itself tells (a link lost on a `COMMIT` is an unknown outcome).
    async fn commit_refused(&mut self) -> bool {
        false
    }
    /// The transaction could not be rolled back: the connection must go AT ONCE, so that
    /// the server ends the transaction (the session is lost). Nothing is sent after it.
    async fn abandon(&mut self) {}
    /// `false` before a `ROLLBACK`, `true` once it went through (a diagnosis may follow):
    /// while held, the driver's canceller sends nothing, and a cancel already on its way
    /// has reached the server or given up: past the statements, a cancel could only reach
    /// the `ROLLBACK` (#815).
    async fn cancels(&mut self, _on: bool) {}
}

/// Rolls back. Cancels are held meanwhile ([`TxExec::cancels`]): one re-sent while the
/// import ends could only reach the `ROLLBACK`. A `ROLLBACK` refused as cancelled (a
/// PostgreSQL cancel request does that, 57014) is sent again ([`retry::until_through`]).
/// Returns whether the transaction is ended. An open transaction must never outlive the
/// insert: when the `ROLLBACK` does not get through the connection is abandoned, and
/// nothing more may be sent on it (a statement sent now could run inside the transaction,
/// or commit it: MySQL's `START TRANSACTION` does).
async fn rollback<E: TxExec>(exec: &mut E, script: &TxScript) -> bool {
    exec.cancels(false).await;
    let sent = retry::until_through(exec, &script.rollback, |e, sql| e.batch(sql)).await;
    if sent.is_err() {
        exec.abandon().await;
        return false;
    }
    exec.cancels(true).await;
    true
}

/// Ends the transaction because of `cause`. `Err` when the rollback could not be
/// confirmed: the connection is abandoned and the caller returns that error at once. It
/// is `cause` itself when the link was already lost (the server discards the transaction
/// of a connection it lost), else the error [`outcome_unknown`] recognises.
async fn undo<E: TxExec>(exec: &mut E, script: &TxScript, cause: &AppError) -> AppResult<()> {
    if rollback(exec, script).await {
        return Ok(());
    }
    Err(if cause.kind == ErrorKind::ConnectionLost {
        cause.clone()
    } else {
        rollback_unconfirmed(cause)
    })
}

/// `begin`, the prelude, and what follows it.
async fn open<E: TxExec>(exec: &mut E, script: &TxScript, prelude: &[String]) -> AppResult<()> {
    for sql in &script.begin {
        exec.batch(sql).await?;
    }
    for sql in prelude {
        exec.prelude(sql).await?;
    }
    if !prelude.is_empty() {
        for sql in &script.after_prelude {
            exec.batch(sql).await?;
        }
    }
    Ok(())
}

/// Rows per statement under `limits` for `ncols` columns.
fn rows_per_statement(ncols: usize, limits: &BulkLimits) -> usize {
    (limits.max_params / ncols.max(1))
        .min(limits.max_rows)
        .max(1)
}

/// Cuts a batch into statements within `limits`: rows, parameters and bytes. A row larger
/// than `max_bytes` goes alone.
fn split<'a>(t: &BulkTarget, rows: &'a [BulkRow], limits: &BulkLimits) -> Vec<&'a [BulkRow]> {
    let per = rows_per_statement(t.columns.len(), limits);
    let mut out = Vec::new();
    let (mut start, mut bytes) = (0, 0usize);
    for (i, row) in rows.iter().enumerate() {
        let size = row_bytes(t, row);
        if i > start && (i - start == per || bytes.saturating_add(size) > limits.max_bytes) {
            out.push(&rows[start..i]);
            start = i;
            bytes = 0;
        }
        bytes = bytes.saturating_add(size);
    }
    if start < rows.len() {
        out.push(&rows[start..]);
    }
    out
}

/// The first row of `rows` that cannot be sent at all: not one value per column, or
/// larger than the server takes.
fn refused_row(t: &BulkTarget, rows: &[BulkRow], limits: &BulkLimits) -> Option<BulkFailure> {
    rows.iter().find_map(|row| {
        let error = if row.values.len() != t.columns.len() {
            wrong_value_count(t, row)
        } else {
            let limit = limits.row_limit?;
            let size = row_bytes(t, row);
            if size <= limit.bytes {
                return None;
            }
            invalid(format!(
                "the row needs {size} bytes, more than this server accepts in one statement \
                 ({}: {} bytes)",
                limit.setting, limit.bytes
            ))
        };
        Some(BulkFailure {
            line: Some(row.line),
            lines: None,
            error,
        })
    })
}

fn failed(failure: BulkFailure) -> BulkOutcome {
    BulkOutcome {
        failure: Some(failure),
        ..BulkOutcome::default()
    }
}

/// The next batch, or `None` when `cancelled` says so first (checked every
/// [`CANCEL_POLL`]: a producer that stalls must not make the insert deaf to a cancel).
async fn next_item(
    rx: &mut BulkReceiver,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Option<Option<BulkItem>> {
    loop {
        if cancelled() {
            return None;
        }
        if let Ok(item) = tokio::time::timeout(CANCEL_POLL, rx.recv()).await {
            return Some(item);
        }
    }
}

/// What [`run_bulk`] works with, for the diagnosis.
struct Job<'a> {
    d: Dialect,
    script: &'a TxScript,
    prelude: &'a [String],
    target: &'a BulkTarget,
    cancelled: &'a (dyn Fn() -> bool + Sync),
}

/// The statement of `rows` failed with `original` and everything is rolled back: finds the
/// row. The rows run one by one in a new transaction (same `begin`, same prelude) that is
/// always rolled back. The first that fails alone is the failure; none (a conflict with a
/// row written before, now rolled back), or a transaction that cannot be opened again:
/// the line range of the statement, with the original error.
async fn diagnose<E: TxExec>(
    exec: &mut E,
    job: &Job<'_>,
    rows: &[BulkRow],
    original: AppError,
) -> AppResult<BulkFailure> {
    let (first, last) = match (rows.first(), rows.last()) {
        (Some(first), Some(last)) => (first.line, last.line),
        _ => (0, 0),
    };
    if rows.len() == 1 {
        return Ok(BulkFailure {
            line: Some(first),
            lines: None,
            error: original,
        });
    }
    let range = BulkFailure {
        line: None,
        lines: Some((first, last)),
        error: original,
    };
    if let Err(e) = open(exec, job.script, job.prelude).await {
        undo(exec, job.script, &e).await?;
        return if aborts(&e) { Err(e) } else { Ok(range) };
    }
    let mut found = None;
    for row in rows {
        if (job.cancelled)() {
            let e = cancelled_error();
            undo(exec, job.script, &e).await?;
            return Err(e);
        }
        let run = match build_insert(job.d, job.target, std::slice::from_ref(row)) {
            Ok(stmt) => exec.run(&stmt).await,
            Err(e) => Err(e),
        };
        match run {
            Ok(_) => {}
            Err(e) if aborts(&e) => {
                undo(exec, job.script, &e).await?;
                return Err(e);
            }
            Err(e) => {
                found = Some(BulkFailure {
                    line: Some(row.line),
                    lines: None,
                    error: e,
                });
                break;
            }
        }
    }
    // Never kept, whatever was found.
    undo(exec, job.script, &range.error).await?;
    Ok(found.unwrap_or(range))
}

/// Writes every row of `rx` to `target` in one transaction on `exec` (see the module
/// docs): `begin`, `prelude` (the caller's statements, e.g. a `CREATE TABLE`, one each),
/// the inserts, `commit`. `progress` gets the rows written so far after each statement.
///
/// - `Ok` without `failure`: committed, `inserted` rows as the server counted them.
/// - `Ok` with a `failure`: rolled back, nothing written. A statement the database refused
///   (diagnosed to its line or line range), a row that cannot be sent, a `COMMIT` the
///   database refused, or the reader's own failure (`Err` received from `rx`).
/// - `Err`: rolled back, nothing written (`Cancelled`, a lost connection, a refused target
///   or prelude), except the errors [`outcome_unknown`] recognises.
///
/// Messages are cut to [`MAX_MESSAGE_BYTES`].
pub async fn run_bulk<E: TxExec>(
    exec: &mut E,
    d: Dialect,
    prelude: &[String],
    target: &BulkTarget,
    rx: &mut BulkReceiver,
    cancelled: &(dyn Fn() -> bool + Sync),
    progress: &(dyn Fn(u64) + Sync),
) -> AppResult<BulkOutcome> {
    match transact(exec, d, prelude, target, rx, cancelled, progress).await {
        Ok(mut outcome) => {
            if let Some(failure) = &mut outcome.failure {
                cap(&mut failure.error.message);
            }
            outcome.warning_samples.iter_mut().for_each(cap);
            Ok(outcome)
        }
        Err(mut e) => {
            cap(&mut e.message);
            Err(e)
        }
    }
}

/// [`run_bulk`], its messages as the database worded them.
async fn transact<E: TxExec>(
    exec: &mut E,
    d: Dialect,
    prelude: &[String],
    target: &BulkTarget,
    rx: &mut BulkReceiver,
    cancelled: &(dyn Fn() -> bool + Sync),
    progress: &(dyn Fn(u64) + Sync),
) -> AppResult<BulkOutcome> {
    check_target(d, target)?;
    let script = tx_script(d)?;
    let job = Job {
        d,
        script: &script,
        prelude,
        target,
        cancelled,
    };
    if let Err(e) = open(exec, &script, prelude).await {
        undo(exec, &script, &e).await?;
        return Err(e);
    }
    let limits = match exec.limits(target).await {
        Ok(limits) if target.columns.len() <= limits.max_params => Ok(limits),
        Ok(limits) => Err(invalid(format!(
            "the table has more columns ({}) than one statement can bind here ({})",
            target.columns.len(),
            limits.max_params
        ))),
        Err(e) => Err(e),
    };
    let limits = match limits {
        Ok(limits) => limits,
        Err(e) => {
            undo(exec, &script, &e).await?;
            return Err(e);
        }
    };
    let mut inserted = 0u64;
    loop {
        // What stops the insert here, if anything: an error, or a failure to report.
        let stop = match next_item(rx, cancelled).await {
            None => Err(Err(cancelled_error())),
            Some(None) => break,
            Some(Some(Err(failure))) => Err(Ok(failure)),
            Some(Some(Ok(rows))) if !batch_is_bounded(&rows) => Err(Err(invalid(
                "a batch of rows is larger than the bulk insert allows: build batches \
                 with BulkBatcher",
            ))),
            Some(Some(Ok(rows))) => Ok(rows),
        };
        let rows = match stop {
            Ok(rows) => rows,
            Err(Err(e)) => {
                undo(exec, &script, &e).await?;
                return Err(e);
            }
            Err(Ok(failure)) => {
                undo(exec, &script, &failure.error).await?;
                return Ok(failed(failure));
            }
        };
        for chunk in split(target, &rows, &limits) {
            if cancelled() {
                let e = cancelled_error();
                undo(exec, &script, &e).await?;
                return Err(e);
            }
            if let Some(failure) = refused_row(target, chunk, &limits) {
                undo(exec, &script, &failure.error).await?;
                return Ok(failed(failure));
            }
            let run = match build_insert(d, target, chunk) {
                Ok(stmt) => exec.run(&stmt).await,
                Err(e) => Err(e),
            };
            match run {
                // The server's own count: a trigger or a conflict rule can skip rows.
                Ok(written) => {
                    inserted += written;
                    progress(inserted);
                }
                Err(e) if aborts(&e) => {
                    undo(exec, &script, &e).await?;
                    return Err(e);
                }
                Err(e) => {
                    // Only once the transaction is known to be ended: the diagnosis
                    // opens another one.
                    undo(exec, &script, &e).await?;
                    return diagnose(exec, &job, chunk, e).await.map(failed);
                }
            }
        }
    }
    // The last moment a cancel can still be honoured: past it, the commit decides.
    if cancelled() {
        let e = cancelled_error();
        undo(exec, &script, &e).await?;
        return Err(e);
    }
    let e = match exec.batch(&script.commit).await {
        Ok(()) => {
            let warnings = exec.take_warnings();
            return Ok(BulkOutcome {
                inserted,
                failure: None,
                warnings: warnings.count,
                warning_samples: warnings.samples,
            });
        }
        Err(e) => e,
    };
    // Asked before anything else is sent: what the engine knows about that commit.
    let refused = exec.commit_refused().await;
    if aborts(&e) && !refused {
        // Ends a transaction the commit left open; a no-op when it went through.
        rollback(exec, &script).await;
        return Err(commit_unknown(&e));
    }
    undo(exec, &script, &e).await?;
    if aborts(&e) {
        return Err(e);
    }
    Ok(failed(BulkFailure {
        line: None,
        lines: None,
        error: e,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use super::*;
    use crate::driver::query::SqlParam;

    fn target(cols: &[(&str, &str, bool)]) -> BulkTarget {
        BulkTarget {
            object: ObjectRef {
                schema: Some("s".into()),
                name: "t".into(),
            },
            columns: cols
                .iter()
                .map(|(name, base_type, binary)| BulkColumn {
                    name: (*name).into(),
                    base_type: (*base_type).into(),
                    binary: *binary,
                })
                .collect(),
        }
    }

    fn row(line: u64, values: &[Option<&str>]) -> BulkRow {
        BulkRow {
            line,
            values: values.iter().map(|v| v.map(String::from)).collect(),
        }
    }

    /// Rows `from..=to` of a one-column target: line `n` holds the value `n`.
    fn rows(from: u64, to: u64) -> Vec<BulkRow> {
        (from..=to)
            .map(|n| row(n, &[Some(&n.to_string())]))
            .collect()
    }

    fn one_column() -> BulkTarget {
        target(&[("id", "integer", false)])
    }

    fn query_error(msg: &str) -> AppError {
        AppError::new(ErrorKind::Query, msg)
    }

    /// Records what runs and fails on demand.
    #[derive(Default)]
    struct Mock {
        /// `batch <sql>`, `prelude <sql>`, `run <values, comma-separated>`.
        log: Vec<String>,
        /// A `run` holding one of these values fails (a row the database refuses).
        bad_values: Vec<String>,
        /// What such a `run` fails with (default: a `Query` error, "invalid input").
        bad_value_error: Option<AppError>,
        /// Rows each `run` reports as written (default: every row it was given).
        written: Option<u64>,
        /// What [`TxExec::commit_refused`] answers.
        commit_refused: bool,
        /// The `run` calls (0-based) that fail once whatever they hold.
        bad_runs: Vec<usize>,
        /// Script statements that fail, with their error (each time).
        bad_batches: Vec<(String, AppError)>,
        runs: usize,
        limits: Option<BulkLimits>,
        warnings: BulkWarnings,
        abandoned: bool,
        /// `ROLLBACK`s refused as cancelled (1317, 57014) before one goes through.
        refused_rollbacks: usize,
        /// The calls to [`TxExec::cancels`], with whether cancels were held when each
        /// `ROLLBACK` was sent (`rollback held` / `rollback live`).
        cancel_log: Vec<String>,
        held: bool,
    }

    #[async_trait]
    impl TxExec for Mock {
        async fn batch(&mut self, sql: &str) -> AppResult<()> {
            self.log.push(format!("batch {sql}"));
            if sql == "ROLLBACK" {
                let held = if self.held { "held" } else { "live" };
                self.cancel_log.push(format!("rollback {held}"));
                if self.refused_rollbacks > 0 {
                    self.refused_rollbacks -= 1;
                    return Err(AppError::new(ErrorKind::Cancelled, "query interrupted"));
                }
            }
            match self.bad_batches.iter().find(|(s, _)| s == sql) {
                Some((_, e)) => Err(e.clone()),
                None => Ok(()),
            }
        }

        async fn prelude(&mut self, sql: &str) -> AppResult<()> {
            self.log.push(format!("prelude {sql}"));
            Ok(())
        }

        async fn run(&mut self, stmt: &Statement) -> AppResult<u64> {
            let values: Vec<String> = stmt
                .params
                .iter()
                .map(|p| match p {
                    SqlParam::Text(t) => t.clone(),
                    SqlParam::Bytes(b) => format!("{b:?}"),
                })
                .collect();
            self.log.push(format!("run {}", values.join(",")));
            let n = self.runs;
            self.runs += 1;
            if self.bad_runs.contains(&n) {
                return Err(query_error("duplicate key"));
            }
            if values.iter().any(|v| self.bad_values.contains(v)) {
                return Err(self
                    .bad_value_error
                    .clone()
                    .unwrap_or_else(|| query_error("invalid input")));
            }
            Ok(self.written.unwrap_or(values.len() as u64))
        }

        async fn commit_refused(&mut self) -> bool {
            self.commit_refused
        }

        async fn limits(&mut self, _target: &BulkTarget) -> AppResult<BulkLimits> {
            Ok(self.limits.unwrap_or_default())
        }

        fn take_warnings(&mut self) -> BulkWarnings {
            std::mem::take(&mut self.warnings)
        }

        async fn abandon(&mut self) {
            self.abandoned = true;
        }

        async fn cancels(&mut self, on: bool) {
            self.held = !on;
            self.cancel_log.push(format!("cancels {}", if on { "on" } else { "off" }));
        }
    }

    /// A receiver holding `items`, its sender gone.
    fn feed(items: Vec<BulkItem>) -> BulkReceiver {
        let (tx, rx) = tokio::sync::mpsc::channel(items.len().max(1));
        for item in items {
            tx.try_send(item).expect("room for every item");
        }
        rx
    }

    async fn bulk(
        mock: &mut Mock,
        prelude: &[String],
        target: &BulkTarget,
        items: Vec<BulkItem>,
    ) -> AppResult<BulkOutcome> {
        let mut rx = feed(items);
        run_bulk(
            mock,
            Dialect::Sqlite,
            prelude,
            target,
            &mut rx,
            &|| false,
            &|_| {},
        )
        .await
    }

    #[test]
    fn batch_size_respects_param_limit() {
        assert_eq!(rows_per_batch(1), 500);
        assert_eq!(rows_per_batch(60), 500);
        assert_eq!(rows_per_batch(61), 491);
        assert_eq!(rows_per_batch(100), 300);
        assert_eq!(rows_per_batch(30_000), 1);
        assert_eq!(rows_per_batch(40_000), 1);
        assert_eq!(rows_per_batch(0), 500);
        for ncols in [1, 7, 60, 61, 100, 999, 30_000] {
            assert!(rows_per_batch(ncols) * ncols <= MAX_BATCH_PARAMS, "{ncols}");
        }
    }

    #[test]
    fn build_insert_multi_row_per_dialect() {
        let t = target(&[("id", "integer", false), ("we\"ird`]", "text", false)]);
        let rows = [
            row(1, &[Some("1"), Some("a")]),
            row(2, &[Some("2"), None]),
        ];
        let pg = build_insert(Dialect::Postgres, &t, &rows).unwrap();
        assert_eq!(
            pg.sql,
            "INSERT INTO \"s\".\"t\" (\"id\", \"we\"\"ird`]\") VALUES \
             (CAST($1::text AS integer), CAST($2::text AS text)), \
             (CAST($3::text AS integer), NULL)"
        );
        assert_eq!(
            pg.params,
            ["1", "a", "2"].map(|v| SqlParam::Text(v.into())).to_vec()
        );
        let my = build_insert(Dialect::MySql, &t, &rows).unwrap();
        assert_eq!(
            my.sql,
            "INSERT INTO `s`.`t` (`id`, `we\"ird``]`) VALUES (?, ?), (?, NULL)"
        );
        assert_eq!(my.params, pg.params);
        let lite = build_insert(Dialect::Sqlite, &t, &rows).unwrap();
        assert_eq!(
            lite.sql,
            "INSERT INTO \"s\".\"t\" (\"id\", \"we\"\"ird`]\") VALUES (?, ?), (?, NULL)"
        );
        assert_eq!(lite.params, pg.params);
    }

    /// Whatever the values hold, the SQL text is the same: they are parameters.
    #[test]
    fn values_never_reach_the_sql_text() {
        let t = target(&[("v", "text", false), ("b", "bytea", true)]);
        let hostile = "'); DROP TABLE t; -- \\' \" ` $1 ? \n";
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            let plain = build_insert(d, &t, &[row(1, &[Some("x"), Some("y")])]).unwrap();
            let odd = build_insert(d, &t, &[row(1, &[Some(hostile), Some(hostile)])]).unwrap();
            assert_eq!(plain.sql, odd.sql, "{d:?}");
            assert_eq!(
                odd.params,
                vec![
                    SqlParam::Text(hostile.into()),
                    SqlParam::Bytes(hostile.as_bytes().to_vec())
                ],
                "{d:?}"
            );
        }
    }

    #[test]
    fn binary_hex_fields_become_bytes() {
        assert_eq!(binary_field("0x00ff10"), vec![0x00, 0xff, 0x10]);
        assert_eq!(binary_field("0XAbCd"), vec![0xab, 0xcd]);
        assert_eq!(binary_field("0x"), Vec::<u8>::new());
        // Not hex pairs: the text itself, as UTF-8.
        assert_eq!(binary_field("0xabc"), b"0xabc".to_vec());
        assert_eq!(binary_field("0x+f"), b"0x+f".to_vec());
        assert_eq!(binary_field("héllo"), "héllo".as_bytes().to_vec());
        assert_eq!(binary_field(""), Vec::<u8>::new());
        let t = target(&[("b", "bytea", true), ("v", "text", false)]);
        let rows = [row(1, &[Some("0xfffe"), Some("0xfffe")]), row(2, &[None, None])];
        let pg = build_insert(Dialect::Postgres, &t, &rows).unwrap();
        assert_eq!(
            pg.sql,
            "INSERT INTO \"s\".\"t\" (\"b\", \"v\") VALUES \
             (CAST($1 AS bytea), CAST($2::text AS text)), (NULL, NULL)"
        );
        assert_eq!(
            pg.params,
            vec![
                SqlParam::Bytes(vec![0xff, 0xfe]),
                SqlParam::Text("0xfffe".into())
            ]
        );
        let my = build_insert(Dialect::MySql, &t, &rows).unwrap();
        assert_eq!(
            my.sql,
            "INSERT INTO `s`.`t` (`b`, `v`) VALUES (?, ?), (NULL, NULL)"
        );
        assert_eq!(my.params, pg.params);
    }

    #[test]
    fn names_with_nul_are_refused() {
        let ok = one_column();
        let mut schema = ok.clone();
        schema.object.schema = Some("a\0b".into());
        let mut table = ok.clone();
        table.object.name = "t\0".into();
        let mut column = ok.clone();
        column.columns[0].name = "\0id".into();
        for d in [
            Dialect::Postgres,
            Dialect::MySql,
            Dialect::Sqlite,
            Dialect::SqlServer,
        ] {
            assert!(check_target(d, &ok).is_ok(), "{d:?}");
            for bad in [&schema, &table, &column] {
                let e = build_insert(d, bad, &rows(1, 1)).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{d:?}");
                assert!(e.message.contains("NUL"), "{}", e.message);
            }
        }
        let mut empty = ok.clone();
        empty.columns[0].name = String::new();
        assert_eq!(
            check_target(Dialect::Sqlite, &empty).unwrap_err().kind,
            ErrorKind::Invalid
        );
        let none = BulkTarget {
            object: ok.object.clone(),
            columns: vec![],
        };
        assert_eq!(
            check_target(Dialect::Sqlite, &none).unwrap_err().kind,
            ErrorKind::Invalid
        );
        let twice = target(&[("a", "text", false), ("a", "text", false)]);
        assert_eq!(
            check_target(Dialect::Sqlite, &twice).unwrap_err().kind,
            ErrorKind::Invalid
        );
    }

    #[test]
    fn type_names_are_checked_on_postgres() {
        for ok in [
            "integer",
            "character varying",
            "timestamp with time zone",
            "double precision",
            "numeric",
            "integer[]",
            "\"char\"",
            "public.citext",
            "\"My Schema\".\"we\"\"ird; -- $t$ type\"[]",
            "été",
            "bpchar",
            "bpchar[]",
            "\"bit\"",
            "bit varying",
            "character varying",
        ] {
            assert!(check_type_name(ok).is_ok(), "{ok}");
        }
        // A length of 1 PostgreSQL would cut the value to, without an error.
        for cut in [
            "character",
            "CHAR",
            "bit",
            "nchar",
            " national   character ",
            "character[]",
            "char[][]",
        ] {
            let e = check_type_name(cut).unwrap_err();
            assert!(e.message.contains("bpchar"), "{cut:?}: {}", e.message);
        }
        for bad in [
            "",
            "  ",
            "integer); DROP TABLE t; --",
            "integer)",
            "numeric(12,2)",
            "text; SELECT 1",
            "text -- x",
            "text /* x */",
            "text'",
            "\"open",
            "\"nul\0\"",
            "int[1]",
            "int[",
            "a,b",
            "a\nb",
            // A dollar outside quotes could open a dollar-quoted string.
            "a$b",
            "$tag$ x $tag$",
            "$$",
        ] {
            assert!(check_type_name(bad).is_err(), "{bad:?}");
        }
        let hostile = target(&[("v", "integer); DROP TABLE t; --", false)]);
        let e = build_insert(Dialect::Postgres, &hostile, &rows(1, 1)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        // Only PostgreSQL writes the type; the others never read it.
        assert!(build_insert(Dialect::MySql, &hostile, &rows(1, 1)).is_ok());
        // A binary column's type is not written either.
        let binary = target(&[("b", "whatever (", true)]);
        assert!(build_insert(Dialect::Postgres, &binary, &rows(1, 1)).is_ok());
    }

    #[test]
    fn statements_are_split_by_rows_params_and_bytes() {
        let t = one_column();
        let lines = |chunks: Vec<&[BulkRow]>| -> Vec<(u64, u64)> {
            chunks
                .iter()
                .map(|c| (c[0].line, c[c.len() - 1].line))
                .collect()
        };
        let all = rows(1, 1200);
        // Rows.
        assert_eq!(
            lines(split(&t, &all, &BulkLimits::default())),
            [(1, 500), (501, 1000), (1001, 1200)]
        );
        // Parameters: 100 columns, 250 parameters at most: 2 rows per statement.
        let wide = target(&[("c", "text", false); 100]);
        let wide_rows: Vec<BulkRow> = (1..=5).map(|n| row(n, &[Some("x"); 100])).collect();
        let small = BulkLimits {
            max_params: 250,
            ..BulkLimits::default()
        };
        assert_eq!(lines(split(&wide, &wide_rows, &small)), [(1, 2), (3, 4), (5, 5)]);
        // Fewer parameters than columns still sends one row (refused by `run_bulk` before).
        let tiny = BulkLimits {
            max_params: 10,
            ..BulkLimits::default()
        };
        assert_eq!(split(&wide, &wide_rows, &tiny).len(), 5);
        // Bytes: 100-byte values, 250 bytes per statement: two rows each; a row above the
        // bound goes alone.
        let text = "x".repeat(100);
        let big = "y".repeat(1000);
        let fat = vec![
            row(1, &[Some(&text)]),
            row(2, &[Some(&text)]),
            row(3, &[Some(&text)]),
            row(4, &[Some(&big)]),
            row(5, &[Some(&text)]),
        ];
        let bytes = BulkLimits {
            max_bytes: 250,
            ..BulkLimits::default()
        };
        assert_eq!(lines(split(&t, &fat, &bytes)), [(1, 2), (3, 3), (4, 4), (5, 5)]);
        assert!(split(&t, &[], &bytes).is_empty());
        // A binary field counts its bytes, not its hex digits.
        let b = target(&[("b", "bytea", true)]);
        let hex = format!("0x{}", "ab".repeat(100));
        assert_eq!(row_bytes(&b, &row(1, &[Some(&hex)])), 100 + PARAM_OVERHEAD);
        assert_eq!(row_bytes(&t, &row(1, &[Some(&hex)])), 202 + PARAM_OVERHEAD);
        assert_eq!(row_bytes(&t, &row(1, &[None])), 1);
    }

    /// Batches are bounded by rows and by bytes, and a batch that is not is refused.
    #[tokio::test]
    async fn batches_are_bounded_in_bytes_as_well_as_rows() {
        // Rows: 3 columns, 500 rows per batch.
        let mut by_rows = BulkBatcher::new(3);
        let mut sizes = Vec::new();
        for n in 1..=1100u64 {
            if let Some(batch) = by_rows.push(row(n, &[Some("a"), None, Some("b")])) {
                sizes.push(batch.len());
            }
        }
        sizes.extend(by_rows.finish().map(|b| b.len()));
        assert_eq!(sizes, [500, 500, 100]);
        assert!(BulkBatcher::new(1).finish().is_none());
        // Bytes: 1 MiB records close a batch at MAX_BATCH_BYTES, far below 500 rows.
        let mib = "x".repeat(1024 * 1024);
        let mut by_bytes = BulkBatcher::new(1);
        let mut batches = Vec::new();
        for n in 1..=10u64 {
            batches.extend(by_bytes.push(row(n, &[Some(&mib)])));
        }
        batches.extend(by_bytes.finish());
        let sizes: Vec<usize> = batches.iter().map(Vec::len).collect();
        assert_eq!(sizes, [4, 4, 2]);
        for batch in &batches {
            let bytes: usize = batch.iter().map(row_text_bytes).sum();
            assert!(bytes <= MAX_BATCH_BYTES, "{bytes}");
            assert!(batch_is_bounded(batch));
        }
        // A record larger than the bound is a batch of its own.
        let huge = "y".repeat(MAX_BATCH_BYTES + 1);
        let mut alone = BulkBatcher::new(1);
        assert!(alone.push(row(1, &[Some("small")])).is_none());
        let batch = alone.push(row(2, &[Some(&huge)])).expect("closed by the big record");
        assert_eq!(batch.len(), 2);
        assert!(batch_is_bounded(&batch));
        assert!(alone.push(row(3, &[Some(&huge)])).is_some());
        // What the batcher never builds: rows after the bound was reached.
        let unbounded = vec![row(1, &[Some(&huge)]), row(2, &[Some("x")])];
        assert!(!batch_is_bounded(&unbounded));
        let mut mock = Mock::default();
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2)), Ok(unbounded)])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("BulkBatcher"), "{}", err.message);
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1,2", "batch ROLLBACK"]
        );
    }

    #[tokio::test]
    async fn commit_after_all_batches() {
        let mut mock = Mock::default();
        let progress = Mutex::new(Vec::new());
        let mut rx = feed(vec![Ok(rows(1, 2)), Ok(rows(3, 3))]);
        let out = run_bulk(
            &mut mock,
            Dialect::Postgres,
            &[],
            &one_column(),
            &mut rx,
            &|| false,
            &|n| progress.lock().unwrap().push(n),
        )
        .await
        .unwrap();
        assert_eq!(out.inserted, 3);
        assert!(out.failure.is_none());
        assert_eq!(out.warnings, 0);
        assert_eq!(*progress.lock().unwrap(), [2, 3]);
        let lock = format!(
            "batch SET LOCAL lock_timeout = '{}s'",
            dml::apply_lock_timeout_secs()
        );
        assert_eq!(
            mock.log,
            ["batch BEGIN", lock.as_str(), "run 1,2", "run 3", "batch COMMIT"]
        );
        assert!(!mock.abandoned);
    }

    #[tokio::test]
    async fn failure_rolls_back_then_diagnoses_line() {
        let mut mock = Mock {
            bad_values: vec!["5".into()],
            ..Mock::default()
        };
        let out = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(1, 3)), Ok(rows(4, 6)), Ok(rows(7, 9))],
        )
        .await
        .unwrap();
        assert_eq!(out.inserted, 0);
        let failure = out.failure.expect("a failure");
        assert_eq!(failure.line, Some(5));
        assert_eq!(failure.lines, None);
        assert_eq!(failure.error.message, "invalid input");
        assert_eq!(
            mock.log,
            [
                "batch BEGIN IMMEDIATE",
                "run 1,2,3",
                "run 4,5,6",
                "batch ROLLBACK",
                // The diagnosis: the rows of the failed statement, one by one, never kept.
                "batch BEGIN IMMEDIATE",
                "run 4",
                "run 5",
                "batch ROLLBACK",
            ]
        );
    }

    #[tokio::test]
    async fn diagnosis_without_single_failure_reports_range() {
        // The second statement fails as a whole, none of its rows fails alone.
        let mut mock = Mock {
            bad_runs: vec![1],
            ..Mock::default()
        };
        let out = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(11, 13)), Ok(rows(14, 16))],
        )
        .await
        .unwrap();
        let failure = out.failure.expect("a failure");
        assert_eq!(failure.line, None);
        assert_eq!(failure.lines, Some((14, 16)));
        assert_eq!(failure.error.message, "duplicate key");
        assert_eq!(
            mock.log,
            [
                "batch BEGIN IMMEDIATE",
                "run 11,12,13",
                "run 14,15,16",
                "batch ROLLBACK",
                "batch BEGIN IMMEDIATE",
                "run 14",
                "run 15",
                "run 16",
                "batch ROLLBACK",
            ]
        );
    }

    /// A statement of one row needs no second transaction: the row is known.
    #[tokio::test]
    async fn a_single_row_statement_is_its_own_diagnosis() {
        let mut mock = Mock {
            bad_values: vec!["2".into()],
            ..Mock::default()
        };
        let out = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(1, 1)), Ok(rows(2, 2))],
        )
        .await
        .unwrap();
        assert_eq!(out.failure.expect("a failure").line, Some(2));
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1", "run 2", "batch ROLLBACK"]
        );
    }

    #[tokio::test]
    async fn reader_failure_rolls_back() {
        let mut mock = Mock::default();
        let reader = BulkFailure {
            line: Some(7),
            lines: None,
            error: AppError::new(ErrorKind::Invalid, "3 fields, expected 2"),
        };
        let out = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(1, 6)), Err(reader), Ok(rows(8, 9))],
        )
        .await
        .unwrap();
        assert_eq!(out.inserted, 0);
        let failure = out.failure.expect("the reader's failure");
        assert_eq!(failure.line, Some(7));
        assert_eq!(failure.error.message, "3 fields, expected 2");
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1,2,3,4,5,6", "batch ROLLBACK"]
        );
    }

    #[tokio::test]
    async fn cancel_between_batches_rolls_back() {
        let mut mock = Mock::default();
        let written = AtomicU64::new(0);
        let mut rx = feed(vec![Ok(rows(1, 2)), Ok(rows(3, 4))]);
        // Cancelled once the first statement is written.
        let err = run_bulk(
            &mut mock,
            Dialect::Sqlite,
            &[],
            &one_column(),
            &mut rx,
            &|| written.load(Ordering::SeqCst) > 0,
            &|n| written.store(n, Ordering::SeqCst),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert!(!outcome_unknown(&err));
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1,2", "batch ROLLBACK"]
        );
    }

    /// A producer that stalls does not make the insert deaf to a cancel.
    #[tokio::test(start_paused = true)]
    async fn cancel_while_waiting_for_rows() {
        let mut mock = Mock::default();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<BulkItem>(1);
        tx.send(Ok(rows(1, 2))).await.unwrap();
        let flag = AtomicBool::new(false);
        let target = one_column();
        let cancelled = || flag.load(Ordering::SeqCst);
        let progress = |_: u64| {};
        let run = run_bulk(
            &mut mock,
            Dialect::Sqlite,
            &[],
            &target,
            &mut rx,
            &cancelled,
            &progress,
        );
        let cancel = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            flag.store(true, Ordering::SeqCst);
        };
        let (out, ()) = tokio::join!(run, cancel);
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1,2", "batch ROLLBACK"]
        );
        // The sender is still there: the producer was not finished.
        drop(tx);
    }

    #[tokio::test]
    async fn prelude_runs_in_the_diagnosis_too() {
        let mut mock = Mock {
            bad_values: vec!["2".into()],
            ..Mock::default()
        };
        let prelude = vec!["CREATE TABLE t (id INTEGER)".to_string()];
        let mut rx = feed(vec![Ok(rows(1, 3))]);
        let out = run_bulk(
            &mut mock,
            Dialect::MySql,
            &prelude,
            &one_column(),
            &mut rx,
            &|| false,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(out.failure.expect("a failure").line, Some(2));
        let script = tx_script(Dialect::MySql).unwrap();
        let mut opening: Vec<String> = script.begin.iter().map(|s| format!("batch {s}")).collect();
        opening.push("prelude CREATE TABLE t (id INTEGER)".into());
        // MySQL: the prelude's DDL committed, the transaction is opened again.
        opening.push("batch START TRANSACTION".into());
        let mut expected = opening.clone();
        let end = format!("batch {}", script.rollback);
        expected.extend(["run 1,2,3".to_string(), end.clone()]);
        expected.extend(opening);
        expected.extend(["run 1", "run 2"].map(String::from));
        expected.push(end);
        assert_eq!(mock.log, expected);
        // Without a prelude nothing follows `begin`.
        let mut plain = Mock::default();
        let mut rx = feed(vec![Ok(rows(1, 1))]);
        run_bulk(
            &mut plain,
            Dialect::MySql,
            &[],
            &one_column(),
            &mut rx,
            &|| false,
            &|_| {},
        )
        .await
        .unwrap();
        assert_eq!(plain.log.len(), script.begin.len() + 2, "{:?}", plain.log);
    }

    #[test]
    fn tx_script_per_dialect() {
        let secs = dml::apply_lock_timeout_secs();
        let pg = tx_script(Dialect::Postgres).unwrap();
        assert_eq!(
            pg.begin,
            ["BEGIN".to_string(), format!("SET LOCAL lock_timeout = '{secs}s'")]
        );
        assert!(pg.after_prelude.is_empty());
        let my = tx_script(Dialect::MySql).unwrap();
        assert_eq!(my.begin.len(), 3);
        assert_eq!(
            my.begin[0],
            format!("SET SESSION innodb_lock_wait_timeout = {secs}")
        );
        assert!(my.begin[1].contains("STRICT_ALL_TABLES"), "{}", my.begin[1]);
        assert_eq!(my.begin[2], "START TRANSACTION");
        assert_eq!(my.after_prelude, ["START TRANSACTION"]);
        assert_eq!(
            tx_script(Dialect::Sqlite).unwrap().begin,
            ["BEGIN IMMEDIATE"]
        );
        for d in [Dialect::Postgres, Dialect::Sqlite, Dialect::SqlServer] {
            let s = tx_script(d).unwrap();
            assert_eq!((s.commit.as_str(), s.rollback.as_str()), ("COMMIT", "ROLLBACK"));
        }
        assert_eq!(
            (my.commit.as_str(), my.rollback.as_str()),
            (
                "COMMIT AND NO CHAIN NO RELEASE",
                "ROLLBACK AND NO CHAIN NO RELEASE"
            )
        );
    }

    #[tokio::test]
    async fn clickhouse_bulk_insert_is_refused() {
        // Refused before anything is built or sent: no statement, no transaction.
        let ch = Dialect::ClickHouse;
        let refused = |e: AppError| {
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, BULK_NOT_SUPPORTED)
            );
        };
        refused(check_target(ch, &one_column()).unwrap_err());
        refused(build_insert(ch, &one_column(), &rows(1, 1)).unwrap_err());
        refused(tx_script(ch).unwrap_err());
        let mut mock = Mock::default();
        let mut rx = feed(vec![Ok(rows(1, 1))]);
        let e = run_bulk(&mut mock, ch, &[], &one_column(), &mut rx, &|| false, &|_| {})
            .await
            .unwrap_err();
        refused(e);
        assert!(mock.log.is_empty(), "{:?}", mock.log);
    }

    /// A commit that is interrupted is neither a failure nor a success.
    #[tokio::test]
    async fn commit_lost_is_an_unknown_outcome() {
        for kind in [
            ErrorKind::ConnectionLost,
            ErrorKind::Connection,
            ErrorKind::Cancelled,
        ] {
            let mut mock = Mock {
                bad_batches: vec![("COMMIT".into(), AppError::new(kind, "link down"))],
                ..Mock::default()
            };
            let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2))])
                .await
                .unwrap_err();
            assert!(outcome_unknown(&err), "{kind:?}: {err:?}");
            assert_eq!(err.kind, ErrorKind::Connection, "{kind:?}");
            assert!(err.message.contains("unknown"), "{}", err.message);
            assert!(err.message.contains("link down"), "{}", err.message);
            assert_eq!(
                mock.log,
                [
                    "batch BEGIN IMMEDIATE",
                    "run 1,2",
                    "batch COMMIT",
                    "batch ROLLBACK"
                ],
                "{kind:?}"
            );
        }
        // Other errors of the same kinds are not "unknown".
        for e in [
            AppError::new(ErrorKind::Connection, "cannot connect"),
            AppError::new(ErrorKind::ConnectionLost, "connection lost"),
            cancelled_error(),
        ] {
            assert!(!outcome_unknown(&e), "{e:?}");
        }
    }

    /// A commit the database refuses (a deferred constraint) wrote nothing: a failure.
    #[tokio::test]
    async fn commit_refused_is_a_failure() {
        let mut mock = Mock {
            bad_batches: vec![("COMMIT".into(), query_error("deferred constraint"))],
            ..Mock::default()
        };
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2))])
            .await
            .unwrap();
        assert_eq!(out.inserted, 0);
        let failure = out.failure.expect("a failure");
        assert_eq!((failure.line, failure.lines), (None, None));
        assert_eq!(failure.error.message, "deferred constraint");
        assert_eq!(mock.log.last().map(String::as_str), Some("batch ROLLBACK"));
    }

    /// Late cancels can refuse several `ROLLBACK`s in a row (MySQL / MariaDB 1317,
    /// PostgreSQL 57014: the transaction stays open). Cancels are held from the first
    /// `ROLLBACK` on, a refused one is sent again, and the insert ends as it would have
    /// (rolled back, the failing line found): nothing abandoned (#815).
    #[tokio::test(start_paused = true)]
    async fn rollbacks_refused_as_cancelled_are_sent_again() {
        for refused in [1, 3, 5] {
            let mut mock = Mock {
                bad_values: vec!["3".into()],
                refused_rollbacks: refused,
                ..Mock::default()
            };
            let out = bulk(
                &mut mock,
                &[],
                &one_column(),
                vec![Ok(rows(1, 1)), Ok(rows(2, 3))],
            )
            .await
            .unwrap();
            assert_eq!(out.failure.expect("a failure").line, Some(3), "{refused}");
            assert!(!mock.abandoned, "{refused} refused");
            let rollbacks = mock.log.iter().filter(|l| *l == "batch ROLLBACK").count();
            // The first one, sent again `refused` times; then the diagnosis' own.
            assert_eq!(rollbacks, refused + 2, "{:?}", mock.log);
            // Every ROLLBACK goes out with cancels held; they are back on in between, for
            // the diagnosis.
            assert!(
                mock.cancel_log.iter().all(|l| l != "rollback live"),
                "{:?}",
                mock.cancel_log
            );
            let mut expected = vec!["cancels off".to_string()];
            expected.extend(std::iter::repeat_n("rollback held".to_string(), refused + 1));
            expected.extend(
                ["cancels on", "cancels off", "rollback held", "cancels on"].map(String::from),
            );
            assert_eq!(mock.cancel_log, expected, "{refused} refused");
        }
    }

    /// Refused as cancelled for longer than `retry::INTERRUPTED_BOUND`: the rollback is
    /// not confirmed, the connection is abandoned, nothing more is sent.
    #[tokio::test(start_paused = true)]
    async fn rollback_refused_past_the_bound_abandons_the_connection() {
        let mut mock = Mock {
            refused_rollbacks: usize::MAX,
            ..Mock::default()
        };
        let started = tokio::time::Instant::now();
        let reader = BulkFailure {
            line: Some(2),
            lines: None,
            error: AppError::new(ErrorKind::Invalid, "bad line"),
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 1)), Err(reader)])
            .await
            .unwrap_err();
        assert!(started.elapsed() >= retry::INTERRUPTED_BOUND);
        assert!(outcome_unknown(&err), "{err:?}");
        assert!(err.message.starts_with(ROLLBACK_UNCONFIRMED), "{}", err.message);
        assert!(mock.abandoned);
        assert_eq!(mock.log.last().map(String::as_str), Some("batch ROLLBACK"));
        assert_ne!(mock.cancel_log.last().map(String::as_str), Some("cancels on"));
    }

    /// A rollback that fails: the connection is abandoned and NOTHING more is sent on it.
    /// No diagnosis: its `begin` would run inside the open transaction (on MySQL,
    /// `START TRANSACTION` commits it). And the answer is not "nothing was written".
    #[tokio::test]
    async fn nothing_is_sent_after_a_failed_rollback() {
        let mut mock = Mock {
            bad_values: vec!["3".into()],
            bad_batches: vec![("ROLLBACK".into(), query_error("interrupted"))],
            ..Mock::default()
        };
        let err = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(1, 1)), Ok(rows(2, 3))],
        )
        .await
        .unwrap_err();
        assert!(outcome_unknown(&err), "{err:?}");
        assert_eq!(err.kind, ErrorKind::Connection);
        assert!(err.message.starts_with(ROLLBACK_UNCONFIRMED), "{}", err.message);
        assert!(err.message.contains("invalid input"), "{}", err.message);
        assert!(mock.abandoned, "the transaction may still be open");
        let stopped = [
            "batch BEGIN IMMEDIATE",
            "run 1",
            "run 2,3",
            "batch ROLLBACK",
            "batch ROLLBACK",
        ];
        assert_eq!(mock.log, stopped);

        // The same for every other way to stop: a reader failure, a cancel, a refused commit.
        let reader = BulkFailure {
            line: Some(2),
            lines: None,
            error: AppError::new(ErrorKind::Invalid, "bad line"),
        };
        let mut mock = Mock {
            bad_batches: vec![("ROLLBACK".into(), query_error("interrupted"))],
            ..Mock::default()
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 1)), Err(reader)])
            .await
            .unwrap_err();
        assert!(outcome_unknown(&err), "{err:?}");
        assert!(mock.abandoned);
        assert_eq!(mock.log.last().map(String::as_str), Some("batch ROLLBACK"));
        assert_eq!(mock.log.len(), 4, "{:?}", mock.log);

        let mut mock = Mock {
            bad_batches: vec![
                ("COMMIT".into(), query_error("deferred constraint")),
                ("ROLLBACK".into(), query_error("interrupted")),
            ],
            ..Mock::default()
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 1))])
            .await
            .unwrap_err();
        assert!(outcome_unknown(&err), "{err:?}");
        assert!(err.message.starts_with(ROLLBACK_UNCONFIRMED), "{}", err.message);
        assert!(mock.abandoned);

        // The link was already lost: that is the answer (the server discards the
        // transaction of a connection it lost), and still nothing more is sent.
        let lost = AppError::new(ErrorKind::ConnectionLost, "connection lost");
        let mut mock = Mock {
            bad_values: vec!["3".into()],
            bad_value_error: Some(lost.clone()),
            bad_batches: vec![("ROLLBACK".into(), lost)],
            ..Mock::default()
        };
        let err = bulk(
            &mut mock,
            &[],
            &one_column(),
            vec![Ok(rows(1, 1)), Ok(rows(2, 3))],
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
        assert!(!outcome_unknown(&err));
        assert!(mock.abandoned);
        // A lost link is not sent the `ROLLBACK` again.
        assert_eq!(mock.log, stopped[..stopped.len() - 1]);
    }

    /// The diagnosis' own transaction is never kept: if it cannot be rolled back, the
    /// outcome is not known either.
    #[tokio::test]
    async fn a_diagnosis_that_cannot_be_rolled_back_is_not_a_failure() {
        /// Fails the ROLLBACK of the second transaction only.
        struct SecondRollbackFails {
            inner: Mock,
            rollbacks: usize,
        }

        #[async_trait]
        impl TxExec for SecondRollbackFails {
            async fn batch(&mut self, sql: &str) -> AppResult<()> {
                if sql == "ROLLBACK" {
                    self.rollbacks += 1;
                    if self.rollbacks > 1 {
                        self.inner.log.push("batch ROLLBACK".into());
                        return Err(query_error("interrupted"));
                    }
                }
                self.inner.batch(sql).await
            }
            async fn run(&mut self, stmt: &Statement) -> AppResult<u64> {
                self.inner.run(stmt).await
            }
            async fn abandon(&mut self) {
                self.inner.abandon().await;
            }
        }

        let mut exec = SecondRollbackFails {
            inner: Mock {
                bad_values: vec!["2".into()],
                ..Mock::default()
            },
            rollbacks: 0,
        };
        let mut rx = feed(vec![Ok(rows(1, 3))]);
        let err = run_bulk(
            &mut exec,
            Dialect::Sqlite,
            &[],
            &one_column(),
            &mut rx,
            &|| false,
            &|_| {},
        )
        .await
        .unwrap_err();
        assert!(outcome_unknown(&err), "{err:?}");
        assert!(exec.inner.abandoned);
        assert_eq!(
            exec.inner.log,
            [
                "batch BEGIN IMMEDIATE",
                "run 1,2,3",
                "batch ROLLBACK",
                "batch BEGIN IMMEDIATE",
                "run 1",
                "run 2",
                "batch ROLLBACK",
                "batch ROLLBACK",
            ]
        );
    }

    /// A database quotes the value it refuses, and a value can be tens of MiB: no message
    /// leaves `run_bulk` longer than `MAX_MESSAGE_BYTES`.
    #[tokio::test]
    async fn messages_are_capped() {
        // Two bytes per character: the cut must fall between two of them.
        let huge = format!("invalid input syntax for type integer: \"{}\"", "é".repeat(600_000));
        assert!(huge.len() > 1024 * 1024);
        let capped = |message: &str| {
            assert!(message.len() <= MAX_MESSAGE_BYTES, "{} bytes", message.len());
            assert!(message.ends_with('…'), "{message}");
        };
        // A row the database refuses, in a statement and alone.
        for items in [vec![Ok(rows(1, 3))], vec![Ok(rows(2, 2))]] {
            let mut mock = Mock {
                bad_values: vec!["2".into()],
                bad_value_error: Some(query_error(&huge)),
                ..Mock::default()
            };
            let out = bulk(&mut mock, &[], &one_column(), items).await.unwrap();
            let failure = out.failure.expect("a failure");
            assert_eq!(failure.line, Some(2));
            capped(&failure.error.message);
            assert!(failure.error.message.starts_with("invalid input syntax"));
        }
        // The reader's own failure.
        let mut mock = Mock::default();
        let reader = BulkFailure {
            line: Some(9),
            lines: None,
            error: AppError::new(ErrorKind::Invalid, huge.clone()),
        };
        let out = bulk(&mut mock, &[], &one_column(), vec![Err(reader)])
            .await
            .unwrap();
        capped(&out.failure.expect("the reader's failure").error.message);
        // Errors: a statement that aborts, an unknown outcome (still recognised).
        let mut mock = Mock {
            bad_values: vec!["2".into()],
            bad_value_error: Some(AppError::new(ErrorKind::ConnectionLost, huge.clone())),
            ..Mock::default()
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 3))])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
        capped(&err.message);
        let mut mock = Mock {
            bad_batches: vec![(
                "COMMIT".into(),
                AppError::new(ErrorKind::ConnectionLost, huge.clone()),
            )],
            ..Mock::default()
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 3))])
            .await
            .unwrap_err();
        assert!(outcome_unknown(&err));
        assert!(err.message.len() <= MAX_MESSAGE_BYTES, "{}", err.message.len());
        // Warnings quote values too.
        let mut mock = Mock {
            warnings: BulkWarnings {
                count: 1,
                samples: vec![huge.clone()],
            },
            ..Mock::default()
        };
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 3))])
            .await
            .unwrap();
        capped(&out.warning_samples[0]);
        // A short message is left alone.
        let mut short = "é".repeat(MAX_MESSAGE_BYTES / 2);
        cap(&mut short);
        assert_eq!(short.len(), MAX_MESSAGE_BYTES);
        assert!(!short.ends_with('…'));
    }

    /// Rows written are the server's count, not the rows sent (a trigger, a rule or a
    /// conflict clause can skip some).
    #[tokio::test]
    async fn inserted_is_what_the_server_counted() {
        let mut mock = Mock {
            written: Some(1),
            ..Mock::default()
        };
        let progress = Mutex::new(Vec::new());
        let mut rx = feed(vec![Ok(rows(1, 3)), Ok(rows(4, 6))]);
        let out = run_bulk(
            &mut mock,
            Dialect::Sqlite,
            &[],
            &one_column(),
            &mut rx,
            &|| false,
            &|n| progress.lock().unwrap().push(n),
        )
        .await
        .unwrap();
        assert!(out.failure.is_none());
        assert_eq!(out.inserted, 2);
        assert_eq!(*progress.lock().unwrap(), [1, 2]);
    }

    /// An engine that knows a failed `COMMIT` committed nothing (SQLite) settles it: an
    /// interrupt that lands on the commit is a cancel, not an unknown outcome.
    #[tokio::test]
    async fn a_commit_the_engine_knows_failed_is_not_unknown() {
        let mut mock = Mock {
            bad_batches: vec![("COMMIT".into(), cancelled_error())],
            commit_refused: true,
            ..Mock::default()
        };
        let err = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2))])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert!(!outcome_unknown(&err));
        assert_eq!(
            mock.log,
            [
                "batch BEGIN IMMEDIATE",
                "run 1,2",
                "batch COMMIT",
                "batch ROLLBACK"
            ]
        );
    }

    #[tokio::test]
    async fn a_row_over_the_row_limit_fails_with_its_line() {
        let mut mock = Mock {
            limits: Some(BulkLimits {
                row_limit: Some(RowLimit {
                    bytes: 64,
                    setting: "max_allowed_packet",
                }),
                ..BulkLimits::default()
            }),
            ..Mock::default()
        };
        let big = "x".repeat(100);
        let batch = vec![row(4, &[Some("ok")]), row(5, &[Some(&big)])];
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 3)), Ok(batch)])
            .await
            .unwrap();
        let failure = out.failure.expect("a failure");
        assert_eq!(failure.line, Some(5));
        assert_eq!(failure.error.kind, ErrorKind::Invalid);
        assert!(
            failure.error.message.contains("max_allowed_packet"),
            "{}",
            failure.error.message
        );
        // Nothing of the batch was sent.
        assert_eq!(
            mock.log,
            ["batch BEGIN IMMEDIATE", "run 1,2,3", "batch ROLLBACK"]
        );
        // A row with the wrong number of values: its line too, before anything is sent.
        let mut mock = Mock::default();
        let short = vec![row(1, &[Some("1")]), row(2, &[])];
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(short)])
            .await
            .unwrap();
        let failure = out.failure.expect("a failure");
        assert_eq!(failure.line, Some(2));
        assert_eq!(mock.log, ["batch BEGIN IMMEDIATE", "batch ROLLBACK"]);
    }

    #[tokio::test]
    async fn more_columns_than_parameters_is_refused() {
        let mut mock = Mock {
            limits: Some(BulkLimits {
                max_params: 2,
                ..BulkLimits::default()
            }),
            ..Mock::default()
        };
        let wide = target(&[("a", "text", false), ("b", "text", false), ("c", "text", false)]);
        let err = bulk(&mut mock, &[], &wide, vec![Ok(vec![row(1, &[None, None, None])])])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(mock.log, ["batch BEGIN IMMEDIATE", "batch ROLLBACK"]);
    }

    #[tokio::test]
    async fn a_refused_target_runs_nothing() {
        let mut mock = Mock::default();
        let mut bad = one_column();
        bad.columns[0].name = "a\0b".into();
        let err = bulk(&mut mock, &[], &bad, vec![Ok(rows(1, 1))])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(mock.log.is_empty(), "{:?}", mock.log);
    }

    #[tokio::test]
    async fn warnings_are_reported_when_committed() {
        let warnings = BulkWarnings {
            count: 3,
            samples: vec!["Warning 1265: Data truncated for column 'v' at row 1".into()],
        };
        let mut mock = Mock {
            warnings: warnings.clone(),
            ..Mock::default()
        };
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2))])
            .await
            .unwrap();
        assert_eq!(out.warnings, 3);
        assert_eq!(out.warning_samples, warnings.samples);
        // Rolled back: nothing was written, so nothing was adjusted either.
        let mut mock = Mock {
            warnings,
            bad_values: vec!["2".into()],
            ..Mock::default()
        };
        let out = bulk(&mut mock, &[], &one_column(), vec![Ok(rows(1, 2))])
            .await
            .unwrap();
        assert!(out.failure.is_some());
        assert_eq!(out.warnings, 0);
        assert!(out.warning_samples.is_empty());
    }

    #[test]
    fn bulk_row_debug_hides_values() {
        let secret = row(12, &[Some("s3cret"), None]);
        let shown = format!("{secret:?}");
        assert_eq!(shown, "BulkRow { line: 12, values: <2> }");
        assert!(!shown.contains("s3cret"));
    }
}
