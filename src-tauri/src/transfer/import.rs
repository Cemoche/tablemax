//! CSV import into an existing table (plan `2026-12-08-tablemax-import-export-01.md`,
//! Task 10) or a new one (Task 13): the file chosen in the native open dialog, its preview, the SQL the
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
//! - **Values as written, refused where the database would change them** ([`ValueRule`],
//!   read from the column's full type, modifiers included). Fields are bound as text (NULL
//!   for the NULL text), and every engine changes some values without an error:
//!   - MySQL / MariaDB, even in strict mode: `1.5` into an integer is rounded, `'1'` into a
//!     `BIT` is the byte 0x31, `'2'` into an `ENUM` is its second member and `'3'` into a
//!     `SET` its first two, fractional seconds beyond `DATETIME(n)` / `TIME(n)` /
//!     `TIMESTAMP(n)` and decimals beyond `DECIMAL(p,s)` / `FLOAT(m,d)` are rounded, `'69'`
//!     into `YEAR` is 2069. So: integers only, no more decimals or fractional digits than
//!     the column keeps, `0x<hex>` for `BIT`, exact members (a `SET` in its defined order)
//!     and four-digit years.
//!   - PostgreSQL casts to the type without its modifier, then the column rounds:
//!     `numeric(p,s)` takes no more than `s` decimals, `timestamp(n)` / `time(n)` /
//!     `interval(n)` no more than `n` fractional digits (6 without a modifier; an interval's
//!     every fractional part counts, since its units add up). A domain's
//!     own modifier is not known here (a domain stays unchecked).
//!   - Fractional seconds are counted after EVERY `.` of the value, with or without a colon
//!     (`1.5`, `100000.7`, `20240101T100000.6`, `1.5 seconds` are all fractions to the
//!     engines). This fails closed: a date written with dots (MySQL's `2024.01.01`) into
//!     a column without fractional digits is refused too.
//!   - SQLite, in a column of INTEGER or NUMERIC affinity (its own rules from the declared
//!     type; never TEXT, BLOB or REAL; both convert alike), after trimming the spaces
//!     SQLite trims (vertical tab and form feed included): an integer outside the 64-bit
//!     range would become a lossy REAL, and so would a real number of more than 15
//!     significant digits or out of the float range: refused. Other values keep SQLite's own typing (text stays text).
//!
//!   A refusal names the line and the column, never the value.
//! - **A new table** (`ImportTarget::New`, Task 13): its `CREATE TABLE` comes from
//!   [`super::ddl::create_table`] (names quoted and checked, types from the dialect's type
//!   vocabulary only) and is shown first in the confirmation's SQL; a name that exists (table
//!   or view) is refused before anything, on the browse connection and again on the job's.
//!   PostgreSQL and SQLite create the table inside the import's transaction (the prelude of
//!   `insert_batches`): a failure or a cancel leaves no table. MySQL / MariaDB commit a
//!   `CREATE TABLE` at once: it runs on the job's connection before the rows, and a failed or
//!   cancelled import drops that table (only one this job created); the failure says so, or
//!   says the table is left when the drop fails or the outcome is unknown. The value rules
//!   apply to the chosen types like to an existing table's.
//! - **Messages without values** of our own; a database's own message (which may quote the
//!   refused value) is cut by `driver::bulk` to `bulk::MAX_MESSAGE_BYTES`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use super::csv_in::{self, CsvPreview, CsvReadOptions, CsvRecords, Record};
use super::ddl::{self, NewColumn};
use super::infer::{self, KindReader};
use super::export::{FinalEvent, Idle, failed, strict};
use super::jobs::{Job, JobGuard, JobKind, Picked, Throttle, Transfers};
use super::{EventSink, TransferEvent, TransferStart};
use crate::driver::bulk::{
    self, BulkBatcher, BulkColumn, BulkFailure, BulkItem, BulkRow, BulkTarget,
};
use crate::driver::dml::render_preview;
use crate::driver::meta::{ColumnInfo, TableInfo};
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
/// How long the `DROP TABLE` of a MySQL / MariaDB table created by a failed import may take.
const DROP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Characters of a column name quoted in a message.
const NAME_CHARS: usize = 64;

pub const NOT_IMPORTABLE: &str = "import is not supported by this connection";
pub const NO_MAPPING: &str = "choose at least one column to import";
pub const VIEW_TARGET: &str = "a view cannot be imported into: choose a table";
pub use super::jobs::IMPORT_RUNNING;
/// The workspace is no longer on the database the file was picked on.
pub const PICKED_ON_OTHER_DATABASE: &str =
    "the workspace switched to another database since this file was picked: pick it again";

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
    /// A table this import creates (`CREATE TABLE`, [`super::ddl::create_table`]); the
    /// mapping names its `columns`. A name that exists is refused before anything.
    New {
        #[serde(deserialize_with = "strict::object")]
        object: ObjectRef,
        columns: Vec<NewColumn>,
        /// An `id` primary key column first, filled by the database.
        id_column: bool,
    },
}

impl ImportTarget {
    pub fn object(&self) -> &ObjectRef {
        match self {
            ImportTarget::Existing { object } | ImportTarget::New { object, .. } => object,
        }
    }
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

/// The name of a picked file, for display: format characters (bidirectional overrides,
/// zero-width characters) left out, so the name shows in the order it is written; control
/// characters as `_`.
fn file_name(path: &Path) -> String {
    use crate::driver::ddl::fragment::is_control_or_format;
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|&c| c.is_control() || !is_control_or_format(c))
        .map(|c| if c.is_control() { '_' } else { c })
        .collect()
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

/// Refuses a workspace that cannot import, before the open dialog: its dialect otherwise.
pub async fn check_workspace(mgr: &SessionManager, workspace_id: &str) -> AppResult<Dialect> {
    importable(&mgr.browse_any(workspace_id).await?)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(AppError::from)?
}

// ---------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------

/// What a field must look like to reach its column unchanged (see the module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueRule {
    Any,
    /// `[+-]digits`.
    Integer,
    /// `[+-]digits[.digits]` with at most `scale` significant decimals, no exponent.
    Decimal { scale: u32 },
    /// `0x<hex pairs>`.
    BitHex,
    /// At most `digits` significant fractional-second digits (after the time's `:`).
    Fraction { digits: u32 },
    /// One of `list` exactly (`set`: members joined by `,`, in the list's order, each at
    /// most once, or the empty set).
    Members { list: Vec<String>, set: bool },
    /// Four digits.
    Year,
    /// SQLite INTEGER or NUMERIC affinity: a number the column would keep exactly (an
    /// integer within the 64-bit range; for NUMERIC, a real of at most 15 significant
    /// digits within the float range). `numeric`: NUMERIC affinity.
    SqliteNumber { numeric: bool },
}

/// The text between a type's first `(` and its last `)`.
fn type_args(ty: &str) -> Option<&str> {
    let (_, rest) = ty.split_once('(')?;
    rest.rsplit_once(')').map(|(args, _)| args)
}

/// The numbers of a type's arguments (`decimal(12,2)` → 12, 2).
fn type_numbers(ty: &str) -> Vec<u32> {
    type_args(ty)
        .map(|a| a.split(',').filter_map(|n| n.trim().parse().ok()).collect())
        .unwrap_or_default()
}

/// The members of a MySQL `enum('a','b''c')` / `set(…)` type, as `COLUMN_TYPE` writes them
/// (`''` is a quote). Empty when the list cannot be read: every value is then refused.
fn type_members(ty: &str) -> Vec<String> {
    let Some(args) = type_args(ty) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut chars = args.chars().peekable();
    loop {
        match chars.next() {
            None => return out,
            Some('\'') => {}
            Some(',') if !out.is_empty() => continue,
            Some(_) => return Vec::new(),
        }
        let mut member = String::new();
        loop {
            match chars.next() {
                None => return Vec::new(),
                Some('\'') if chars.peek() == Some(&'\'') => {
                    chars.next();
                    member.push('\'');
                }
                Some('\'') => break,
                Some(c) => member.push(c),
            }
        }
        out.push(member);
    }
}

/// The rule of a column of `d` whose full type (`ColumnInfo::type_name`, modifiers
/// included) is `type_name`.
pub fn value_rule(d: Dialect, type_name: &str) -> ValueRule {
    let ty = type_name.trim().to_ascii_lowercase();
    let word = ty
        .split(|c: char| c == '(' || c.is_whitespace())
        .next()
        .unwrap_or_default();
    let numbers = type_numbers(&ty);
    match d {
        Dialect::MySql => match word {
            "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "bool"
            | "boolean" => ValueRule::Integer,
            "decimal" | "numeric" | "dec" | "fixed" => ValueRule::Decimal {
                scale: numbers.get(1).copied().unwrap_or(0),
            },
            "float" | "double" | "real" if numbers.len() == 2 => ValueRule::Decimal {
                scale: numbers[1],
            },
            "bit" => ValueRule::BitHex,
            "time" | "datetime" | "timestamp" => ValueRule::Fraction {
                digits: numbers.first().copied().unwrap_or(0),
            },
            "year" => ValueRule::Year,
            "enum" | "set" => ValueRule::Members {
                list: type_members(type_name.trim()),
                set: word == "set",
            },
            _ => ValueRule::Any,
        },
        Dialect::Postgres if ty.ends_with("[]") => ValueRule::Any,
        Dialect::Postgres => match word {
            "numeric" | "decimal" if !numbers.is_empty() => ValueRule::Decimal {
                scale: numbers.get(1).copied().unwrap_or(0),
            },
            // `timestamptz` / `timetz`: the aliases a user may type for a new table.
            "timestamp" | "time" | "interval" | "timestamptz" | "timetz" => ValueRule::Fraction {
                digits: numbers.first().copied().unwrap_or(6),
            },
            _ => ValueRule::Any,
        },
        Dialect::Sqlite => match sqlite_affinity(&ty) {
            Affinity::Integer => ValueRule::SqliteNumber { numeric: false },
            Affinity::Numeric => ValueRule::SqliteNumber { numeric: true },
            Affinity::Other => ValueRule::Any,
        },
        _ => ValueRule::Any,
    }
}

enum Affinity {
    Integer,
    Numeric,
    /// TEXT, BLOB or REAL.
    Other,
}

/// SQLite's affinity of a declared type (its documented rules, in order), lowercased.
fn sqlite_affinity(ty: &str) -> Affinity {
    // TEXT (char, clob, text), BLOB (blob or no type), then REAL (real, floa, doub).
    const OTHER: [&str; 6] = ["char", "clob", "text", "blob", "real", "floa"];
    if ty.contains("int") {
        Affinity::Integer
    } else if ty.trim().is_empty()
        || OTHER.iter().any(|w| ty.contains(w))
        || ty.contains("doub")
    {
        Affinity::Other
    } else {
        Affinity::Numeric
    }
}

/// The characters SQLite trims around a text before converting it to a number (its
/// `sqlite3Isspace`: space, tab, LF, vertical tab, form feed, CR).
const SQLITE_SPACES: [char; 6] = [' ', '\t', '\n', '\u{b}', '\u{c}', '\r'];

/// Why SQLite would not keep `text` exactly in a column of INTEGER or NUMERIC affinity
/// (both convert a number the same way, outside `CAST`).
fn sqlite_number_refusal(text: &str) -> Option<String> {
    let t = text.trim_matches(SQLITE_SPACES);
    let unsigned = t.strip_prefix(['+', '-']).unwrap_or(t);
    let all_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if all_digits(unsigned) {
        return t
            .parse::<i64>()
            .is_err()
            .then(|| "outside the 64-bit integer range: it would be rounded".to_string());
    }
    // A real literal: digits with at most one `.`, then an optional exponent. Both
    // affinities convert it through a float, so it must survive one.
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((m, e)) => (m, Some(e)),
        None => (unsigned, None),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mantissa_ok = (int.is_empty() || all_digits(int))
        && (frac.is_empty() || all_digits(frac))
        && !(int.is_empty() && frac.is_empty());
    let exponent_ok = exponent.is_none_or(|e| all_digits(e.strip_prefix(['+', '-']).unwrap_or(e)));
    if !(mantissa_ok && exponent_ok) {
        // Not a number: kept as text.
        return None;
    }
    let digits = format!("{int}{frac}");
    let significant = digits.trim_start_matches('0').trim_end_matches('0');
    let value: f64 = t.parse().unwrap_or(f64::NAN);
    if significant.len() > 15 || !value.is_finite() || (value == 0.0 && !significant.is_empty()) {
        return Some(
            "more digits or a larger range than the column keeps exactly: it would be rounded"
                .to_string(),
        );
    }
    None
}

/// Why `text` does not fit `rule` (never quoting it).
pub fn rule_refusal(rule: &ValueRule, text: &str) -> Option<String> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    match rule {
        ValueRule::Any => None,
        ValueRule::Integer => (!digits(unsigned)).then(|| "not a whole number".to_string()),
        ValueRule::Decimal { scale } => {
            let (int, frac) = unsigned.split_once('.').unwrap_or((unsigned, ""));
            let ok = (digits(int) || (int.is_empty() && digits(frac)))
                && (frac.is_empty() || digits(frac));
            if !ok {
                return Some("not a decimal number".to_string());
            }
            let kept = frac.trim_end_matches('0').len();
            (kept > *scale as usize).then(|| {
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
        ValueRule::Fraction { digits: keeps } => {
            // After every `.`, colon or not: every engine reads `1.5`, `100000.7` or
            // `20240101T100000.6` as a fraction of a second, and a PostgreSQL interval
            // may hold several (`2.5 seconds 1.0 minutes`). The longest one counts.
            let written = text
                .split('.')
                .skip(1)
                .map(|after| {
                    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
                    digits.trim_end_matches('0').len()
                })
                .max()?;
            (written > *keeps as usize).then(|| {
                format!(
                    "more fractional-second digits than the column keeps ({keeps}): it would be rounded"
                )
            })
        }
        ValueRule::Members { list, set: false } => (!list.iter().any(|m| m == text))
            .then(|| "not one of the column's values".to_string()),
        ValueRule::Members { list, set: true } => {
            if text.is_empty() {
                return None;
            }
            // Each member must come after the one before it in the list.
            let mut next = 0usize;
            for part in text.split(',') {
                match list[next.min(list.len())..].iter().position(|m| m == part) {
                    Some(at) => next += at + 1,
                    None => {
                        return Some(
                            "not a list of the column's values, each once, in their defined \
                             order"
                                .to_string(),
                        );
                    }
                }
            }
            None
        }
        ValueRule::Year => (!(text.len() == 4 && digits(text)))
            .then(|| "a year must be written with four digits".to_string()),
        ValueRule::SqliteNumber { .. } => sqlite_number_refusal(text),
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
    /// The table the import creates first (`ImportTarget::New`).
    pub create: Option<NewTable>,
}

/// A table an import creates: its name and its `CREATE TABLE`.
#[derive(Debug, Clone)]
pub struct NewTable {
    pub object: ObjectRef,
    pub sql: String,
}

/// The message of a `New` target whose name is taken.
pub fn already_exists(object: &ObjectRef) -> String {
    format!("table {} already exists", shown(&object.name))
}

/// `Invalid` ([`already_exists`]) when `found` (a `table_info` of the new table's name)
/// found something; `Ok` when it is `NotFound`; any other error as is.
fn refuse_existing<T>(object: &ObjectRef, found: AppResult<T>) -> AppResult<()> {
    match found {
        Ok(_) => Err(invalid(already_exists(object))),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// The new table of `columns`, as [`plan`] reads a table.
pub fn new_table_info(d: Dialect, object: &ObjectRef, columns: &[NewColumn]) -> TableInfo {
    TableInfo {
        object: object.clone(),
        kind: ObjectKind::Table,
        columns: columns
            .iter()
            .map(|c| ColumnInfo {
                name: c.name.clone(),
                type_name: c.type_sql.clone(),
                base_type: ddl::base_type(d, &c.type_sql),
                nullable: true,
                default: None,
                auto_increment: false,
                generated: false,
                binary: crate::driver::query::is_binary(d, &c.type_sql),
                comment: None,
            })
            .collect(),
        primary_key: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        row_key: None,
        has_rowid: false,
        order_key: vec![],
        // A table this import creates: no identity was read for it (#791 binds a tab to one).
        identity: None,
    }
}

/// The plan of an import into the new table `req` describes (no database read: the name
/// is checked apart). `Invalid` for what [`ddl::create_table`] or [`plan`] refuse.
pub fn plan_new(d: Dialect, req: &ImportRequest, header_len: usize) -> AppResult<Plan> {
    let ImportTarget::New {
        object,
        columns,
        id_column,
    } = &req.target
    else {
        return Err(invalid("not a new table"));
    };
    let d = importable_dialect(d)?;
    let sql = ddl::create_table(d, object, columns, *id_column)?;
    let mut p = plan(d, req, &new_table_info(d, object, columns), header_len)?;
    p.create = Some(NewTable {
        object: object.clone(),
        sql,
    });
    Ok(p)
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
                m.field.saturating_add(1)
            )));
        }
        columns.push(BulkColumn {
            name: col.name.clone(),
            base_type: col.base_type.clone(),
            binary: col.binary,
        });
        fields.push(m.field);
        rules.push(value_rule(d, &col.type_name));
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
        create: None,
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
                    error: invalid(format!(
                        "line {line}: field {} is missing",
                        field.saturating_add(1)
                    )),
                }));
            };
            if *text == self.null_text {
                values.push(None);
                continue;
            }
            if let Some(why) = rule_refusal(&self.rules[i], text) {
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
/// another workspace's), the database it was picked on (`Invalid`,
/// [`PICKED_ON_OTHER_DATABASE`], when the workspace switched since), the connection, the
/// file's header, the table, the request. Returns the pick, the plan and the file size.
pub async fn prepare(
    mgr: &SessionManager,
    workspace_id: &str,
    import_id: &str,
    req: &ImportRequest,
) -> AppResult<(Picked, Plan, u64)> {
    let picked = mgr.transfers().pick(workspace_id, import_id)?;
    same_database(mgr, workspace_id, &picked)?;
    let path = &picked.path;
    let d = importable(&mgr.browse_any(workspace_id).await?)?;
    req.options.check()?;
    let (header_len, size) = header_of(path, &req.options).await?;
    let plan = match &req.target {
        ImportTarget::Existing { object } => {
            let info = mgr.table_info(workspace_id, object).await?;
            plan(d, req, &info, header_len)?
        }
        ImportTarget::New { object, .. } => {
            let p = plan_new(d, req, header_len)?;
            refuse_existing(object, mgr.table_info(workspace_id, object).await)?;
            p
        }
    };
    // The browse connection may have switched while the table was read.
    same_database(mgr, workspace_id, &picked)?;
    Ok((picked, plan, size))
}

/// `Invalid` ([`PICKED_ON_OTHER_DATABASE`]) when the workspace is no longer on the
/// database the file was picked on.
fn same_database(mgr: &SessionManager, workspace_id: &str, picked: &Picked) -> AppResult<()> {
    if mgr.workspace_database_name(workspace_id)? == picked.database {
        Ok(())
    } else {
        Err(invalid(PICKED_ON_OTHER_DATABASE))
    }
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
    dialect: Dialect,
    database: Option<String>,
    path: PathBuf,
) -> AppResult<CsvPick> {
    let read = path.clone();
    let (detection, preview) = blocking(move || {
        let head = csv_in::read_head(&read)?;
        let detection = csv_in::detect(&head);
        let mut preview = csv_in::preview(&read, &detection.options, PREVIEW_ROWS)?;
        preview.inferred = inferred_types(&read, &detection.options, dialect, preview.headers.len());
        Ok((detection, preview))
    })
    .await?;
    let file_name = file_name(&path);
    let import_id = transfers.remember_pick(workspace_id, database, path);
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
    dialect: Dialect,
    import_id: &str,
    options: CsvReadOptions,
) -> AppResult<CsvPreview> {
    let path = transfers.pick(workspace_id, import_id)?.path;
    options.check()?;
    blocking(move || {
        let mut preview = csv_in::preview(&path, &options, PREVIEW_ROWS)?;
        preview.inferred = inferred_types(&path, &options, dialect, preview.headers.len());
        Ok(preview)
    })
    .await
}

/// NULL texts the import window offers: ignored when proposing types (the NULL text is
/// chosen after the preview).
const INFER_NULLS: [&str; 3] = ["", "\\N", "NULL"];

/// The column type proposed for each of the `fields` fields of the file (`infer`): read
/// from its first [`infer::INFER_RECORDS`] records, at most [`infer::INFER_INPUT_BYTES`]
/// of the file; a record that cannot be read ends the reading (the import reports it).
/// Blocking.
fn inferred_types(path: &Path, options: &CsvReadOptions, d: Dialect, fields: usize) -> Vec<String> {
    let mut reader = KindReader::new(fields, &INFER_NULLS);
    if let Ok(mut records) = CsvRecords::open(path, options) {
        for _ in 0..infer::INFER_RECORDS {
            match records.next_record() {
                Ok(Some(r)) => reader.push(&r.fields),
                _ => break,
            }
            if records.bytes_read() >= infer::INFER_INPUT_BYTES {
                break;
            }
        }
    }
    reader.kinds().iter().map(|k| infer::type_sql(d, k)).collect()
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
    let (picked, plan, _) = prepare(mgr, workspace_id, import_id, req).await?;
    let path = picked.path;
    let name = shown(&file_name(&path));
    let Some(record) = first_record(&path, &plan.options).await? else {
        let mut out: Vec<String> = plan.create.iter().map(|c| c.sql.clone()).collect();
        out.push(format!("-- {name} has no row to import"));
        return Ok(out);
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
    let mut out = Vec::new();
    if let Some(create) = &plan.create {
        out.push(create.sql.clone());
        if plan.dialect == Dialect::MySql {
            out.push(format!(
                "-- MySQL / MariaDB commit a CREATE TABLE at once: if the import fails or is \
                 cancelled, {} runs",
                ddl::drop_table(plan.dialect, &create.object)
            ));
        }
    }
    out.push(render_preview(plan.dialect, &stmt, escapes));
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
    prepare(mgr, workspace_id, import_id, &req).await?;
    if !confirmed {
        let mode = mgr.workspace_safe_mode(workspace_id).await?;
        if !safety::needs_confirmation(mode, &[StatementClass::Write]).is_empty() {
            return Err(AppError::new(ErrorKind::ConfirmationRequired, "0"));
        }
    }
    let transfers = mgr.transfers();
    // One import per pick at a time: a second start (double click, retry) is refused
    // until this one failed or was cancelled; a success forgets the pick.
    let claim = PickClaim::take(transfers.clone(), workspace_id, import_id)?;
    let picked = claim.picked.clone();
    // Read before the check: whatever the workspace does next, the job opens on the
    // database checked here (`None`: the connection's own, refused by
    // `open_job_session_on` once the workspace switched).
    let database = mgr.workspace_database(workspace_id)?;
    same_database(mgr, workspace_id, &picked)?;
    let path = picked.path.clone();
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let job = transfers.begin(workspace_id, JobKind::Import)?;
    // The database the file was picked, previewed and confirmed on, whatever the
    // workspace does meanwhile.
    let session = mgr
        .open_job_session_on(workspace_id, database.as_deref())
        .await?;
    let planned = async {
        let (header_len, _) = header_of(&path, &req.options).await?;
        match &req.target {
            ImportTarget::Existing { object } => {
                let info = session.table_info(object).await?;
                plan(session.dialect(), &req, &info, header_len)
            }
            ImportTarget::New { object, .. } => {
                let p = plan_new(session.dialect(), &req, header_len)?;
                refuse_existing(object, session.table_info(object).await)?;
                Ok(p)
            }
        }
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
    tokio::spawn(run_job(job, session, plan, path, size, claim, sink));
    Ok(start)
}

/// A pick claimed by a starting import ([`Transfers::claim_pick`]): released when dropped
/// (the import failed, was cancelled, never started, or its task panicked), forgotten by
/// [`Self::succeeded`].
struct PickClaim {
    transfers: Arc<Transfers>,
    workspace_id: String,
    import_id: String,
    picked: Picked,
    done: bool,
}

impl PickClaim {
    fn take(transfers: Arc<Transfers>, workspace_id: &str, import_id: &str) -> AppResult<Self> {
        let picked = transfers.claim_pick(workspace_id, import_id)?;
        Ok(PickClaim {
            transfers,
            workspace_id: workspace_id.to_string(),
            import_id: import_id.to_string(),
            picked,
            done: false,
        })
    }

    fn succeeded(mut self) {
        self.done = true;
        self.transfers
            .forget_pick(&self.workspace_id, &self.import_id);
    }
}

impl Drop for PickClaim {
    fn drop(&mut self) {
        if !self.done {
            self.transfers
                .release_pick(&self.workspace_id, &self.import_id);
        }
    }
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
        TransferEvent::Failed {
            rows, error, log, ..
        } => TransferEvent::Failed {
            rows,
            line: f.line,
            error,
            log,
        },
        other => other,
    }
}

/// Whether a `CREATE TABLE` that ended with `e` may still have run on the server: it was
/// interrupted (`KILL QUERY` of a cancel, a connection lost before its answer) rather than
/// refused by the server.
fn create_may_have_run(e: &AppError) -> bool {
    matches!(e.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost) || bulk::outcome_unknown(e)
}

/// `note` added to the message of a `failed` event.
fn with_note(event: TransferEvent, note: &str) -> TransferEvent {
    match event {
        TransferEvent::Failed {
            rows,
            line,
            mut error,
            log,
        } => {
            error.message = format!("{}; {note}", error.message);
            TransferEvent::Failed {
                rows,
                line,
                error,
                log,
            }
        }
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
    claim: PickClaim,
    sink: EventSink,
) {
    let shared: Arc<Job> = Arc::clone(&job);
    let rows = Arc::new(AtomicU64::new(0));
    let mut claim = Some(claim);
    // Rows inserted before a panic were rolled back with the transaction: a failure
    // reports none (this counter stays 0), whatever the progress said.
    let last = FinalEvent::new(job, sink.clone(), Arc::new(AtomicU64::new(0)));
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
                step: None,
            });
        }
    };
    let is_cancelled = || shared.is_cancelled();
    // A new table: PostgreSQL and SQLite create it inside the import's transaction (the
    // prelude: all or nothing); MySQL / MariaDB commit a CREATE TABLE at once, so it runs
    // first, and the table is dropped again below if the import does not succeed.
    let (prelude, mysql_create) = match &plan.create {
        Some(c) if plan.dialect == Dialect::MySql => (Vec::new(), Some(c)),
        Some(c) => (vec![c.sql.clone()], None),
        None => (Vec::new(), None),
    };
    let mut created = false;
    // The CREATE was interrupted (cancel, lost connection): the server may have run it.
    let mut create_unknown = false;
    let outcome = if shared.is_cancelled() {
        drop(rx);
        Err(cancelled())
    } else {
        let ddl = match mysql_create {
            Some(c) => match session.execute(&c.sql).await {
                Ok(_) => {
                    created = true;
                    Ok(())
                }
                Err(e) => {
                    create_unknown = create_may_have_run(&e);
                    Err(e)
                }
            },
            None => Ok(()),
        };
        match ddl {
            Ok(()) if !shared.is_cancelled() => {
                session
                    .insert_batches(&prelude, &plan.target, rx, &is_cancelled, &progress)
                    .await
            }
            // The reader stops at its next send.
            Ok(()) => {
                drop(rx);
                Err(cancelled())
            }
            Err(e) => {
                drop(rx);
                Err(e)
            }
        }
    };
    // The reader stops at its next send (the channel is gone) or its next record.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, reader).await;
    // From here a cancel only raises the flag: nothing it could interrupt runs any more.
    shared.set_canceller(Arc::new(Idle));
    let succeeded = matches!(&outcome, Ok(o) if o.failure.is_none());
    let unknown = matches!(&outcome, Err(e) if bulk::outcome_unknown(e));
    let mut note: Option<String> = None;
    let mut left_behind = false;
    if let Some(c) = mysql_create.filter(|_| create_unknown) {
        left_behind = true;
        note = Some(format!(
            "the table {} may have been created before the statement was interrupted: check \
             the database and drop it if it is there",
            shown(&c.object.name)
        ));
    }
    if let Some(c) = mysql_create.filter(|_| created && !succeeded) {
        let name = shown(&c.object.name);
        note = Some(if unknown {
            left_behind = true;
            format!("the table {name} created for this import was left in place")
        } else {
            let sql = ddl::drop_table(plan.dialect, &c.object);
            match tokio::time::timeout(DROP_TIMEOUT, session.execute(&sql)).await {
                Ok(Ok(_)) => format!("the table {name} created for this import was dropped"),
                Ok(Err(e)) => {
                    left_behind = true;
                    format!(
                        "the table {name} created for this import could not be dropped ({}): \
                         drop it by hand",
                        e.message
                    )
                }
                Err(_) => {
                    left_behind = true;
                    format!(
                        "the table {name} created for this import could not be dropped (no \
                         answer): drop it by hand"
                    )
                }
            }
        });
    }
    close(session).await;
    let event = match outcome {
        Ok(o) => match o.failure {
            None => {
                if let Some(claim) = claim.take() {
                    claim.succeeded();
                }
                let notes = if o.warnings > 0 {
                    vec![warning_note(o.warnings, &o.warning_samples)]
                } else {
                    Vec::new()
                };
                TransferEvent::Finished {
                    rows: o.inserted,
                    bytes: size,
                    notes,
                    log: Vec::new(),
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
    let event = match (event, note) {
        (event, None) => event,
        // Cancelled and dropped: nothing is left, as for any cancel.
        (TransferEvent::Cancelled { rows }, Some(_)) if !left_behind => {
            TransferEvent::Cancelled { rows }
        }
        (TransferEvent::Cancelled { .. }, Some(note)) => failed(
            0,
            AppError::new(ErrorKind::Query, format!("import cancelled; {note}")),
        ),
        (event, Some(note)) => with_note(event, &note),
    };
    // A failed or cancelled import frees its pick before telling the window: a retry sent
    // as soon as the event arrives is not refused as running.
    drop(claim);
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
            identity: None,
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
        let ImportTarget::Existing { object } = &req.target else {
            panic!("an existing table")
        };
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
    fn new_table_requests() {
        let v = serde_json::json!({
            "options": {"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true},
            "nullText": "",
            "target": {"kind": "new", "object": {"schema": "public", "name": "people"},
                "columns": [{"name": "name", "typeSql": "text"}, {"name": "age", "typeSql": "integer"}],
                "idColumn": true},
            "mapping": [{"column": "name", "field": 0}, {"column": "age", "field": 1}]
        });
        let req: ImportRequest = serde_json::from_value(v.clone()).unwrap();
        let ImportTarget::New { columns, id_column, .. } = &req.target else {
            panic!("a new table")
        };
        assert!(*id_column);
        assert_eq!(columns[1], NewColumn { name: "age".into(), type_sql: "integer".into() });
        for pointer in ["/target", "/target/columns/0"] {
            let mut bad = v.clone();
            bad.pointer_mut(pointer).unwrap().as_object_mut().unwrap().insert("path".into(), "x".into());
            assert!(serde_json::from_value::<ImportRequest>(bad).is_err(), "{pointer}");
        }
        let mut no_id = v.clone();
        no_id["target"].as_object_mut().unwrap().remove("idColumn");
        assert!(serde_json::from_value::<ImportRequest>(no_id).is_err());

        let p = plan_new(Dialect::Postgres, &req, 2).unwrap();
        let create = p.create.as_ref().unwrap();
        assert!(create.sql.starts_with("CREATE TABLE \"public\".\"people\" (\n  \"id\" bigint"), "{}", create.sql);
        assert_eq!(p.fields, [0, 1]);
        assert_eq!(p.target.columns[1].base_type, "integer");
        // The mapping names the new columns, never the id column.
        let mut r = req.clone();
        r.mapping.push(ColumnMapping { column: "id".into(), field: 0 });
        assert!(plan_new(Dialect::Postgres, &r, 2).unwrap_err().message.contains("no column id"));
        // A bad type or name is refused before anything.
        let mut r = req.clone();
        if let ImportTarget::New { columns, .. } = &mut r.target {
            columns[1].type_sql = "integer DEFAULT 1".into();
        }
        assert_eq!(plan_new(Dialect::Postgres, &r, 2).unwrap_err().kind, ErrorKind::Invalid);
        // The value rules follow the chosen types.
        let mut r = req.clone();
        if let ImportTarget::New { columns, .. } = &mut r.target {
            columns[1].type_sql = "INT".into();
        }
        let p = plan_new(Dialect::MySql, &r, 2).unwrap();
        assert_eq!(p.rules[1], ValueRule::Integer);
        let rec = Record { line: 3, fields: vec!["Ann".into(), "1.5".into()] };
        assert!(p.row(rec).unwrap_err().error.message.contains("line 3, column age"));
        // Binary columns are known from the type.
        let info = new_table_info(Dialect::MySql, &ObjectRef { schema: None, name: "t".into() },
            &[NewColumn { name: "b".into(), type_sql: "VARBINARY(8)".into() }]);
        assert!(info.columns[0].binary);
        for d in [Dialect::SqlServer, Dialect::ClickHouse] {
            assert_eq!(plan_new(d, &req, 2).unwrap_err().message, NOT_IMPORTABLE);
        }
        assert!(plan_new(Dialect::Postgres, &request(&[("id", 0)]), 2).is_err());
    }

    #[test]
    fn existing_names_are_refused() {
        let o = ObjectRef { schema: None, name: "t".into() };
        let e = refuse_existing(&o, Ok(())).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, "table t already exists"));
        assert!(refuse_existing::<()>(&o, Err(AppError::new(ErrorKind::NotFound, "x"))).is_ok());
        let other = refuse_existing::<()>(&o, Err(AppError::new(ErrorKind::ConnectionLost, "x")));
        assert_eq!(other.unwrap_err().kind, ErrorKind::ConnectionLost);
    }

    #[test]
    fn an_interrupted_create_may_have_run() {
        for kind in [ErrorKind::Cancelled, ErrorKind::ConnectionLost] {
            assert!(create_may_have_run(&AppError::new(kind, "x")), "{kind:?}");
        }
        for kind in [ErrorKind::Query, ErrorKind::Invalid] {
            assert!(!create_may_have_run(&AppError::new(kind, "x")), "{kind:?}: refused by the server");
        }
    }

    #[test]
    fn notes_join_failure_messages() {
        let e = failed(0, AppError::new(ErrorKind::Query, "bad"));
        let TransferEvent::Failed { error, .. } = with_note(e, "dropped") else { panic!() };
        assert_eq!(error.message, "bad; dropped");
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

    /// A field index from the webview is any number: no overflow, a plain refusal.
    #[test]
    fn huge_field_index_is_refused_without_overflow() {
        let table = info(ObjectKind::Table, vec![col("id", "integer")]);
        let e = plan(Dialect::Postgres, &request(&[("id", usize::MAX)]), &table, 3).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    /// A file name is shown as written: no bidirectional override or other format character
    /// that would show it in another order.
    #[test]
    fn file_names_are_shown_plainly() {
        assert_eq!(file_name(Path::new("/d/invoice\u{202E}vsc.exe")), "invoicevsc.exe");
        assert_eq!(file_name(Path::new("/d/a\u{200B}b\u{2066}.csv")), "ab.csv");
        assert_eq!(file_name(Path::new("/d/Café.csv")), "Café.csv");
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
        assert_eq!(value_rule(Dialect::Postgres, "integer"), ValueRule::Any);
        let int = &ValueRule::Integer;
        for ok in ["0", "-12", "+7", "18446744073709551615"] {
            assert_eq!(rule_refusal(int, ok), None, "{ok}");
        }
        for bad in ["1.5", "1e3", "true", "", " 1", "0x10", "-"] {
            assert!(rule_refusal(int, bad).is_some(), "{bad}");
        }
        let dec = &ValueRule::Decimal { scale: 2 };
        for ok in ["1", "-1.5", "1.25", "1.250", ".5", "3."] {
            assert_eq!(rule_refusal(dec, ok), None, "{ok}");
        }
        for bad in ["1.255", "1e3", "abc", ".", "1.2.3", ""] {
            assert!(rule_refusal(dec, bad).is_some(), "{bad}");
        }
        let bit = &ValueRule::BitHex;
        assert_eq!(rule_refusal(bit, "0x0F"), None);
        for bad in ["1", "0x", "0x1", "0xZZ", "b'1'"] {
            assert!(rule_refusal(bit, bad).is_some(), "{bad}");
        }
    }

    #[test]
    fn rules_from_full_types() {
        let (my, pg, lite) = (Dialect::MySql, Dialect::Postgres, Dialect::Sqlite);
        let members = |v: &[&str], set| ValueRule::Members {
            list: v.iter().map(|m| m.to_string()).collect(),
            set,
        };
        assert_eq!(value_rule(my, "enum('a','b''c','d,e')"), members(&["a", "b'c", "d,e"], false));
        assert_eq!(value_rule(my, "set('x','y')"), members(&["x", "y"], true));
        assert_eq!(value_rule(my, "enum(oops)"), members(&[], false));
        assert_eq!(value_rule(my, "datetime"), ValueRule::Fraction { digits: 0 });
        assert_eq!(value_rule(my, "timestamp(3)"), ValueRule::Fraction { digits: 3 });
        assert_eq!(value_rule(my, "time(6)"), ValueRule::Fraction { digits: 6 });
        assert_eq!(value_rule(my, "float(7,2)"), ValueRule::Decimal { scale: 2 });
        assert_eq!(value_rule(my, "double(10,3) unsigned"), ValueRule::Decimal { scale: 3 });
        assert_eq!(value_rule(my, "float"), ValueRule::Any);
        assert_eq!(value_rule(my, "year"), ValueRule::Year);
        assert_eq!(value_rule(pg, "numeric(10,2)"), ValueRule::Decimal { scale: 2 });
        assert_eq!(value_rule(pg, "numeric(10)"), ValueRule::Decimal { scale: 0 });
        assert_eq!(value_rule(pg, "numeric"), ValueRule::Any);
        assert_eq!(value_rule(pg, "numeric(10,2)[]"), ValueRule::Any);
        assert_eq!(value_rule(pg, "timestamp(0) without time zone"), ValueRule::Fraction { digits: 0 });
        assert_eq!(value_rule(pg, "timestamp with time zone"), ValueRule::Fraction { digits: 6 });
        assert_eq!(value_rule(pg, "time(3) with time zone"), ValueRule::Fraction { digits: 3 });
        assert_eq!(value_rule(pg, "interval(2)"), ValueRule::Fraction { digits: 2 });
        assert_eq!(value_rule(pg, "timestamptz(0)"), ValueRule::Fraction { digits: 0 });
        assert_eq!(value_rule(pg, "TIMETZ(0)"), ValueRule::Fraction { digits: 0 });
        assert_eq!(value_rule(pg, "timestamptz"), ValueRule::Fraction { digits: 6 });
        assert_eq!(value_rule(pg, "integer"), ValueRule::Any);
        assert_eq!(value_rule(pg, "text"), ValueRule::Any);
        let (int, num) = (
            ValueRule::SqliteNumber { numeric: false },
            ValueRule::SqliteNumber { numeric: true },
        );
        assert_eq!(value_rule(lite, "INTEGER"), int);
        assert_eq!(value_rule(lite, "BIGINT"), int);
        assert_eq!(value_rule(lite, "NUMERIC"), num);
        assert_eq!(value_rule(lite, "DECIMAL(30,0)"), num);
        assert_eq!(value_rule(lite, "DATETIME"), num);
        for other in ["TEXT", "VARCHAR(10)", "BLOB", "", "REAL", "FLOAT", "DOUBLE PRECISION"] {
            assert_eq!(value_rule(lite, other), ValueRule::Any, "{other}");
        }

        let set = &members(&["x", "y", "z"], true);
        for ok in ["", "x", "x,z", "x,y,z", "y"] {
            assert_eq!(rule_refusal(set, ok), None, "{ok}");
        }
        for bad in ["3", "y,x", "x,x", "x,", "w", "X"] {
            assert!(rule_refusal(set, bad).is_some(), "{bad}");
        }
        let one = &members(&["a", "b"], false);
        assert_eq!(rule_refusal(one, "b"), None);
        for bad in ["2", "B", "", "c"] {
            assert!(rule_refusal(one, bad).is_some(), "{bad}");
        }
        let f0 = &ValueRule::Fraction { digits: 0 };
        for ok in ["2024-01-01 10:00:00", "10:00:00.000", "2024-01-01", "100000"] {
            assert_eq!(rule_refusal(f0, ok), None, "{ok}");
        }
        for bad in [
            "2024-01-01 10:00:00.6",
            "1.5",
            "100000.7",
            "20240101T100000.6",
            "1.5 seconds",
            "2.5 seconds 1.0 minutes",
        ] {
            assert!(rule_refusal(f0, bad).is_some(), "{bad}");
        }
        let f3 = &ValueRule::Fraction { digits: 3 };
        assert_eq!(rule_refusal(f3, "10:00:00.1230+02"), None);
        assert!(rule_refusal(f3, "10:00:00.1234").is_some());
        let year = &ValueRule::Year;
        assert_eq!(rule_refusal(year, "2069"), None);
        for bad in ["69", "+2069", "20690"] {
            assert!(rule_refusal(year, bad).is_some(), "{bad}");
        }
        for ok in ["9223372036854775807", "-9223372036854775808", "abc", "1.5", " 12 "] {
            assert_eq!(rule_refusal(&int, ok), None, "{ok}");
        }
        for bad in [
            "9223372036854775808",
            "-9223372036854775809",
            "18446744073709551616",
            " 99999999999999999999",
            "\u{b}99999999999999999999",
            "\u{c}99999999999999999999\r\n",
            "0.1234567890123456789",
            "9007199254740993.0",
            "12345678901234567890.0",
            "1e400",
        ] {
            assert!(rule_refusal(&int, bad).is_some(), "{bad}");
            assert!(rule_refusal(&num, bad).is_some(), "{bad}");
        }
        for ok in ["123.25", "1e10", ".5", "0.000", "123456789012345", "abc", "1.2.3", "1e"] {
            assert_eq!(rule_refusal(&num, ok), None, "{ok}");
        }
        for bad in ["0.1234567890123456789", "1e400", "1e-400", "1234567890.123456"] {
            assert!(rule_refusal(&num, bad).is_some(), "{bad}");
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
        assert!(matches!(&line, TransferEvent::Failed { rows: 0, line: Some(12), error, .. } if error.message == "bad"));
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
                inferred: vec!["integer".into()],
            },
        };
        let v = serde_json::to_value(pick).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"importId": "i", "fileName": "items.csv", "encodingCertain": true,
                "preview": {"options": {"delimiter": ",", "quote": "\"", "encoding": "utf8", "header": true},
                "headers": ["id"], "rows": [["1"]], "lines": [2], "sizeBytes": 5,
                "headerIssues": [], "problem": null, "truncated": false, "inferred": ["integer"]}})
        );
    }
}
