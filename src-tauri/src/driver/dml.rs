//! Row changes from the grid: UPDATE / INSERT / DELETE statements built from the table's
//! metadata (`build_change`), their display-only preview (`render_preview`), and the
//! statements that load one full cell value (`build_cell_size`, `build_cell_value`).
//!
//! Every value is a bound parameter, cast like the filters (`query`): PostgreSQL writes
//! `CAST($n::text AS <base_type>)`, the type without its modifier, so the column itself
//! enforces `varchar(n)` / `numeric(p,s)` on assignment (an error, never a silent
//! truncation); MySQL, SQLite and SQL Server bind the text as is. Rows are found by their
//! row key (`TableInfo::row_key`) with the values the grid loaded; `Session::apply` then
//! checks that each UPDATE / DELETE touched exactly one row.
//!
//! ClickHouse rows are never edited from the grid ([`ROWS_NOT_EDITABLE`]): nothing identifies
//! one row, there is no transaction, and UPDATE / DELETE there are heavy asynchronous
//! mutations (`ALTER TABLE … UPDATE`). Every builder here refuses it before reading anything
//! else; the SQL editor stays the way to change data, under safe mode.

use std::iter::Peekable;
use std::str::Chars;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::meta::{ColumnInfo, TableInfo};
use super::query::{Builder, SqlParam, Statement, clickhouse_display_typed};
use super::sql::{qualified, quote_ident, quote_literal, reserve_value};
use super::{Dialect, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{BYTES_PREVIEW, CellValue, decode_hex};

/// `ApplyOutcome.error` message when an UPDATE / DELETE did not touch exactly one row.
pub const STALE_ROW: &str = "the row was deleted or its key changed since it was loaded";

/// How long `Session::apply` lets a change wait for a row lock held by another session
/// (PostgreSQL `lock_timeout`, MySQL/MariaDB `innodb_lock_wait_timeout`, spec §4): past
/// it the change fails like any other database error and everything is rolled back.
pub const APPLY_LOCK_TIMEOUT_SECS: u64 = 30;

static LOCK_TIMEOUT_SECS: AtomicU64 = AtomicU64::new(APPLY_LOCK_TIMEOUT_SECS);

/// The lock wait bound of `apply`, in seconds ([`APPLY_LOCK_TIMEOUT_SECS`]).
pub fn apply_lock_timeout_secs() -> u64 {
    LOCK_TIMEOUT_SECS.load(Ordering::Relaxed)
}

/// Tests only: shortens the process-wide lock wait bound.
#[doc(hidden)]
pub fn set_apply_lock_timeout_secs(secs: u64) {
    LOCK_TIMEOUT_SECS.store(secs.max(1), Ordering::Relaxed);
}

/// A value written by a change. `Default` is the column's default: left out of an
/// INSERT, `DEFAULT` in an UPDATE (SQLite: the column's default expression).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum EditValue {
    Null,
    Default,
    Text(String),
}

/// The loaded values of the row key columns, as `[column, value]` pairs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowKey(pub Vec<(String, CellValue)>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RowChange {
    Update {
        key: RowKey,
        set: Vec<(String, EditValue)>,
    },
    Insert {
        values: Vec<(String, EditValue)>,
    },
    Delete {
        key: RowKey,
    },
}

impl RowChange {
    /// UPDATE and DELETE must touch exactly one row (`Session::apply`'s `expect_one`).
    pub fn expects_one_row(&self) -> bool {
        !matches!(self, RowChange::Insert { .. })
    }
}

/// The result of `Session::apply`. Not applied: everything was rolled back, and
/// `error` says why (`failed_index` = the statement that failed, `None` when the commit
/// itself failed).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyOutcome {
    pub applied: bool,
    /// Rows touched by each statement that ran, in order (the failed one included when
    /// it ran but did not touch exactly one row).
    pub affected: Vec<u64>,
    pub failed_index: Option<usize>,
    pub error: Option<AppError>,
}

fn invalid(msg: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, msg)
}

/// Why a dialect whose rows the grid never edits refuses a change or a full cell value.
pub const ROWS_NOT_EDITABLE: &str = "editing rows is not supported on this connection";

/// `Invalid` ([`ROWS_NOT_EDITABLE`]) for a dialect whose rows the grid never edits
/// (ClickHouse), checked first by every builder of this module.
fn edits_rows(d: Dialect) -> AppResult<()> {
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => Ok(()),
        Dialect::ClickHouse => Err(invalid(ROWS_NOT_EDITABLE)),
    }
}

/// The UPDATE / INSERT / DELETE for one change, refused (`Invalid`) on a dialect whose rows
/// are not edited ([`ROWS_NOT_EDITABLE`]), when the table is read-only, a column is unknown
/// or generated (`Default` included, except in an insert, which leaves the column out) or,
/// on SQL Server, an identity column (likewise), or the row key is incomplete or unusable
/// (NULL or truncated value).
pub fn build_change(d: Dialect, info: &TableInfo, c: &RowChange) -> AppResult<Statement> {
    edits_rows(d)?;
    editable(info)?;
    let table = qualified(d, &info.object);
    let mut b = Builder::new(d);
    match c {
        RowChange::Update { key, set } => {
            if set.is_empty() {
                return Err(invalid("nothing to update"));
            }
            let mut parts = Vec::with_capacity(set.len());
            for (col, v) in once_each(set)? {
                let column = writable(d, info, col)?;
                let rhs = match v {
                    EditValue::Null => "NULL".to_string(),
                    EditValue::Default => default_value(d, column)?,
                    EditValue::Text(t) => b.typed(t, &text_column(column)?.base_type),
                };
                parts.push(format!("{} = {rhs}", quote_ident(d, col)));
            }
            b.sql = format!("UPDATE {table} SET {}", parts.join(", "));
            push_key_where(&mut b, info, key)?;
        }
        RowChange::Insert { values } => {
            let (mut cols, mut vals) = (Vec::new(), Vec::new());
            for (col, v) in once_each(values)? {
                let value = match v {
                    // Left to the database (generated columns included).
                    EditValue::Default => {
                        known(info, col)?;
                        continue;
                    }
                    EditValue::Null => {
                        writable(d, info, col)?;
                        "NULL".to_string()
                    }
                    EditValue::Text(t) => {
                        let column = text_column(writable(d, info, col)?)?;
                        b.typed(t, &column.base_type)
                    }
                };
                cols.push(quote_ident(d, col));
                vals.push(value);
            }
            b.sql = if cols.is_empty() {
                match d {
                    Dialect::MySql => format!("INSERT INTO {table} () VALUES ()"),
                    Dialect::Postgres | Dialect::Sqlite | Dialect::SqlServer => {
                        format!("INSERT INTO {table} DEFAULT VALUES")
                    }
                    Dialect::ClickHouse => return Err(invalid(ROWS_NOT_EDITABLE)),
                }
            } else {
                format!(
                    "INSERT INTO {table} ({}) VALUES ({})",
                    cols.join(", "),
                    vals.join(", ")
                )
            };
        }
        RowChange::Delete { key } => {
            b.sql = format!("DELETE FROM {table}");
            push_key_where(&mut b, info, key)?;
        }
    }
    Ok(b.finish())
}

/// What `SET column = …` writes for `Default`. PostgreSQL, MySQL/MariaDB and SQL Server
/// take the `DEFAULT` keyword. SQLite has none in an UPDATE: the column's default expression as
/// the schema holds it (`ColumnInfo::default`, the text SQLite stores for it), in
/// parentheses so it stays one expression, else NULL, which is what an INSERT leaving the
/// column out writes. The text is the database's own, never the user's; one that holds a
/// line comment gets its own lines, so the comment cannot reach the WHERE clause. A default
/// written as one identifier token is a string to SQLite ([`sqlite_word_default`]): it is
/// written as a string literal, never read as a column. ClickHouse: refused
/// ([`ROWS_NOT_EDITABLE`]).
fn default_value(d: Dialect, column: &ColumnInfo) -> AppResult<String> {
    Ok(match (d, &column.default) {
        (Dialect::Postgres | Dialect::MySql | Dialect::SqlServer, _) => "DEFAULT".to_string(),
        (Dialect::Sqlite, None) => "NULL".to_string(),
        (Dialect::Sqlite, Some(expr)) => match sqlite_word_default(expr) {
            Some(word) => format!("('{}')", word.replace('\'', "''")),
            None if expr.contains("--") => format!("(\n{expr}\n)"),
            None => format!("({expr})"),
        },
        (Dialect::ClickHouse, _) => return Err(invalid(ROWS_NOT_EDITABLE)),
    })
}

/// The string a SQLite default written as a single identifier token stands for:
/// `DEFAULT "abc"`, `` DEFAULT `abc` ``, `DEFAULT [abc]` and `DEFAULT abc` store `abc` on an
/// INSERT (SQLite's grammar turns a lone identifier after DEFAULT into a string), except
/// TRUE / FALSE. The keywords NULL and CURRENT_TIME / _DATE / _TIMESTAMP and anything else
/// (a literal, an expression) give None: their text is an expression already.
fn sqlite_word_default(expr: &str) -> Option<String> {
    let t = expr.trim();
    // `open … close`, a doubled `close` inside standing for one (none inside `[…]`).
    let quoted = |open: char, close: char| -> Option<String> {
        let inner = t.strip_prefix(open)?.strip_suffix(close)?;
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == close && (open == '[' || chars.next() != Some(close)) {
                return None;
            }
            out.push(c);
        }
        Some(out)
    };
    match t.chars().next()? {
        '"' => quoted('"', '"'),
        '`' => quoted('`', '`'),
        '[' => quoted('[', ']'),
        c if c.is_alphabetic() || c == '_' || !c.is_ascii() => {
            let word = t
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '$' || !c.is_ascii());
            let keyword = matches!(
                t.to_ascii_lowercase().as_str(),
                "true" | "false" | "null" | "current_time" | "current_date" | "current_timestamp"
            );
            (word && !keyword).then(|| t.to_string())
        }
        _ => None,
    }
}

/// `SELECT <size in bytes of column> FROM t WHERE <row key>`: checked before loading a
/// full value (`value::MAX_EDIT_BYTES`). `None` for a binary column: bytes always come back
/// as a preview, so there is nothing to cap. Refused like [`build_change`] on a dialect
/// whose rows are not edited.
pub fn build_cell_size(
    d: Dialect,
    info: &TableInfo,
    key: &RowKey,
    column: &str,
) -> AppResult<Option<Statement>> {
    edits_rows(d)?;
    let c = known(info, column)?;
    if c.binary {
        return Ok(None);
    }
    let q = quote_ident(d, column);
    let size = match d {
        Dialect::Postgres => format!("octet_length(CAST({q} AS text))"),
        Dialect::MySql => format!("OCTET_LENGTH({q})"),
        Dialect::Sqlite => format!("length(CAST({q} AS BLOB))"),
        Dialect::SqlServer => format!("DATALENGTH({q})"),
        Dialect::ClickHouse => return Err(invalid(ROWS_NOT_EDITABLE)),
    };
    cell_select(d, info, key, &size).map(Some)
}

/// `SELECT <column> FROM t WHERE <row key>` (run with `Session::query_full`). Refused like
/// [`build_change`] on a dialect whose rows are not edited.
pub fn build_cell_value(
    d: Dialect,
    info: &TableInfo,
    key: &RowKey,
    column: &str,
) -> AppResult<Statement> {
    edits_rows(d)?;
    known(info, column)?;
    cell_select(d, info, key, &quote_ident(d, column))
}

fn cell_select(d: Dialect, info: &TableInfo, key: &RowKey, expr: &str) -> AppResult<Statement> {
    // Without a row key the row cannot be found: refused with the read-only reason.
    if info.row_key.is_none() {
        editable(info)?;
    }
    let mut b = Builder::new(d);
    b.sql = format!("SELECT {expr} FROM {}", qualified(d, &info.object));
    push_key_where(&mut b, info, key)?;
    Ok(b.finish())
}

/// `s` as a text literal of the dialect, as the SQL preview and the `INSERT` export write
/// it: `sql::quote_literal`. MySQL / MariaDB treat `\` as an escape under their default
/// sql_mode: doubled, so the literal never reads as another value (or holds a quote that
/// closes it). Under a known `NO_BACKSLASH_ESCAPES` it is a plain character: written
/// single. `backslash_escapes` is the session's own reading (`Session::backslash_escapes`,
/// which is `true` whenever the mode is not known); pass `true` when unsure.
pub fn text_literal(d: Dialect, s: &str, backslash_escapes: bool) -> String {
    quote_literal(d, s, backslash_escapes)
}

/// `b` as a binary literal of the dialect: `E'\\x…'` on PostgreSQL (reads the same
/// whatever `standard_conforming_strings` is), `X'…'` on MySQL and SQLite, `0x…` on SQL
/// Server, `unhex('…')` on ClickHouse (read by every version). Same text as the frontend's
/// `bytesLiteral` (src/lib/sqlIdent.ts).
pub fn bytes_literal(d: Dialect, b: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(hex, "{x:02x}");
    }
    let mut out = String::with_capacity(hex.len() + 5);
    push_hex(&mut out, d, &hex);
    out
}

/// Appends the binary literal ([`bytes_literal`]) of a value given as its hex digits,
/// copied once into `out` (a file export holds binary values as hex text). `Invalid`,
/// with nothing appended, unless `hex` is an even number of hex digits: the digits are
/// written outside any quote on SQL Server, so nothing else may pass.
pub fn push_hex_literal(out: &mut String, d: Dialect, hex: &str) -> AppResult<()> {
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("a binary value is not written in hexadecimal"));
    }
    push_hex(out, d, hex);
    Ok(())
}

fn push_hex(out: &mut String, d: Dialect, hex: &str) {
    let (open, close) = match d {
        Dialect::Postgres => ("E'\\\\x", "'"),
        Dialect::MySql | Dialect::Sqlite => ("X'", "'"),
        Dialect::SqlServer => ("0x", ""),
        Dialect::ClickHouse => ("unhex('", "')"),
    };
    reserve_value(out, open.len() + hex.len() + close.len());
    out.push_str(open);
    out.push_str(hex);
    out.push_str(close);
}

/// The statement with each parameter replaced by an escaped literal (texts through
/// `sql::quote_literal`: `'…'`, `'` doubled; MySQL also doubles `\`). PostgreSQL writes a
/// text with a backslash as `E'…'` with `\` doubled and bytes as `E'\\x…'`, so the preview
/// reads the same whatever `standard_conforming_strings` is; bytes are `X'…'` on MySQL and
/// SQLite. SQL Server writes `N'…'` and `0x…`, reads `@P<n>` (every digit: `@P10` is the
/// tenth) and copies `[…]` names as is. ClickHouse writes `'…'` with `\` and `'` escaped by
/// a backslash and bytes as `unhex('…')`, reads `{p<n>:<type>}` marks (a number of a
/// numeric type bare, see `query::clickhouse_display_typed`) and copies quoted names and
/// literals with their backslash escapes. Same literals as the frontend's
/// `quoteString`/`bytesLiteral` (src/lib/sqlIdent.ts). Quoted identifiers, literals and
/// comments (`--` to the end of the line, `/* … */`) are copied as they are.
/// `backslash_escapes`: the session's own reading of `\` (MySQL / MariaDB,
/// `Session::backslash_escapes`, true unless its sql_mode is known to have
/// NO_BACKSLASH_ESCAPES); pass `true` when unsure (#44). For display only: never executed.
pub fn render_preview(d: Dialect, stmt: &Statement, backslash_escapes: bool) -> String {
    let literal = |p: &SqlParam| match p {
        SqlParam::Text(t) => text_literal(d, t, backslash_escapes),
        SqlParam::Bytes(b) => bytes_literal(d, b),
    };
    // ClickHouse reads backslash escapes in quoted names and literals (`sql::quote_ident`).
    let backslash = d == Dialect::ClickHouse;
    let mut out = String::with_capacity(stmt.sql.len());
    let mut chars = stmt.sql.chars().peekable();
    let mut next = 0;
    while let Some(c) = chars.next() {
        match c {
            // Quoted identifiers and literals are copied as is (a doubled quote stays inside).
            '\'' | '"' | '`' => copy_quoted(&mut out, &mut chars, c, c, backslash),
            '[' if d == Dialect::SqlServer => copy_quoted(&mut out, &mut chars, '[', ']', false),
            // Comments are copied as is too (a SQLite default's text may hold one, with a
            // quote or a `?` that is neither a literal nor a parameter).
            '-' if chars.peek() == Some(&'-') => {
                out.push(c);
                for x in chars.by_ref() {
                    out.push(x);
                    if x == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                out.push(c);
                let mut prev = '\0';
                if let Some(star) = chars.next() {
                    out.push(star);
                }
                for x in chars.by_ref() {
                    out.push(x);
                    if prev == '*' && x == '/' {
                        break;
                    }
                    prev = x;
                }
            }
            '$' if d == Dialect::Postgres && chars.peek().is_some_and(char::is_ascii_digit) => {
                let n = take_digits(&mut chars);
                push_numbered(&mut out, "$", &n, stmt, &literal);
            }
            '@' if d == Dialect::SqlServer && placeholder_follows(&chars) => {
                chars.next();
                let n = take_digits(&mut chars);
                push_numbered(&mut out, "@P", &n, stmt, &literal);
            }
            '{' if d == Dialect::ClickHouse => match clickhouse_mark(&chars) {
                Some(mark) => {
                    for _ in 0..mark.len {
                        chars.next();
                    }
                    match mark.n.checked_sub(1).and_then(|i| stmt.params.get(i)) {
                        Some(SqlParam::Text(t)) => {
                            out.push_str(&clickhouse_display_typed(t, &mark.ty));
                        }
                        Some(p) => out.push_str(&literal(p)),
                        None => {
                            out.push('{');
                            out.push_str(&mark.text);
                        }
                    }
                }
                None => out.push('{'),
            },
            '?' if matches!(d, Dialect::MySql | Dialect::Sqlite) => {
                match stmt.params.get(next) {
                    Some(p) => out.push_str(&literal(p)),
                    None => out.push('?'),
                }
                next += 1;
            }
            _ => out.push(c),
        }
    }
    out
}

/// Copies a quoted name or literal opened by `open` up to its `close` (a doubled `close`
/// stays inside; with `backslash`, so does any character after a `\`).
fn copy_quoted(
    out: &mut String,
    chars: &mut Peekable<Chars<'_>>,
    open: char,
    close: char,
    backslash: bool,
) {
    out.push(open);
    while let Some(x) = chars.next() {
        out.push(x);
        if backslash && x == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            }
            continue;
        }
        if x == close {
            if chars.peek() == Some(&close) {
                out.push(close);
                chars.next();
            } else {
                break;
            }
        }
    }
}

/// A ClickHouse parameter mark `{p<n>:<type>}` whose `{` was just read.
struct ClickHouseMark {
    /// The parameter's 1-based rank.
    n: usize,
    /// The type, as written.
    ty: String,
    /// What follows the `{`, up to and with the closing `}`.
    text: String,
    /// `text` in characters.
    len: usize,
}

/// The mark that `chars` (just after a `{`) continues, if any: `p`, digits, `:`, then a type
/// up to the first `}` outside its quoted parts (`'…'`, `` `…` ``, `"…"`, backslash escapes
/// inside them), as `query::Builder` writes it.
fn clickhouse_mark(chars: &Peekable<Chars<'_>>) -> Option<ClickHouseMark> {
    let mut ahead = chars.clone();
    let mut text = String::new();
    if ahead.next()? != 'p' {
        return None;
    }
    text.push('p');
    let mut digits = String::new();
    while let Some(x) = ahead.peek().copied().filter(char::is_ascii_digit) {
        digits.push(x);
        ahead.next();
    }
    let n = digits.parse().ok()?;
    text.push_str(&digits);
    if ahead.next()? != ':' {
        return None;
    }
    text.push(':');
    let mut ty = String::new();
    let mut quote: Option<char> = None;
    loop {
        let x = ahead.next()?;
        text.push(x);
        match quote {
            Some(_) if x == '\\' => {
                ty.push(x);
                let escaped = ahead.next()?;
                text.push(escaped);
                ty.push(escaped);
                continue;
            }
            Some(q) if x == q => quote = None,
            Some(_) => {}
            None if x == '}' => break,
            None if matches!(x, '\'' | '`' | '"') => quote = Some(x),
            None => {}
        }
        ty.push(x);
    }
    let len = text.chars().count();
    Some(ClickHouseMark { n, ty, text, len })
}

/// Whether `P` and a digit come next (after `@`: a SQL Server placeholder).
fn placeholder_follows(chars: &Peekable<Chars<'_>>) -> bool {
    let mut ahead = chars.clone();
    ahead.next() == Some('P') && ahead.next().is_some_and(|x| x.is_ascii_digit())
}

/// The digits that follow, all of them (`$10` / `@P10` is the tenth parameter).
fn take_digits(chars: &mut Peekable<Chars<'_>>) -> String {
    let mut n = String::new();
    while let Some(x) = chars.peek().copied().filter(char::is_ascii_digit) {
        n.push(x);
        chars.next();
    }
    n
}

/// The literal of parameter `n` (1-based), or the placeholder as written when there is none.
fn push_numbered(
    out: &mut String,
    prefix: &str,
    n: &str,
    stmt: &Statement,
    literal: &dyn Fn(&SqlParam) -> String,
) {
    match n
        .parse::<usize>()
        .ok()
        .and_then(|i| stmt.params.get(i.wrapping_sub(1)))
    {
        Some(p) => out.push_str(&literal(p)),
        None => {
            out.push_str(prefix);
            out.push_str(n);
        }
    }
}

/// A failed change whose error hints that the table's metadata is stale (a column or
/// table that no longer exists): the cached `TableInfo` should be re-read.
pub fn suggests_schema_change(e: &AppError) -> bool {
    if e.kind != ErrorKind::Query {
        return false;
    }
    let m = e.message.to_ascii_lowercase();
    [
        "unknown column",
        "no such column",
        "no such table",
        "does not exist",
        "doesn't exist",
        "invalid column name",
        "invalid object name",
    ]
    .iter()
    .any(|hint| m.contains(hint))
}

/// The row key columns of an editable table, else why it is read-only.
fn editable(info: &TableInfo) -> AppResult<&[String]> {
    if info.kind == ObjectKind::View {
        return Err(invalid("table is read-only: it is a view"));
    }
    match &info.row_key {
        Some(k) if info.editable() => Ok(k),
        _ => Err(invalid(
            "table is read-only: no primary key or unique index on NOT NULL columns",
        )),
    }
}

fn known<'a>(info: &'a TableInfo, col: &str) -> AppResult<&'a ColumnInfo> {
    info.column(col)
        .ok_or_else(|| invalid(format!("unknown column {col}")))
}

/// A column that may receive a text value (bytes are not edited as text in v1).
fn text_column(c: &ColumnInfo) -> AppResult<&ColumnInfo> {
    if c.binary {
        return Err(invalid("binary columns can't be edited as text"));
    }
    Ok(c)
}

/// A column that may be given a value (text or NULL). SQL Server refuses any value for an
/// identity column (without `IDENTITY_INSERT`), so it is refused here, before anything is
/// sent; `Default` leaves it to the server.
fn writable<'a>(d: Dialect, info: &'a TableInfo, col: &str) -> AppResult<&'a ColumnInfo> {
    let c = known(info, col)?;
    if c.generated {
        return Err(invalid(format!("{col} is a generated column")));
    }
    if d == Dialect::SqlServer && c.auto_increment {
        return Err(invalid(format!(
            "{col} is an identity column: SQL Server generates its value"
        )));
    }
    Ok(c)
}

/// The pairs, refused when a column appears twice.
fn once_each(pairs: &[(String, EditValue)]) -> AppResult<&[(String, EditValue)]> {
    for (i, (col, _)) in pairs.iter().enumerate() {
        if pairs[..i].iter().any(|(c, _)| c == col) {
            return Err(invalid(format!("{col} is set twice")));
        }
    }
    Ok(pairs)
}

/// ` WHERE k1 = … AND k2 = …` over the row key columns, in row key order.
fn push_key_where(b: &mut Builder, info: &TableInfo, key: &RowKey) -> AppResult<()> {
    let condition = key_condition(b, info, key)?;
    b.sql.push_str(" WHERE ");
    b.sql.push_str(&condition);
    Ok(())
}

/// `k1 = … AND k2 = …` over the row key columns, in row key order, each value bound
/// ([`key_value`]): the condition that finds one row by its key (row changes, and the
/// file export of selected rows, `query::build_rows_by_keys`). `Invalid` when the key
/// misses a column, names another one or one twice, or holds a value that cannot find the
/// row again (NULL, cut).
pub(super) fn key_condition(b: &mut Builder, info: &TableInfo, key: &RowKey) -> AppResult<String> {
    let cols: &[String] = info.row_key.as_deref().unwrap_or_default();
    if let Some((extra, _)) = key.0.iter().find(|(n, _)| !cols.contains(n)) {
        return Err(invalid(format!("{extra} is not part of the row key")));
    }
    let mut conds = Vec::with_capacity(cols.len());
    for col in cols {
        let mut found = key.0.iter().filter(|(n, _)| n == col);
        let value = match (found.next(), found.next()) {
            (Some((_, v)), None) => v,
            (None, _) => {
                return Err(invalid(format!("row key is incomplete: {col} is missing")));
            }
            (Some(_), Some(_)) => {
                return Err(invalid(format!("row key column {col} is given twice")));
            }
        };
        let rhs = key_value(b, info, col, value)?;
        conds.push(format!("{} = {rhs}", quote_ident(b.d, col)));
    }
    Ok(conds.join(" AND "))
}

/// The bound value row key column `col` is compared with: complete bytes natively,
/// anything else as text cast to the column's type like a filter value
/// (`Builder::typed`).
pub(super) fn key_value(
    b: &mut Builder,
    info: &TableInfo,
    col: &str,
    value: &CellValue,
) -> AppResult<String> {
    let column = known(info, col)?;
    Ok(match key_param(b.d, col, value)? {
        SqlParam::Text(t) => b.typed(&t, &column.base_type),
        SqlParam::Bytes(v) => b.bytes(v),
    })
}

/// A loaded key value as a parameter: complete bytes natively, everything else as text
/// the database parses back to the same value.
fn key_param(d: Dialect, col: &str, v: &CellValue) -> AppResult<SqlParam> {
    let truncated = || {
        invalid(format!(
            "row key value of {col} is truncated: it cannot be edited"
        ))
    };
    Ok(SqlParam::Text(match v {
        CellValue::Null => return Err(invalid("row has a NULL key: it cannot be edited")),
        CellValue::Absent => {
            return Err(invalid(format!(
                "row has no value for key {col}: it cannot be edited"
            )));
        }
        CellValue::LongText { .. } => return Err(truncated()),
        CellValue::Bytes { len, hex_preview } => {
            if *len > BYTES_PREVIEW as u64 {
                return Err(truncated());
            }
            return decode_hex(hex_preview)
                .filter(|b| b.len() as u64 == *len)
                .map(SqlParam::Bytes)
                .ok_or_else(|| invalid(format!("row key value of {col} is not valid hex")));
        }
        CellValue::Bool(b) => match (d, b) {
            (Dialect::Postgres, true) => "true".into(),
            (Dialect::Postgres, false) => "false".into(),
            (_, true) => "1".into(),
            (_, false) => "0".into(),
        },
        CellValue::Int(i) => i.to_string(),
        // Shortest representation that parses back to the same double.
        CellValue::Float(f) => format!("{f:?}"),
        CellValue::BigInt(s)
        | CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s) => s.clone(),
    }))
}

/// Why `Session::apply` stops before COMMIT: `Abort` is returned as `Err` (lost
/// connection, cancel: rolled back), `Failed` as the outcome. The COMMIT step itself goes
/// through [`commit_failed`].
pub(crate) enum Halt {
    Abort(AppError),
    /// Boxed: the outcome (with its error) is large next to `Ok(())`.
    Failed(Box<ApplyOutcome>),
}

impl Halt {
    pub(crate) fn into_result(self) -> AppResult<ApplyOutcome> {
        match self {
            Halt::Abort(e) => Err(e),
            Halt::Failed(o) => Ok(*o),
        }
    }
}

/// Errors that end `apply` with `Err` instead of a failed outcome.
fn aborts(e: &AppError) -> bool {
    matches!(
        e.kind,
        ErrorKind::ConnectionLost | ErrorKind::Connection | ErrorKind::Cancelled
    )
}

fn failed(index: Option<usize>, affected: Vec<u64>, e: AppError) -> ApplyOutcome {
    ApplyOutcome {
        applied: false,
        affected,
        failed_index: index,
        error: Some(e),
    }
}

pub(crate) fn check_apply_args(stmts: &[Statement], expect_one: &[bool]) -> AppResult<()> {
    if stmts.len() != expect_one.len() {
        return Err(invalid("apply: one expect_one flag per statement"));
    }
    Ok(())
}

/// Records the result of statement `index` (rows touched, or its error); a `Halt` means
/// roll back now.
pub(crate) fn record(
    index: usize,
    expect_one: bool,
    result: AppResult<u64>,
    affected: &mut Vec<u64>,
) -> Result<(), Halt> {
    match result {
        Ok(n) => {
            affected.push(n);
            if expect_one && n != 1 {
                return Err(Halt::Failed(Box::new(failed(
                    Some(index),
                    std::mem::take(affected),
                    AppError::new(ErrorKind::Query, STALE_ROW),
                ))));
            }
            Ok(())
        }
        Err(e) if aborts(&e) => Err(Halt::Abort(e)),
        Err(e) => Err(Halt::Failed(Box::new(failed(
            Some(index),
            std::mem::take(affected),
            e,
        )))),
    }
}

pub(crate) fn applied(affected: Vec<u64>) -> ApplyOutcome {
    ApplyOutcome {
        applied: true,
        affected,
        failed_index: None,
        error: None,
    }
}

/// Message of an interrupted COMMIT (`Connection`: outcome unknown).
pub const COMMIT_INTERRUPTED: &str =
    "the commit was interrupted: whether it was written is unknown";

/// The COMMIT step failed. A plain error (e.g. a deferred constraint) means nothing was
/// written: a failed outcome. An aborting error is returned as `Err`, and none of them
/// says whether the COMMIT completed on the server: a lost connection stays
/// `ConnectionLost`, a connection error `Connection`, and a cancel that landed on the
/// COMMIT (MySQL `KILL QUERY` → error 1317 → `Cancelled`) becomes `Connection`
/// ([`COMMIT_INTERRUPTED`]) so the caller never reports "cancelled, nothing written" for
/// it. Shared by every engine's `Session::apply`.
pub(crate) fn commit_failed(affected: Vec<u64>, e: AppError) -> AppResult<ApplyOutcome> {
    if e.kind == ErrorKind::Cancelled {
        return Err(AppError::new(ErrorKind::Connection, COMMIT_INTERRUPTED));
    }
    if aborts(&e) {
        return Err(e);
    }
    Ok(failed(None, affected, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ObjectRef;

    fn column(name: &str, type_name: &str, base_type: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: type_name.into(),
            base_type: base_type.into(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: type_name == "bytea",
            comment: None,
        }
    }

    /// `<schema>.order (id integer, code text, amount numeric(12,2), note text,
    /// upper_note generated, data bytea)`, row key (id, code).
    fn info(schema: &str) -> TableInfo {
        let mut id = column("id", "integer", "integer");
        id.auto_increment = true;
        let mut generated = column("upper_note", "text", "text");
        generated.generated = true;
        TableInfo {
            object: ObjectRef {
                schema: Some(schema.into()),
                name: "order".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![
                id,
                column("code", "text", "text"),
                column("amount", "numeric(12,2)", "numeric"),
                column("note", "text", "text"),
                generated,
                column("data", "bytea", "bytea"),
            ],
            primary_key: vec!["id".into(), "code".into()],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into(), "code".into()]),
            has_rowid: false,
            order_key: Vec::new(),
        }
    }

    fn key(pairs: &[(&str, CellValue)]) -> RowKey {
        RowKey(
            pairs
                .iter()
                .map(|(c, v)| (c.to_string(), v.clone()))
                .collect(),
        )
    }

    fn std_key() -> RowKey {
        key(&[
            ("id", CellValue::Int(7)),
            ("code", CellValue::Text("a'b".into())),
        ])
    }

    fn text(s: &str) -> EditValue {
        EditValue::Text(s.into())
    }

    fn set(pairs: &[(&str, EditValue)]) -> Vec<(String, EditValue)> {
        pairs
            .iter()
            .map(|(c, v)| (c.to_string(), v.clone()))
            .collect()
    }

    fn texts(v: &[&str]) -> Vec<SqlParam> {
        v.iter().map(|s| SqlParam::Text(s.to_string())).collect()
    }

    fn update() -> RowChange {
        RowChange::Update {
            key: std_key(),
            set: set(&[("amount", text("12.30")), ("note", EditValue::Null)]),
        }
    }

    fn err(d: Dialect, info: &TableInfo, c: &RowChange) -> String {
        let e = build_change(d, info, c).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        e.message
    }

    #[test]
    fn update_sql_per_dialect() {
        let s = build_change(Dialect::Postgres, &info("public"), &update()).unwrap();
        assert_eq!(
            s.sql,
            r#"UPDATE "public"."order" SET "amount" = CAST($1::text AS numeric), "note" = NULL WHERE "id" = CAST($2::text AS integer) AND "code" = CAST($3::text AS text)"#
        );
        assert_eq!(s.params, texts(&["12.30", "7", "a'b"]));

        let s = build_change(Dialect::MySql, &info("shop"), &update()).unwrap();
        assert_eq!(
            s.sql,
            "UPDATE `shop`.`order` SET `amount` = ?, `note` = NULL WHERE `id` = ? AND `code` = ?"
        );
        assert_eq!(s.params, texts(&["12.30", "7", "a'b"]));

        let s = build_change(Dialect::Sqlite, &info("main"), &update()).unwrap();
        assert_eq!(
            s.sql,
            r#"UPDATE "main"."order" SET "amount" = ?, "note" = NULL WHERE "id" = ? AND "code" = ?"#
        );
    }

    #[test]
    fn update_to_default_per_dialect() {
        let c = RowChange::Update {
            key: std_key(),
            set: set(&[("note", EditValue::Default), ("data", EditValue::Default)]),
        };
        // PostgreSQL and MySQL/MariaDB take the DEFAULT keyword in an UPDATE.
        let s = build_change(Dialect::Postgres, &info("public"), &c).unwrap();
        assert_eq!(
            s.sql,
            r#"UPDATE "public"."order" SET "note" = DEFAULT, "data" = DEFAULT WHERE "id" = CAST($1::text AS integer) AND "code" = CAST($2::text AS text)"#
        );
        assert_eq!(s.params, texts(&["7", "a'b"]));
        let s = build_change(Dialect::MySql, &info("shop"), &c).unwrap();
        assert_eq!(
            s.sql,
            "UPDATE `shop`.`order` SET `note` = DEFAULT, `data` = DEFAULT WHERE `id` = ? AND `code` = ?"
        );

        // SQLite has no DEFAULT in an UPDATE: the column's default expression, else NULL
        // (what an INSERT leaving the column out writes).
        let mut t = info("main");
        t.columns[3].default = Some("'n/a'".into());
        let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
        assert_eq!(
            s.sql,
            r#"UPDATE "main"."order" SET "note" = ('n/a'), "data" = NULL WHERE "id" = ? AND "code" = ?"#
        );
        assert_eq!(s.params, texts(&["7", "a'b"]));
        // An expression keeps its meaning (parenthesized), and a line comment kept in the
        // schema's text ends before the rest of the statement.
        t.columns[3].default = Some("1 + 2 -- three".into());
        let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
        assert_eq!(
            s.sql,
            "UPDATE \"main\".\"order\" SET \"note\" = (\n1 + 2 -- three\n), \"data\" = NULL WHERE \"id\" = ? AND \"code\" = ?"
        );

        // A default written as one identifier token (quoted or bare) is a string to SQLite
        // (an INSERT stores its text), never a column: it is written as a string literal.
        let note = |default: &str| {
            let mut t = info("main");
            t.columns[3].default = Some(default.into());
            let c = RowChange::Update {
                key: std_key(),
                set: set(&[("note", EditValue::Default)]),
            };
            let sql = build_change(Dialect::Sqlite, &t, &c).unwrap().sql;
            let rhs = sql.split(" WHERE ").next().unwrap();
            rhs.strip_prefix(r#"UPDATE "main"."order" SET "note" = "#)
                .unwrap()
                .to_string()
        };
        assert_eq!(note(r#""abc""#), "('abc')");
        assert_eq!(note(r#""it's ""x""""#), r#"('it''s "x"')"#);
        assert_eq!(note("hello"), "('hello')");
        assert_eq!(note("`a``b`"), "('a`b')");
        assert_eq!(note("[x y]"), "('x y')");
        // Literals and keywords keep their meaning.
        for kept in [
            "'abc'",
            "7",
            "-1.5",
            "TRUE",
            "false",
            "NULL",
            "CURRENT_TIMESTAMP",
            "current_date",
            "X'00'",
            "\"a\" || 'b'",
        ] {
            assert_eq!(note(kept), format!("({kept})"), "{kept}");
        }
    }

    #[test]
    fn key_follows_row_key_order_whatever_the_pair_order() {
        let c = RowChange::Delete {
            key: key(&[
                ("code", CellValue::Text("x".into())),
                ("id", CellValue::Int(1)),
            ]),
        };
        let s = build_change(Dialect::MySql, &info("shop"), &c).unwrap();
        assert_eq!(
            s.sql,
            "DELETE FROM `shop`.`order` WHERE `id` = ? AND `code` = ?"
        );
        assert_eq!(s.params, texts(&["1", "x"]));
    }

    #[test]
    fn insert_omits_default_columns() {
        let c = RowChange::Insert {
            values: set(&[
                ("id", EditValue::Default),
                ("code", text("c1")),
                ("amount", EditValue::Null),
                ("upper_note", EditValue::Default),
            ]),
        };
        let s = build_change(Dialect::Postgres, &info("public"), &c).unwrap();
        assert_eq!(
            s.sql,
            r#"INSERT INTO "public"."order" ("code", "amount") VALUES (CAST($1::text AS text), NULL)"#
        );
        assert_eq!(s.params, texts(&["c1"]));
        let s = build_change(Dialect::MySql, &info("shop"), &c).unwrap();
        assert_eq!(
            s.sql,
            "INSERT INTO `shop`.`order` (`code`, `amount`) VALUES (?, NULL)"
        );
    }

    #[test]
    fn insert_of_defaults_only() {
        let c = RowChange::Insert {
            values: set(&[("id", EditValue::Default)]),
        };
        for (d, schema, want) in [
            (
                Dialect::Postgres,
                "public",
                r#"INSERT INTO "public"."order" DEFAULT VALUES"#,
            ),
            (
                Dialect::Sqlite,
                "main",
                r#"INSERT INTO "main"."order" DEFAULT VALUES"#,
            ),
            (
                Dialect::MySql,
                "shop",
                "INSERT INTO `shop`.`order` () VALUES ()",
            ),
        ] {
            let s = build_change(d, &info(schema), &c).unwrap();
            assert_eq!(s.sql, want);
            assert!(s.params.is_empty());
            let empty = RowChange::Insert { values: vec![] };
            assert_eq!(build_change(d, &info(schema), &empty).unwrap().sql, want);
        }
    }

    #[test]
    fn delete_converts_key_values_to_text() {
        let mut t = info("public");
        t.row_key = Some(
            ["b", "big", "dec", "f", "ts", "j", "bin"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        );
        for (n, ty) in [
            ("b", "boolean"),
            ("big", "bigint"),
            ("dec", "numeric"),
            ("f", "double precision"),
            ("ts", "timestamp without time zone"),
            ("j", "jsonb"),
            ("bin", "bytea"),
        ] {
            t.columns.push(column(n, ty, ty));
        }
        let c = RowChange::Delete {
            key: key(&[
                ("b", CellValue::Bool(true)),
                ("big", CellValue::BigInt("9007199254740993".into())),
                ("dec", CellValue::Decimal("12.30".into())),
                ("f", CellValue::Float(0.1)),
                ("ts", CellValue::Temporal("2024-02-29 13:45:01".into())),
                ("j", CellValue::Json(r#"{"a": 1}"#.into())),
                (
                    "bin",
                    CellValue::Bytes {
                        len: 2,
                        hex_preview: "dead".into(),
                    },
                ),
            ]),
        };
        let s = build_change(Dialect::Postgres, &t, &c).unwrap();
        assert_eq!(
            s.sql,
            r#"DELETE FROM "public"."order" WHERE "b" = CAST($1::text AS boolean) AND "big" = CAST($2::text AS bigint) AND "dec" = CAST($3::text AS numeric) AND "f" = CAST($4::text AS double precision) AND "ts" = CAST($5::text AS timestamp without time zone) AND "j" = CAST($6::text AS jsonb) AND "bin" = $7"#
        );
        let mut want = texts(&[
            "true",
            "9007199254740993",
            "12.30",
            "0.1",
            "2024-02-29 13:45:01",
            r#"{"a": 1}"#,
        ]);
        want.push(SqlParam::Bytes(vec![0xde, 0xad]));
        assert_eq!(s.params, want);

        // Booleans are 1 / 0 outside PostgreSQL; bytes stay native.
        let s = build_change(Dialect::MySql, &t, &c).unwrap();
        assert_eq!(s.params[0], SqlParam::Text("1".into()));
        assert_eq!(s.params[6], SqlParam::Bytes(vec![0xde, 0xad]));
        assert!(s.sql.ends_with("AND `bin` = ?"), "{}", s.sql);
        let mut c = c;
        if let RowChange::Delete { key } = &mut c {
            key.0[0].1 = CellValue::Bool(false);
        }
        let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
        assert_eq!(s.params[0], SqlParam::Text("0".into()));
    }

    #[test]
    fn float_key_round_trips() {
        let mut t = info("public");
        t.columns.push(column("f", "real", "real"));
        t.row_key = Some(vec!["f".into()]);
        for f in [0.1f64, 1e300, -2.5e-12, 3.0] {
            let c = RowChange::Delete {
                key: key(&[("f", CellValue::Float(f))]),
            };
            let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
            let SqlParam::Text(p) = &s.params[0] else {
                panic!("text param")
            };
            assert_eq!(p.parse::<f64>().unwrap(), f, "{p}");
        }
    }

    #[test]
    fn tricky_identifiers_are_quoted_and_survive_the_preview() {
        let mut t = info("public");
        t.object.name = "we\"ird`$1?".into();
        t.columns.push(column("a$1", "text", "text"));
        t.columns.push(column("q?", "text", "text"));
        let c = RowChange::Update {
            key: std_key(),
            set: set(&[("a$1", text("x")), ("q?", text("y"))]),
        };
        let s = build_change(Dialect::Postgres, &t, &c).unwrap();
        assert_eq!(
            s.sql,
            r#"UPDATE "public"."we""ird`$1?" SET "a$1" = CAST($1::text AS text), "q?" = CAST($2::text AS text) WHERE "id" = CAST($3::text AS integer) AND "code" = CAST($4::text AS text)"#
        );
        assert_eq!(
            render_preview(Dialect::Postgres, &s, true),
            r#"UPDATE "public"."we""ird`$1?" SET "a$1" = CAST('x'::text AS text), "q?" = CAST('y'::text AS text) WHERE "id" = CAST('7'::text AS integer) AND "code" = CAST('a''b'::text AS text)"#
        );
        let s = build_change(Dialect::MySql, &t, &c).unwrap();
        assert_eq!(
            s.sql,
            "UPDATE `public`.`we\"ird``$1?` SET `a$1` = ?, `q?` = ? WHERE `id` = ? AND `code` = ?"
        );
        assert_eq!(
            render_preview(Dialect::MySql, &s, true),
            "UPDATE `public`.`we\"ird``$1?` SET `a$1` = 'x', `q?` = 'y' WHERE `id` = '7' AND `code` = 'a''b'"
        );
        let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
        assert_eq!(
            render_preview(Dialect::Sqlite, &s, true),
            r#"UPDATE "public"."we""ird`$1?" SET "a$1" = 'x', "q?" = 'y' WHERE "id" = '7' AND "code" = 'a''b'"#
        );
    }

    #[test]
    fn preview_skips_comments_of_a_sqlite_default() {
        // A comment in the schema's default text holds a quote and a `?`: neither is a
        // literal nor a parameter, so the WHERE values land where they run.
        for default in ["1 -- it's one? ok", "1 /* it's one? */"] {
            let mut t = info("main");
            t.columns[3].default = Some(default.into());
            let c = RowChange::Update {
                key: std_key(),
                set: set(&[("note", EditValue::Default)]),
            };
            let s = build_change(Dialect::Sqlite, &t, &c).unwrap();
            let shown = render_preview(Dialect::Sqlite, &s, true);
            assert!(shown.contains(default), "{shown}");
            assert!(
                shown.ends_with(r#"WHERE "id" = '7' AND "code" = 'a''b'"#),
                "{shown}"
            );
        }
        // Outside SQLite's defaults nothing changes: `--` in a quoted identifier stays text.
        let s = Statement {
            sql: r#"SELECT "a--b" FROM t WHERE x = ? AND y = ?"#.into(),
            params: texts(&["1", "2"]),
        };
        assert_eq!(
            render_preview(Dialect::Sqlite, &s, true),
            r#"SELECT "a--b" FROM t WHERE x = '1' AND y = '2'"#
        );
    }

    #[test]
    fn preview_escapes_literals_and_is_never_the_bound_sql() {
        let c = RowChange::Update {
            key: std_key(),
            set: set(&[("note", text("it's '; DROP TABLE x; --"))]),
        };
        for (d, schema) in [
            (Dialect::Postgres, "public"),
            (Dialect::MySql, "shop"),
            (Dialect::Sqlite, "main"),
        ] {
            let s = build_change(d, &info(schema), &c).unwrap();
            let p = render_preview(d, &s, true);
            assert_ne!(p, s.sql);
            assert!(p.contains("'it''s ''; DROP TABLE x; --'"), "{p}");
            assert!(!p.contains('?') && !p.contains("$1"), "{p}");
        }
        let bytes = Statement {
            sql: "DELETE FROM t WHERE b = $1 AND c = $2".into(),
            params: vec![
                SqlParam::Bytes(vec![0xde, 0xad]),
                SqlParam::Text("x".into()),
            ],
        };
        assert_eq!(
            render_preview(Dialect::Postgres, &bytes, true),
            r"DELETE FROM t WHERE b = E'\\xdead' AND c = 'x'"
        );
        let bytes = Statement {
            sql: "DELETE FROM t WHERE b = ?".into(),
            params: vec![SqlParam::Bytes(vec![0x00, 0xff])],
        };
        assert_eq!(
            render_preview(Dialect::MySql, &bytes, true),
            "DELETE FROM t WHERE b = X'00ff'"
        );
        assert_eq!(
            render_preview(Dialect::Sqlite, &bytes, true),
            "DELETE FROM t WHERE b = X'00ff'"
        );
        // MySQL: backslashes are escapes under the default sql_mode, so they are doubled
        // (a quote after a backslash must not close the literal).
        let tricky = Statement {
            sql: "DELETE FROM t WHERE a = ? AND b = ?".into(),
            params: texts(&[r"C:\new", r"\'; DROP TABLE users; -- "]),
        };
        let tricky_pg = Statement {
            sql: "DELETE FROM t WHERE a = $1 AND b = $2 AND c = $3".into(),
            params: texts(&[r"C:\new", r"\'; DROP TABLE users; -- ", "plain"]),
        };
        assert_eq!(
            render_preview(Dialect::MySql, &tricky, true),
            r"DELETE FROM t WHERE a = 'C:\\new' AND b = '\\''; DROP TABLE users; -- '"
        );
        assert_eq!(
            render_preview(Dialect::Sqlite, &tricky, true),
            r"DELETE FROM t WHERE a = 'C:\new' AND b = '\''; DROP TABLE users; -- '"
        );
        // PostgreSQL: a backslash makes it an E'' literal (same reading in every string mode).
        assert_eq!(
            render_preview(Dialect::Postgres, &tricky_pg, true),
            r"DELETE FROM t WHERE a = E'C:\\new' AND b = E'\\''; DROP TABLE users; -- ' AND c = 'plain'"
        );
        // $10 is the tenth parameter, not $1 followed by 0.
        let many = Statement {
            sql: (1..=10)
                .map(|i| format!("${i}"))
                .collect::<Vec<_>>()
                .join(","),
            params: (1..=10).map(|i| SqlParam::Text(format!("v{i}"))).collect(),
        };
        assert_eq!(
            render_preview(Dialect::Postgres, &many, true),
            "'v1','v2','v3','v4','v5','v6','v7','v8','v9','v10'"
        );
    }

    #[test]
    fn refuses_read_only_tables() {
        let mut view = info("public");
        view.kind = ObjectKind::View;
        assert_eq!(
            err(Dialect::Postgres, &view, &update()),
            "table is read-only: it is a view"
        );
        let mut keyless = info("public");
        keyless.row_key = None;
        assert_eq!(
            err(Dialect::Postgres, &keyless, &update()),
            "table is read-only: no primary key or unique index on NOT NULL columns"
        );
        assert_eq!(
            err(
                Dialect::Postgres,
                &keyless,
                &RowChange::Insert { values: vec![] }
            ),
            "table is read-only: no primary key or unique index on NOT NULL columns"
        );
    }

    #[test]
    fn refuses_bad_columns_and_values() {
        let t = info("public");
        let d = Dialect::Postgres;
        let upd = |s: Vec<(String, EditValue)>| RowChange::Update {
            key: std_key(),
            set: s,
        };
        assert_eq!(
            err(d, &t, &upd(set(&[("nope", text("x"))]))),
            "unknown column nope"
        );
        assert_eq!(
            err(d, &t, &upd(set(&[("upper_note", text("x"))]))),
            "upper_note is a generated column"
        );
        assert_eq!(
            err(
                d,
                &t,
                &RowChange::Insert {
                    values: set(&[("upper_note", text("x"))])
                }
            ),
            "upper_note is a generated column"
        );
        assert_eq!(
            err(
                d,
                &t,
                &RowChange::Insert {
                    values: set(&[("nope", EditValue::Default)])
                }
            ),
            "unknown column nope"
        );
        assert_eq!(
            err(d, &t, &upd(set(&[("upper_note", EditValue::Default)]))),
            "upper_note is a generated column"
        );
        assert_eq!(
            err(
                d,
                &t,
                &upd(set(&[("note", text("a")), ("note", text("b"))]))
            ),
            "note is set twice"
        );
        assert_eq!(err(d, &t, &upd(vec![])), "nothing to update");
    }

    #[test]
    fn refuses_text_in_binary_columns() {
        let t = info("public");
        let d = Dialect::Postgres;
        let upd = RowChange::Update {
            key: std_key(),
            set: set(&[("data", text("\\xdead"))]),
        };
        assert_eq!(err(d, &t, &upd), "binary columns can't be edited as text");
        let ins = RowChange::Insert {
            values: set(&[("code", text("a")), ("data", text("00"))]),
        };
        assert_eq!(err(d, &t, &ins), "binary columns can't be edited as text");
        // NULL and DEFAULT carry no text: allowed.
        let null = RowChange::Update {
            key: std_key(),
            set: set(&[("data", EditValue::Null)]),
        };
        assert!(build_change(d, &t, &null).is_ok());
        let default = RowChange::Insert {
            values: set(&[("code", text("a")), ("data", EditValue::Default)]),
        };
        assert!(build_change(d, &t, &default).is_ok());
    }

    #[test]
    fn refuses_unusable_keys() {
        let t = info("public");
        let d = Dialect::Postgres;
        let del = |k: RowKey| RowChange::Delete { key: k };
        assert_eq!(
            err(d, &t, &del(key(&[("id", CellValue::Int(1))]))),
            "row key is incomplete: code is missing"
        );
        assert_eq!(
            err(
                d,
                &t,
                &del(key(&[
                    ("id", CellValue::Int(1)),
                    ("code", CellValue::Text("x".into())),
                    ("note", CellValue::Text("y".into())),
                ]))
            ),
            "note is not part of the row key"
        );
        assert_eq!(
            err(
                d,
                &t,
                &del(key(&[
                    ("id", CellValue::Int(1)),
                    ("id", CellValue::Int(2)),
                    ("code", CellValue::Text("x".into())),
                ]))
            ),
            "row key column id is given twice"
        );
        assert_eq!(
            err(
                d,
                &t,
                &del(key(&[
                    ("id", CellValue::Null),
                    ("code", CellValue::Text("x".into())),
                ]))
            ),
            "row has a NULL key: it cannot be edited"
        );
        assert_eq!(
            err(
                d,
                &t,
                &del(key(&[
                    ("id", CellValue::Int(1)),
                    (
                        "code",
                        CellValue::LongText {
                            preview: "x".into(),
                            len: 20_000
                        }
                    ),
                ]))
            ),
            "row key value of code is truncated: it cannot be edited"
        );
        let mut bin = info("public");
        bin.row_key = Some(vec!["data".into()]);
        assert_eq!(
            err(
                d,
                &bin,
                &del(key(&[(
                    "data",
                    CellValue::Bytes {
                        len: 65,
                        hex_preview: "00".repeat(64)
                    }
                )]))
            ),
            "row key value of data is truncated: it cannot be edited"
        );
        // Exactly 64 bytes is complete.
        let s = build_change(
            d,
            &bin,
            &del(key(&[(
                "data",
                CellValue::Bytes {
                    len: 64,
                    hex_preview: "ab".repeat(64),
                },
            )])),
        )
        .unwrap();
        assert_eq!(s.params, vec![SqlParam::Bytes(vec![0xab; 64])]);
    }

    #[test]
    fn cell_statements_select_one_column_by_key() {
        let t = info("public");
        let k = std_key();
        let s = build_cell_value(Dialect::Postgres, &t, &k, "note").unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT "note" FROM "public"."order" WHERE "id" = CAST($1::text AS integer) AND "code" = CAST($2::text AS text)"#
        );
        assert_eq!(s.params, texts(&["7", "a'b"]));
        let s = build_cell_size(Dialect::Postgres, &t, &k, "note")
            .unwrap()
            .unwrap();
        assert!(
            s.sql.starts_with(
                r#"SELECT octet_length(CAST("note" AS text)) FROM "public"."order" WHERE"#
            ),
            "{}",
            s.sql
        );
        // Bytes are always a preview: no size to check (any dialect's binary type).
        assert!(
            build_cell_size(Dialect::Postgres, &t, &k, "data")
                .unwrap()
                .is_none()
        );
        let mut my = info("shop");
        my.columns[5].type_name = "varbinary(16)".into();
        assert!(
            build_cell_size(Dialect::MySql, &my, &k, "data")
                .unwrap()
                .is_none()
        );
        let mut lite = info("main");
        lite.columns[5].type_name = "BLOB".into();
        assert!(
            build_cell_size(Dialect::Sqlite, &lite, &k, "data")
                .unwrap()
                .is_none()
        );
        let s = build_cell_size(Dialect::MySql, &info("shop"), &k, "note")
            .unwrap()
            .unwrap();
        assert!(
            s.sql.starts_with("SELECT OCTET_LENGTH(`note`) FROM"),
            "{}",
            s.sql
        );
        let s = build_cell_size(Dialect::Sqlite, &info("main"), &k, "note")
            .unwrap()
            .unwrap();
        assert!(
            s.sql
                .starts_with(r#"SELECT length(CAST("note" AS BLOB)) FROM"#),
            "{}",
            s.sql
        );
        // Generated columns can be read.
        assert!(build_cell_value(Dialect::Sqlite, &info("main"), &k, "upper_note").is_ok());
        let e = build_cell_value(Dialect::Sqlite, &info("main"), &k, "nope").unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "unknown column nope")
        );
        let mut view = info("main");
        view.kind = ObjectKind::View;
        view.row_key = None;
        assert_eq!(
            build_cell_value(Dialect::Sqlite, &view, &k, "note")
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
    }

    #[test]
    fn serde_shapes() {
        use serde_json::json;
        assert_eq!(
            serde_json::to_value(text("x")).unwrap(),
            json!({"t": "text", "v": "x"})
        );
        assert_eq!(
            serde_json::to_value(EditValue::Default).unwrap(),
            json!({"t": "default"})
        );
        let c: RowChange = serde_json::from_value(json!({
            "kind": "update",
            "key": [["id", {"t": "int", "v": 7}], ["code", {"t": "text", "v": "a'b"}]],
            "set": [["amount", {"t": "text", "v": "12.30"}], ["note", {"t": "null"}]]
        }))
        .unwrap();
        assert_eq!(c, update());
        let c: RowChange = serde_json::from_value(json!({
            "kind": "insert", "values": [["id", {"t": "default"}]]
        }))
        .unwrap();
        assert!(!c.expects_one_row());
        let c: RowChange = serde_json::from_value(json!({
            "kind": "delete",
            "key": [["data", {"t": "bytes", "v": {"len": 1, "hexPreview": "00"}}]]
        }))
        .unwrap();
        assert!(c.expects_one_row());
        let o = ApplyOutcome {
            applied: false,
            affected: vec![1, 0],
            failed_index: Some(1),
            error: Some(AppError::new(ErrorKind::Query, STALE_ROW)),
        };
        assert_eq!(
            serde_json::to_value(&o).unwrap(),
            json!({
                "applied": false, "affected": [1, 0], "failedIndex": 1,
                "error": {"kind": "query", "message": STALE_ROW}
            })
        );
    }

    #[test]
    fn record_enforces_exactly_one_row() {
        let mut affected = vec![];
        assert!(record(0, true, Ok(1), &mut affected).is_ok());
        assert!(record(1, false, Ok(3), &mut affected).is_ok());
        match record(2, true, Ok(0), &mut affected) {
            Err(Halt::Failed(o)) => {
                assert!(!o.applied);
                assert_eq!(o.affected, vec![1, 3, 0]);
                assert_eq!(o.failed_index, Some(2));
                let e = o.error.unwrap();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Query, STALE_ROW));
            }
            _ => panic!("0 rows must fail"),
        }
        let mut affected = vec![];
        assert!(matches!(
            record(0, true, Ok(2), &mut affected),
            Err(Halt::Failed(_))
        ));
        match record(
            4,
            true,
            Err(AppError::new(ErrorKind::Query, "boom")),
            &mut vec![1],
        ) {
            Err(Halt::Failed(o)) => {
                assert_eq!(o.affected, vec![1]);
                assert_eq!(o.failed_index, Some(4));
                assert_eq!(o.error.unwrap().message, "boom");
            }
            _ => panic!("a statement error fails the outcome"),
        }
        for kind in [ErrorKind::ConnectionLost, ErrorKind::Cancelled] {
            match record(0, true, Err(AppError::new(kind, "x")), &mut vec![]) {
                Err(Halt::Abort(e)) => assert_eq!(e.kind, kind),
                _ => panic!("{kind:?} aborts"),
            }
        }
        let o = applied(vec![1, 1]);
        assert!(o.applied && o.failed_index.is_none() && o.error.is_none());
        let o = commit_failed(vec![1], AppError::new(ErrorKind::Query, "deferred")).unwrap();
        assert!(!o.applied && o.failed_index.is_none());
        assert_eq!(o.error.unwrap().message, "deferred");
        assert_eq!(
            commit_failed(vec![], AppError::new(ErrorKind::ConnectionLost, "x"))
                .unwrap_err()
                .kind,
            ErrorKind::ConnectionLost
        );
        let e = commit_failed(vec![], AppError::new(ErrorKind::Connection, "y")).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Connection, "y"));
        let one = Statement {
            sql: "x".into(),
            params: vec![],
        };
        assert!(check_apply_args(std::slice::from_ref(&one), &[true]).is_ok());
        assert_eq!(
            check_apply_args(&[one], &[]).unwrap_err().kind,
            ErrorKind::Invalid
        );
    }

    /// A cancel (MySQL KILL QUERY → error 1317) that lands on COMMIT does not mean nothing
    /// was written: the COMMIT may have completed. Reported as an unknown outcome.
    #[test]
    fn interrupted_commit_is_an_unknown_outcome() {
        let e = commit_failed(
            vec![1, 1],
            AppError::new(ErrorKind::Cancelled, "interrupted"),
        )
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_eq!(e.message, COMMIT_INTERRUPTED);
        assert_eq!(
            COMMIT_INTERRUPTED,
            "the commit was interrupted: whether it was written is unknown"
        );
    }

    #[test]
    fn schema_change_errors() {
        let q = |m: &str| AppError::new(ErrorKind::Query, m);
        for m in [
            "Unknown column 'v' in 'field list'",
            "no such column: v",
            "no such table: main.t",
            r#"column "v" of relation "t" does not exist"#,
            r#"relation "s.t" does not exist"#,
            "Table 'db.t' doesn't exist",
        ] {
            assert!(suggests_schema_change(&q(m)), "{m}");
        }
        for m in [STALE_ROW, "duplicate key value violates unique constraint"] {
            assert!(!suggests_schema_change(&q(m)), "{m}");
        }
        assert!(!suggests_schema_change(&AppError::new(
            ErrorKind::ConnectionLost,
            "no such table"
        )));
    }

    #[test]
    fn render_preview_unchanged() {
        // The literals taken out of `render_preview` are the ones it showed before.
        let dialects = [
            Dialect::Postgres,
            Dialect::MySql,
            Dialect::Sqlite,
            Dialect::SqlServer,
            Dialect::ClickHouse,
        ];
        let text = r"it's C:\new";
        let bytes = [0x00, 0x5c, 0x27, 0xff];
        let want = [
            (r"E'it''s C:\\new'", r"E'\\x005c27ff'"),
            (r"'it''s C:\\new'", "X'005c27ff'"),
            (r"'it''s C:\new'", "X'005c27ff'"),
            (r"N'it''s C:\new'", "0x005c27ff"),
            (r"'it\'s C:\\new'", "unhex('005c27ff')"),
        ];
        for (d, (want_text, want_bytes)) in dialects.into_iter().zip(want) {
            assert_eq!(text_literal(d, text, true), want_text, "{d:?}");
            assert_eq!(bytes_literal(d, &bytes), want_bytes, "{d:?}");
            let (a, b) = match d {
                Dialect::Postgres => ("$1", "$2"),
                Dialect::SqlServer => ("@P1", "@P2"),
                Dialect::MySql | Dialect::Sqlite => ("?", "?"),
                Dialect::ClickHouse => ("{p1:String}", "{p2:String}"),
            };
            let s = Statement {
                sql: format!("UPDATE t SET a = {a} WHERE b = {b}"),
                params: vec![SqlParam::Text(text.into()), SqlParam::Bytes(bytes.to_vec())],
            };
            assert_eq!(
                render_preview(d, &s, true),
                format!("UPDATE t SET a = {want_text} WHERE b = {want_bytes}"),
                "{d:?}"
            );
            // The hex form of the same bytes, as an export holds them.
            let mut out = String::from("b = ");
            push_hex_literal(&mut out, d, "005c27ff").unwrap();
            assert_eq!(out, format!("b = {want_bytes}"), "{d:?}");
            for bad in ["0", "zz", "00 OR 1=1", "é0", "00'"] {
                let mut out = String::from("b = ");
                let e = push_hex_literal(&mut out, d, bad).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{bad}");
                assert_eq!(out, "b = ", "nothing appended for {bad}");
            }
        }
        // Empty values are literals too.
        assert_eq!(bytes_literal(Dialect::Postgres, &[]), r"E'\\x'");
        assert_eq!(bytes_literal(Dialect::MySql, &[]), "X''");
        assert_eq!(bytes_literal(Dialect::SqlServer, &[]), "0x");
        // MySQL under a known NO_BACKSLASH_ESCAPES: `\` written single.
        assert_eq!(text_literal(Dialect::MySql, text, false), r"'it''s C:\new'");
    }

    #[test]
    fn mysql_preview_without_backslash_escapes() {
        // #44: under NO_BACKSLASH_ESCAPES a backslash is a plain character: shown single,
        // `'` still doubled; identifiers, placeholders and bytes as under the default mode.
        let c = RowChange::Update {
            key: std_key(),
            set: set(&[("note", text(r"C:\new 'x'"))]),
        };
        let s = build_change(Dialect::MySql, &info("shop"), &c).unwrap();
        assert_eq!(
            render_preview(Dialect::MySql, &s, false),
            r"UPDATE `shop`.`order` SET `note` = 'C:\new ''x''' WHERE `id` = '7' AND `code` = 'a''b'"
        );
        assert_eq!(
            render_preview(Dialect::MySql, &s, true),
            r"UPDATE `shop`.`order` SET `note` = 'C:\\new ''x''' WHERE `id` = '7' AND `code` = 'a''b'"
        );
        let bytes = Statement {
            sql: "UPDATE `t` SET `b` = ? WHERE `a` = ?".into(),
            params: vec![
                SqlParam::Bytes(vec![0x5c, 0x27]),
                SqlParam::Text(r"\".into()),
            ],
        };
        assert_eq!(
            render_preview(Dialect::MySql, &bytes, false),
            r"UPDATE `t` SET `b` = X'5c27' WHERE `a` = '\'"
        );
    }

    #[test]
    fn sql_server_update_and_delete() {
        let s = build_change(Dialect::SqlServer, &info("dbo"), &update()).unwrap();
        assert_eq!(
            s.sql,
            "UPDATE [dbo].[order] SET [amount] = @P1, [note] = NULL WHERE [id] = @P2 AND [code] = @P3"
        );
        assert_eq!(s.params, texts(&["12.30", "7", "a'b"]));
        let del = RowChange::Delete {
            key: key(&[
                ("id", CellValue::Bool(true)),
                ("code", CellValue::Text("x".into())),
            ]),
        };
        let s = build_change(Dialect::SqlServer, &info("dbo"), &del).unwrap();
        assert_eq!(
            s.sql,
            "DELETE FROM [dbo].[order] WHERE [id] = @P1 AND [code] = @P2"
        );
        // A bit is written 1 / 0.
        assert_eq!(s.params, texts(&["1", "x"]));
    }

    #[test]
    fn sql_server_insert_default_values() {
        let c = RowChange::Insert {
            values: set(&[("id", EditValue::Default)]),
        };
        let s = build_change(Dialect::SqlServer, &info("dbo"), &c).unwrap();
        assert_eq!(s.sql, "INSERT INTO [dbo].[order] DEFAULT VALUES");
        assert!(s.params.is_empty());
        let empty = RowChange::Insert { values: vec![] };
        assert_eq!(
            build_change(Dialect::SqlServer, &info("dbo"), &empty)
                .unwrap()
                .sql,
            "INSERT INTO [dbo].[order] DEFAULT VALUES"
        );
        let c = RowChange::Insert {
            values: set(&[("code", text("a")), ("note", EditValue::Null)]),
        };
        let s = build_change(Dialect::SqlServer, &info("dbo"), &c).unwrap();
        assert_eq!(
            s.sql,
            "INSERT INTO [dbo].[order] ([code], [note]) VALUES (@P1, NULL)"
        );
        assert_eq!(s.params, texts(&["a"]));
    }

    #[test]
    fn sql_server_cell_size_uses_datalength() {
        let t = info("dbo");
        let k = std_key();
        let s = build_cell_size(Dialect::SqlServer, &t, &k, "note")
            .unwrap()
            .unwrap();
        assert_eq!(
            s.sql,
            "SELECT DATALENGTH([note]) FROM [dbo].[order] WHERE [id] = @P1 AND [code] = @P2"
        );
        assert_eq!(s.params, texts(&["7", "a'b"]));
        let s = build_cell_value(Dialect::SqlServer, &t, &k, "note").unwrap();
        assert_eq!(
            s.sql,
            "SELECT [note] FROM [dbo].[order] WHERE [id] = @P1 AND [code] = @P2"
        );
        let mut bin = info("dbo");
        bin.columns[5].type_name = "varbinary(max)".into();
        assert!(
            build_cell_size(Dialect::SqlServer, &bin, &k, "data")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn sql_server_render_preview_reads_two_digit_placeholders() {
        // `@P10` is the tenth parameter, not `@P1` followed by 0.
        let many = Statement {
            sql: (1..=10)
                .rev()
                .map(|i| format!("@P{i}"))
                .collect::<Vec<_>>()
                .join(","),
            params: (1..=10).map(|i| SqlParam::Text(format!("v{i}"))).collect(),
        };
        assert_eq!(
            render_preview(Dialect::SqlServer, &many, true),
            "N'v10',N'v9',N'v8',N'v7',N'v6',N'v5',N'v4',N'v3',N'v2',N'v1'"
        );
        // Bracketed names (with `]]`) and literals are copied as is, `?` and `$1` are
        // plain text, bytes are `0x…`, backslashes are not escapes.
        let s = Statement {
            sql: "UPDATE [s].[we]]ird @P1 ?] SET [a$1] = @P2, [b] = N'@P1' + @P1 \
                  WHERE [k] = @P3 AND [c] LIKE N'%' + @P1 + N'%' ESCAPE '!' AND [d] = @P9"
                .into(),
            params: vec![
                SqlParam::Text(r"it's C:\new".into()),
                SqlParam::Text("x".into()),
                SqlParam::Bytes(vec![0x0a, 0xff]),
            ],
        };
        assert_eq!(
            render_preview(Dialect::SqlServer, &s, true),
            r"UPDATE [s].[we]]ird @P1 ?] SET [a$1] = N'x', [b] = N'@P1' + N'it''s C:\new' WHERE [k] = 0x0aff AND [c] LIKE N'%' + N'it''s C:\new' + N'%' ESCAPE '!' AND [d] = @P9"
        );
        // Built statements round-trip.
        let mut t = info("dbo");
        t.object.name = "we]ird @P1".into();
        let c = RowChange::Update {
            key: std_key(),
            set: set(&[("note", text("it's"))]),
        };
        let s = build_change(Dialect::SqlServer, &t, &c).unwrap();
        assert_eq!(
            render_preview(Dialect::SqlServer, &s, true),
            "UPDATE [dbo].[we]]ird @P1] SET [note] = N'it''s' WHERE [id] = N'7' AND [code] = N'a''b'"
        );
    }

    #[test]
    fn identity_value_is_refused() {
        let t = info("dbo");
        let d = Dialect::SqlServer;
        let identity = "id is an identity column: SQL Server generates its value";
        for v in [text("8"), EditValue::Null] {
            let ins = RowChange::Insert {
                values: set(&[("id", v.clone()), ("code", text("a"))]),
            };
            assert_eq!(err(d, &t, &ins), identity);
            let upd = RowChange::Update {
                key: std_key(),
                set: set(&[("id", v)]),
            };
            assert_eq!(err(d, &t, &upd), identity);
        }
        // DEFAULT on an UPDATE is refused too: an identity column cannot be updated.
        let upd = RowChange::Update {
            key: std_key(),
            set: set(&[("id", EditValue::Default)]),
        };
        assert_eq!(err(d, &t, &upd), identity);
        // Left to the server: accepted.
        let ins = RowChange::Insert {
            values: set(&[("id", EditValue::Default), ("code", text("a"))]),
        };
        assert_eq!(
            build_change(d, &t, &ins).unwrap().sql,
            "INSERT INTO [dbo].[order] ([code]) VALUES (@P1)"
        );
        // Other engines write auto-increment columns as before.
        for d in [Dialect::Postgres, Dialect::MySql, Dialect::Sqlite] {
            let ins = RowChange::Insert {
                values: set(&[("id", text("8")), ("code", text("a"))]),
            };
            assert!(build_change(d, &t, &ins).is_ok(), "{d:?}");
            let upd = RowChange::Update {
                key: std_key(),
                set: set(&[("id", text("8"))]),
            };
            assert!(build_change(d, &t, &upd).is_ok(), "{d:?}");
        }
    }

    #[test]
    fn schema_change_hints_cover_sql_server() {
        let q = |m: &str| AppError::new(ErrorKind::Query, m);
        for m in ["Invalid column name 'x'.", "Invalid object name 'dbo.t'."] {
            assert!(suggests_schema_change(&q(m)), "{m}");
        }
        assert!(!suggests_schema_change(&q(
            "Violation of PRIMARY KEY constraint 'pk_t'."
        )));
    }

    #[test]
    fn clickhouse_build_change_is_refused() {
        // Refused before anything else is looked at, even on a table that has a row key
        // and with every value valid elsewhere.
        let ch = Dialect::ClickHouse;
        let t = info("analytics");
        let insert = RowChange::Insert {
            values: set(&[("code", text("x")), ("note", EditValue::Default)]),
        };
        let empty_insert = RowChange::Insert { values: vec![] };
        let delete = RowChange::Delete { key: std_key() };
        for c in [update(), insert, empty_insert, delete] {
            build_change(Dialect::Postgres, &t, &c).unwrap();
            assert_eq!(err(ch, &t, &c), ROWS_NOT_EDITABLE, "{c:?}");
        }
        let unknown = RowChange::Update {
            key: std_key(),
            set: set(&[("nope", text("1"))]),
        };
        assert_eq!(err(ch, &t, &unknown), ROWS_NOT_EDITABLE);
        for column in ["note", "data", "nope"] {
            let e = build_cell_value(ch, &t, &std_key(), column).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, ROWS_NOT_EDITABLE)
            );
            let e = build_cell_size(ch, &t, &std_key(), column).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, ROWS_NOT_EDITABLE)
            );
        }
        assert_eq!(
            default_value(ch, &t.columns[1]).unwrap_err().message,
            ROWS_NOT_EDITABLE
        );
    }

    #[test]
    fn render_preview_clickhouse_placeholders() {
        let s = Statement {
            sql: "SELECT * FROM `we\\`ird{p1:String}` WHERE `id` = {p1:UInt64} \
                  AND `name` = {p2:String} AND `b` = {p3:String} AND `x` = {p9:UInt8} \
                  AND `ts` = {p4:DateTime64(3, 'UTC')} AND `e` = {p5:Enum8('}' = 1)} \
                  AND `f` = {p6:Float64} AND c = '{p1:String}' AND d = '\\'{p2:String}' \
                  AND {not a mark} AND {p10:String}"
                .into(),
            params: vec![
                SqlParam::Text("42".into()),
                SqlParam::Text("it's \\ \0".into()),
                SqlParam::Bytes(vec![0x0a, 0xff]),
                SqlParam::Text("2026-01-01 00:00:00.000".into()),
                SqlParam::Text("}".into()),
                SqlParam::Text("1e3".into()),
            ],
        };
        assert_eq!(
            render_preview(Dialect::ClickHouse, &s, true),
            "SELECT * FROM `we\\`ird{p1:String}` WHERE `id` = 42 \
             AND `name` = 'it\\'s \\\\ \\0' AND `b` = unhex('0aff') AND `x` = {p9:UInt8} \
             AND `ts` = '2026-01-01 00:00:00.000' AND `e` = '}' \
             AND `f` = '1e3' AND c = '{p1:String}' AND d = '\\'{p2:String}' \
             AND {not a mark} AND {p10:String}"
        );
        // The flag is ignored: ClickHouse always reads backslash escapes.
        assert_eq!(
            render_preview(Dialect::ClickHouse, &s, false),
            render_preview(Dialect::ClickHouse, &s, true)
        );
        // Another dialect leaves the marks alone.
        assert_eq!(render_preview(Dialect::Postgres, &s, true), s.sql);
    }

    #[test]
    fn render_preview_clickhouse_reads_a_built_page() {
        // A real page statement: every mark replaced, numbers of a numeric type bare,
        // anything else a literal; names copied with their escapes.
        use crate::driver::PageRequest;
        use crate::driver::query::{Filter, FilterCombine, FilterOp, build_page};
        let mut t = info("we`ird");
        t.columns = vec![
            column("id", "UInt32", "UInt32"),
            column("code", "String", "String"),
            column("note", "Nullable(String)", "String"),
            column("ts", "DateTime64(3, 'UTC')", "DateTime64(3, 'UTC')"),
            column("n", "UInt64", "UInt64"),
        ];
        let filters = [
            ("n", FilterOp::Eq, "18446744073709551615"),
            ("note", FilterOp::Eq, "it's \\ ok"),
            ("ts", FilterOp::Gt, "2026-12-08 10:30:00.000"),
            ("note", FilterOp::Contains, "50%_"),
        ]
        .map(|(c, op, v)| Filter {
            column: Some(c.into()),
            op,
            values: vec![v.into()],
        })
        .to_vec();
        let req = PageRequest {
            object: t.object.clone(),
            limit: 10,
            offset: 0,
            sort: None,
            filters,
            combine: FilterCombine::And,
        };
        let page = build_page(Dialect::ClickHouse, &t, &req).unwrap();
        assert_eq!(
            render_preview(Dialect::ClickHouse, &page, true),
            "SELECT * FROM `we\\`ird`.`order` WHERE `n` = 18446744073709551615 \
             AND `note` = 'it\\'s \\\\ ok' AND `ts` > '2026-12-08 10:30:00.000' \
             AND `note` LIKE concat('%', '50\\\\%\\\\_', '%') ORDER BY `id`, `code` \
             LIMIT 10 OFFSET 0"
        );
    }
}
