//! Parameterized statements for the grid: one page of a table (filters, order, limit) and
//! its capped filtered count. Every value typed by the user is a bound parameter; only
//! identifiers (always quoted) and the explicit "Raw SQL" filter are written into the SQL.
//!
//! PostgreSQL binds each value as text and casts it to the column's type without its
//! modifier (`CAST($n::text AS numeric)` for `numeric(12,2)`: a typmod cast would round or
//! truncate the value before comparing), so the server parses it like a literal. MySQL and
//! SQLite bind the text as is (`?`) and convert it with their own comparison rules; SQL
//! Server too (`@P1`, `@P2`… in textual order), the text bound as `nvarchar` and bytes as
//! `varbinary`.
//!
//! Filters are joined by AND (default) or OR ([`FilterCombine`]); with OR each filter is
//! written between its own parentheses, so no condition can bind to its neighbour.
//!
//! LIKE patterns escape with `!` (`ESCAPE '!'`): a backslash literal would depend on
//! MySQL's NO_BACKSLASH_ESCAPES and PostgreSQL's standard_conforming_strings. SQL Server
//! also escapes `[`, which opens a character class in its patterns.

use serde::{Deserialize, Serialize};

use super::dml::RowKey;
use super::meta::{ColumnInfo, TableInfo};
use super::sql::{qualified, quote_ident, quote_literal};
use super::{Dialect, ObjectKind, PageRequest, ResultSet, RowCount, SortDir};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::CellValue;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum SqlParam {
    Text(String),
    Bytes(Vec<u8>),
}

/// SQL with its bound parameters (`$n` on PostgreSQL, `@Pn` on SQL Server, `?` elsewhere,
/// in order).
#[derive(Clone, PartialEq)]
pub struct Statement {
    pub sql: String,
    pub params: Vec<SqlParam>,
}

/// Prints the SQL and the parameter count only: values are user data.
impl std::fmt::Debug for Statement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Statement {{ sql: {:?}, params: <{}> }}",
            self.sql,
            self.params.len()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterOp {
    Eq,
    Neq,
    Lt,
    Gt,
    Lte,
    Gte,
    In,
    NotIn,
    Between,
    NotBetween,
    Like,
    NotLike,
    Ilike,
    Contains,
    NotContains,
    IsNull,
    IsNotNull,
    /// `values[0]` is written as is between parentheses (the user's own SQL).
    Raw,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Filter {
    /// `None` = any column (`Eq`, `Contains`, `NotContains`, `Like` only).
    pub column: Option<String>,
    pub op: FilterOp,
    pub values: Vec<String>,
}

/// How the filters of a page are joined. Absent from older frontends: `And`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FilterCombine {
    #[default]
    And,
    Or,
}

/// `SELECT * FROM t [WHERE …] [ORDER BY …] LIMIT n OFFSET m`. The order is the explicit
/// sort, then the default order (row key, else SQLite's rowid) as a tiebreaker so OFFSET
/// paging stays stable; without a key or rowid, the sort alone (or no ORDER BY). SQL
/// Server: `ORDER BY … OFFSET m ROWS FETCH NEXT n ROWS ONLY`, which needs an ORDER BY
/// (`ORDER BY (SELECT NULL)` without a sort or a key: such a page has no stable order, so
/// paging may repeat or skip rows). A zero limit (`limit` arrives over IPC unchecked) is
/// `SELECT TOP (0) * … [ORDER BY …]` without OFFSET: `FETCH NEXT 0 ROWS` is a server error
/// (10744), and zero rows still return the columns, like `LIMIT 0`.
pub fn build_page(d: Dialect, info: &TableInfo, req: &PageRequest) -> AppResult<Statement> {
    let mut b = Builder::new(d);
    let zero_top = d == Dialect::SqlServer && req.limit == 0;
    let top = if zero_top { "TOP (0) " } else { "" };
    b.sql = format!("SELECT {top}* FROM {}", qualified(d, &info.object));
    b.push_where(info, &req.filters, req.combine)?;
    push_order(&mut b, info, req.sort.as_ref())?;
    b.sql.push_str(&match d {
        Dialect::SqlServer if zero_top => String::new(),
        Dialect::SqlServer => format!(
            " OFFSET {} ROWS FETCH NEXT {} ROWS ONLY",
            req.offset, req.limit
        ),
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {
            format!(" LIMIT {} OFFSET {}", req.limit, req.offset)
        }
    });
    Ok(b.finish())
}

/// ` ORDER BY <sort>, <default order>` as the grid pages: the explicit sort, then the
/// default order (row key, else SQLite's rowid) as a tiebreaker; SQL Server's
/// `(SELECT NULL)` when there is neither; nothing otherwise.
fn push_order(b: &mut Builder, info: &TableInfo, sort: Option<&(String, SortDir)>) -> AppResult<()> {
    let d = b.d;
    let mut order = Vec::new();
    if let Some((col, dir)) = sort {
        known_column(info, col)?;
        let dir = match dir {
            SortDir::Asc => "ASC",
            SortDir::Desc => "DESC",
        };
        order.push(format!("{} {dir}", quote_ident(d, col)));
    }
    let sorted = sort.map(|(c, _)| c.as_str());
    order.extend(
        default_order(d, info)
            .into_iter()
            .filter(|(name, _)| Some(name.as_str()) != sorted)
            .map(|(_, sql)| sql),
    );
    if order.is_empty() && d == Dialect::SqlServer {
        order.push("(SELECT NULL)".into());
    }
    if !order.is_empty() {
        b.sql.push_str(" ORDER BY ");
        b.sql.push_str(&order.join(", "));
    }
    Ok(())
}

/// The file export reads PostgreSQL, MySQL / MariaDB and SQLite only (`Session::stream_rows`).
fn export_dialect(d: Dialect) -> AppResult<()> {
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => Ok(()),
        Dialect::SqlServer => Err(invalid("export is not supported yet on SQL Server")),
    }
}

/// `"c1", "c2", …`: the exported columns in the order given, every one a column of the
/// table, none twice; all of them in definition order when `columns` is empty.
fn select_list(d: Dialect, info: &TableInfo, columns: &[String]) -> AppResult<String> {
    if columns.is_empty() {
        if info.columns.is_empty() {
            return Err(invalid("the table has no column to export"));
        }
        let all: Vec<String> = info.columns.iter().map(|c| quote_ident(d, &c.name)).collect();
        return Ok(all.join(", "));
    }
    let mut list = Vec::with_capacity(columns.len());
    for (i, name) in columns.iter().enumerate() {
        known_column(info, name)?;
        if columns[..i].contains(name) {
            return Err(invalid(format!("column {name} is exported twice")));
        }
        list.push(quote_ident(d, name));
    }
    Ok(list.join(", "))
}

/// What a file export of a table, a filtered grid or a page reads:
/// `SELECT <columns> FROM t [WHERE …] [ORDER BY …] [LIMIT n OFFSET m]`, the statement of
/// [`build_page`] with the chosen columns in their order (empty: every column, in
/// definition order) instead of `*`, the same filters, the same order of rows (sort, then
/// row key or rowid), and a `LIMIT` only for a page (`page` = (limit, offset)). Every
/// value bound, every identifier quoted. `Invalid` for an unknown or repeated column, a
/// filter the page refuses, and SQL Server (no streamed read yet).
pub fn build_export(
    d: Dialect,
    info: &TableInfo,
    columns: &[String],
    filters: &[Filter],
    combine: FilterCombine,
    sort: Option<&(String, SortDir)>,
    page: Option<(u32, u64)>,
) -> AppResult<Statement> {
    export_dialect(d)?;
    let mut b = Builder::new(d);
    b.sql = format!(
        "SELECT {} FROM {}",
        select_list(d, info, columns)?,
        qualified(d, &info.object)
    );
    b.push_where(info, filters, combine)?;
    push_order(&mut b, info, sort)?;
    if let Some((limit, offset)) = page {
        b.sql.push_str(&format!(" LIMIT {limit} OFFSET {offset}"));
    }
    Ok(b.finish())
}

/// Most selected rows one export reads back by key (spec §3: "au plus 1 000 lignes").
pub const MAX_EXPORT_KEYS: usize = 1000;
/// Bound parameters one statement of [`build_rows_by_keys`] holds at most (see
/// [`key_chunks`]): far below PostgreSQL's and MySQL's 65,535 placeholders and SQLite's
/// 32,766 variables.
pub const MAX_KEY_PARAMS: usize = 10_000;
/// Bytes of key values one statement holds at most (see [`key_chunks`]): far below the
/// smallest `max_allowed_packet` a MySQL / MariaDB server ships with (4 MiB).
pub const MAX_KEY_BYTES: usize = 1024 * 1024;

/// About how many bytes a key value takes once bound.
fn key_value_bytes(v: &CellValue) -> usize {
    match v {
        CellValue::BigInt(s)
        | CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s) => s.len(),
        CellValue::Bytes { len, .. } => *len as usize,
        CellValue::LongText { len, .. } => *len as usize,
        CellValue::Null
        | CellValue::Absent
        | CellValue::Bool(_)
        | CellValue::Int(_)
        | CellValue::Float(_) => 8,
    }
}

/// `keys` cut into runs that one statement of [`build_rows_by_keys`] can bind: at most
/// [`MAX_KEY_PARAMS`] values and [`MAX_KEY_BYTES`] of them per run, at least one key each,
/// in the order given.
pub fn key_chunks(keys: &[RowKey]) -> Vec<&[RowKey]> {
    let mut chunks = Vec::new();
    let (mut start, mut params, mut bytes) = (0, 0, 0);
    for (i, key) in keys.iter().enumerate() {
        let (p, n) = (
            key.0.len(),
            key.0.iter().map(|(_, v)| key_value_bytes(v)).sum::<usize>(),
        );
        if i > start && (params + p > MAX_KEY_PARAMS || bytes + n > MAX_KEY_BYTES) {
            chunks.push(&keys[start..i]);
            (start, params, bytes) = (i, 0, 0);
        }
        params += p;
        bytes += n;
    }
    if start < keys.len() {
        chunks.push(&keys[start..]);
    }
    chunks
}

/// A selected row's key as the export reads it back: exactly the row key's columns, each
/// once, with a whole, non-NULL value (the grid sends what it loaded).
fn check_export_key(cols: &[String], key: &RowKey) -> AppResult<()> {
    if let Some((extra, _)) = key.0.iter().find(|(n, _)| !cols.contains(n)) {
        return Err(invalid(format!(
            "{extra} is not part of the row key of the selected rows"
        )));
    }
    for col in cols {
        let mut found = key.0.iter().filter(|(n, _)| n == col);
        let value = match (found.next(), found.next()) {
            (Some((_, v)), None) => v,
            (None, _) => {
                return Err(invalid(format!(
                    "a selected row's key has no value for {col}"
                )));
            }
            (Some(_), Some(_)) => {
                return Err(invalid(format!(
                    "a selected row's key gives {col} twice"
                )));
            }
        };
        let cut = match value {
            CellValue::Null | CellValue::Absent => {
                return Err(invalid(format!(
                    "a selected row has no value for its key column {col}: it cannot be read again"
                )));
            }
            CellValue::LongText { .. } => true,
            CellValue::Bytes { len, hex_preview } => {
                *len > crate::value::BYTES_PREVIEW as u64 || hex_preview.len() as u64 != *len * 2
            }
            _ => false,
        };
        if cut {
            return Err(invalid(format!(
                "the {col} key of a selected row was cut by the grid: it cannot be read again"
            )));
        }
    }
    Ok(())
}

/// What a file export of selected rows reads: `SELECT <columns> FROM t WHERE <keys>
/// ORDER BY <row key>`, the rows found again by their row key with the values the grid
/// loaded, each bound like a row change's key (`dml::key_condition`): `k IN (…)` for a
/// one-column key, `(k1 = … AND k2 = …) OR (…)` otherwise. A key matches one row at most
/// (primary key or unique index on NOT NULL columns); a row deleted or re-keyed since is
/// simply not returned. Cut the keys with [`key_chunks`] first. `Invalid` for a view or a
/// table without row key, no key, more than [`MAX_EXPORT_KEYS`], a key that misses a
/// column or holds a NULL or cut value, and SQL Server.
pub fn build_rows_by_keys(
    d: Dialect,
    info: &TableInfo,
    columns: &[String],
    keys: &[RowKey],
) -> AppResult<Statement> {
    export_dialect(d)?;
    if info.kind == ObjectKind::View {
        return Err(invalid(
            "the rows of a view cannot be read again by key: export the view instead",
        ));
    }
    let cols = match info.row_key.as_deref() {
        Some(cols) if !cols.is_empty() => cols,
        _ => {
            return Err(invalid(
                "the table has no primary key or unique index on NOT NULL columns: its rows cannot be read again by key",
            ));
        }
    };
    if keys.is_empty() {
        return Err(invalid("no row is selected"));
    }
    if keys.len() > MAX_EXPORT_KEYS {
        return Err(invalid(format!(
            "at most {MAX_EXPORT_KEYS} selected rows can be exported"
        )));
    }
    for key in keys {
        check_export_key(cols, key)?;
    }
    let mut b = Builder::new(d);
    b.sql = format!(
        "SELECT {} FROM {} WHERE ",
        select_list(d, info, columns)?,
        qualified(d, &info.object)
    );
    let condition = if let [col] = cols {
        let mut values = Vec::with_capacity(keys.len());
        for key in keys {
            let value = key.0.iter().find(|(n, _)| n == col).map(|(_, v)| v);
            let value = value.ok_or_else(|| invalid(format!("row key is incomplete: {col} is missing")))?;
            values.push(super::dml::key_value(&mut b, info, col, value)?);
        }
        format!("{} IN ({})", quote_ident(d, col), values.join(", "))
    } else {
        let mut any = Vec::with_capacity(keys.len());
        for key in keys {
            any.push(format!("({})", super::dml::key_condition(&mut b, info, key)?));
        }
        any.join(" OR ")
    };
    b.sql.push_str(&condition);
    push_order(&mut b, info, None)?;
    Ok(b.finish())
}

/// The filter bar's read-only SQL preview of a page's WHERE clause (`WHERE …`, or "" for
/// both without filters).
#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WherePreview {
    /// The clause [`build_page`] writes, with its placeholders: the values are never in it.
    pub sql: String,
    /// The same clause with each bound value written as a literal of the dialect
    /// ([`display_literal`]), for reading and copying only: never sent to the database.
    pub display: String,
}

/// Prints the placeholder SQL only: the display text holds user values.
impl std::fmt::Debug for WherePreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "WherePreview {{ sql: {:?}, display: <redacted> }}",
            self.sql
        )
    }
}

/// The WHERE clause [`build_page`] writes for `filters` joined by `combine`, twice: with its
/// placeholders, and with the values written in their place for display. The display text
/// is built by the same code path, each value rendered where its placeholder would go, so
/// no placeholder is ever searched for in the text (a `?` in a raw SQL row or in a value
/// stays as typed). Refused like the page (unknown column, wrong value count, blank raw
/// SQL).
pub fn where_preview(
    d: Dialect,
    info: &TableInfo,
    filters: &[Filter],
    combine: FilterCombine,
) -> AppResult<WherePreview> {
    let mut b = Builder::new(d);
    b.push_where(info, filters, combine)?;
    let mut shown = Builder::new(d);
    shown.display = true;
    shown.push_where(info, filters, combine)?;
    Ok(WherePreview {
        sql: b.sql.trim_start().to_string(),
        display: shown.sql.trim_start().to_string(),
    })
}

/// `p` as a SQL literal of `d`, as the engine would read it (display only, never executed).
/// Text through `sql::quote_literal` with backslash escapes assumed: between single quotes
/// with quotes doubled; backslashes doubled on MySQL, which assumes its default sql_mode
/// (under `NO_BACKSLASH_ESCAPES` a backslash is a plain character and the copied text would
/// hold two); on PostgreSQL an `E''` literal when the text has a backslash (so the reading
/// does not depend on standard_conforming_strings); on SQL Server `N'…'` (a backslash is a
/// plain character). Bytes as `X'…'` (PostgreSQL: the `\x…` bytea text, SQL Server: `0x…`).
pub(super) fn display_literal(d: Dialect, p: &SqlParam) -> String {
    match p {
        SqlParam::Text(s) => quote_literal(d, s, true),
        SqlParam::Bytes(b) => {
            let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
            match d {
                Dialect::Postgres => format!("E'\\\\x{hex}'"),
                Dialect::MySql | Dialect::Sqlite => format!("X'{hex}'"),
                Dialect::SqlServer => format!("0x{hex}"),
            }
        }
    }
}

/// `SELECT COUNT(*) FROM (SELECT 1 FROM t WHERE … LIMIT cap) AS t`: counts at most `cap`
/// rows (see [`read_count`]), the filters joined like the page's. SQL Server:
/// `SELECT COUNT_BIG(*) FROM (SELECT TOP (cap) 1 AS x FROM t WHERE …) AS t`.
pub fn build_filtered_count(
    d: Dialect,
    info: &TableInfo,
    filters: &[Filter],
    combine: FilterCombine,
    cap: u64,
) -> AppResult<Statement> {
    let mut b = Builder::new(d);
    let table = qualified(d, &info.object);
    b.sql = match d {
        Dialect::SqlServer => {
            format!("SELECT COUNT_BIG(*) FROM (SELECT TOP ({cap}) 1 AS x FROM {table}")
        }
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {
            format!("SELECT COUNT(*) FROM (SELECT 1 FROM {table}")
        }
    };
    b.push_where(info, filters, combine)?;
    b.sql.push_str(&match d {
        Dialect::SqlServer => ") AS t".to_string(),
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => format!(" LIMIT {cap}) AS t"),
    });
    Ok(b.finish())
}

/// The result of a [`build_filtered_count`] statement: `Exact(n)` below `cap`, else
/// `Estimate(cap - 1)` (shown as "at least").
pub fn read_count(rs: &ResultSet, cap: u64) -> AppResult<RowCount> {
    let n = match rs.rows.first().and_then(|r| r.first()) {
        Some(CellValue::Int(n)) => (*n).max(0) as u64,
        Some(CellValue::BigInt(s) | CellValue::Decimal(s)) => s.parse().unwrap_or(u64::MAX),
        _ => return Err(AppError::new(ErrorKind::Query, "count returned no value")),
    };
    Ok(if n >= cap {
        RowCount::Estimate(cap.saturating_sub(1))
    } else {
        RowCount::Exact(n)
    })
}

fn invalid(msg: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, msg)
}

fn known_column(info: &TableInfo, name: &str) -> AppResult<()> {
    match info.column(name) {
        Some(_) => Ok(()),
        None => Err(invalid(format!("unknown column {name}"))),
    }
}

/// The default order as (column name, SQL) pairs: the row key, else SQLite's rowid.
fn default_order(d: Dialect, info: &TableInfo) -> Vec<(String, String)> {
    if let Some(key) = info.row_key.as_ref().filter(|k| !k.is_empty()) {
        return key.iter().map(|c| (c.clone(), quote_ident(d, c))).collect();
    }
    if d == Dialect::Sqlite && info.has_rowid {
        // A real column may shadow one of the rowid's names.
        return ["rowid", "_rowid_", "oid"]
            .into_iter()
            .find(|alias| {
                !info
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case(alias))
            })
            .map(|a| vec![(a.to_string(), a.to_string())])
            .unwrap_or_default();
    }
    Vec::new()
}

/// Binary column types by name (MySQL/MariaDB, SQLite, plain PostgreSQL `bytea`, SQL
/// Server binary, `rowversion` and CLR types): what the drivers use to set
/// `ColumnInfo::binary` (PostgreSQL also resolves domains).
pub(super) fn is_binary(d: Dialect, type_name: &str) -> bool {
    let t = type_name.trim().to_ascii_lowercase();
    match d {
        Dialect::Postgres => t == "bytea",
        Dialect::MySql => {
            matches!(
                base_name(&t),
                "binary"
                    | "varbinary"
                    | "tinyblob"
                    | "blob"
                    | "mediumblob"
                    | "longblob"
                    | "bit"
                    | "geometry"
                    | "point"
                    | "linestring"
                    | "polygon"
                    | "multipoint"
                    | "multilinestring"
                    | "multipolygon"
                    | "geometrycollection"
                    | "geomcollection"
            )
        }
        // SQLite: a declared type containing BLOB has BLOB affinity.
        Dialect::Sqlite => t.contains("blob"),
        Dialect::SqlServer => matches!(
            base_name(&t),
            "binary"
                | "varbinary"
                | "image"
                | "timestamp"
                | "rowversion"
                | "geography"
                | "geometry"
                | "hierarchyid"
        ),
    }
}

/// A lowercased type name without its modifier (`varbinary(max)` → `varbinary`).
fn base_name(lower: &str) -> &str {
    lower.split(['(', ' ']).next().unwrap_or("")
}

/// SQL Server date and time types, read as text in the form the grid shows
/// (`CONVERT(…, 121)`, ISO with fractions) rather than the server's default
/// `mon dd yyyy hh:miAM`.
fn sql_server_temporal(base_type: &str) -> bool {
    let t = base_type.trim().to_ascii_lowercase();
    matches!(
        base_name(&t),
        "date" | "time" | "datetime" | "datetime2" | "smalldatetime" | "datetimeoffset"
    )
}

/// Accumulates SQL and its parameters, binding values in textual order (also used by
/// `dml`).
pub(super) struct Builder {
    pub(super) d: Dialect,
    pub(super) sql: String,
    params: Vec<SqlParam>,
    /// Writes each value as a literal ([`display_literal`]) instead of its placeholder: a
    /// preview's text, never executed.
    display: bool,
}

impl Builder {
    pub(super) fn new(d: Dialect) -> Self {
        Builder {
            d,
            sql: String::new(),
            params: Vec::new(),
            display: false,
        }
    }

    pub(super) fn finish(self) -> Statement {
        Statement {
            sql: self.sql,
            params: self.params,
        }
    }

    /// Binds `p` and returns its placeholder (`$n` / `@Pn` / `?`), or its literal in display
    /// mode.
    fn push(&mut self, p: SqlParam) -> String {
        if self.display {
            let lit = display_literal(self.d, &p);
            self.params.push(p);
            return lit;
        }
        self.params.push(p);
        match self.d {
            Dialect::Postgres => format!("${}", self.params.len()),
            Dialect::SqlServer => format!("@P{}", self.params.len()),
            Dialect::MySql | Dialect::Sqlite => "?".into(),
        }
    }

    fn bind(&mut self, v: &str) -> String {
        self.push(SqlParam::Text(v.to_string()))
    }

    /// Bytes, bound natively (the column's type decides, no cast).
    pub(super) fn bytes(&mut self, b: Vec<u8>) -> String {
        self.push(SqlParam::Bytes(b))
    }

    /// A value compared with (or written to) a column whose type without modifier is
    /// `base_type`.
    pub(super) fn typed(&mut self, v: &str, base_type: &str) -> String {
        if self.display && self.d == Dialect::Postgres {
            let lit = self.bind(v);
            return pg_display_typed(v, base_type, lit);
        }
        let p = self.bind(v);
        match self.d {
            Dialect::Postgres => format!("CAST({p}::text AS {base_type})"),
            Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => p,
        }
    }

    /// A value a range filter (`<`, `>`, `<=`, `>=`, BETWEEN) compares `column` with:
    /// [`Self::typed`], except on a SQLite column without type affinity, which compares what
    /// it stores as is (an integer is never below the text `'42'`): a plain number goes
    /// through NUMERIC there, and the column's values get NUMERIC affinity too (#44).
    fn compared(&mut self, v: &str, column: &ColumnInfo) -> String {
        if self.d == Dialect::Sqlite
            && sqlite_without_affinity(&column.type_name)
            && is_plain_number(v)
        {
            let p = self.bind(v);
            return format!("CAST({p} AS NUMERIC)");
        }
        self.typed(v, &column.base_type)
    }

    /// Whether `=`, `<>`, IN and NOT IN on `column` go through [`Self::loose_equality`].
    fn loose_column(&self, column: &ColumnInfo) -> bool {
        match self.d {
            Dialect::Sqlite => sqlite_without_affinity(&column.type_name),
            Dialect::MySql => mysql_single_float(&column.base_type),
            Dialect::Postgres | Dialect::SqlServer => false,
        }
    }

    /// `column [NOT] IN values` where bound text never equals what the column holds (#44):
    /// - SQLite without type affinity: each plain number twice, as text and through NUMERIC,
    ///   in one IN list. The list has no affinity, so a stored `42` and a stored `'42'` both
    ///   match exactly; the column's index is still used and the list has no depth limit.
    /// - MySQL / MariaDB FLOAT: the server shows (and the grid loads) a FLOAT rounded, often
    ///   to 6 significant digits (`123456.789` reads `123457`), and no double equals it. A
    ///   number matches the values that read as it ([`float_display_range`]): a BETWEEN that
    ///   works on any server version and keeps the index. Other text compares as before.
    fn loose_equality(
        &mut self,
        q: &str,
        column: &ColumnInfo,
        values: &[String],
        not: bool,
    ) -> String {
        let not_kw = if not { "NOT " } else { "" };
        if self.d == Dialect::Sqlite {
            let mut list = Vec::with_capacity(values.len() * 2);
            for v in values {
                list.push(self.bind(v));
                if is_plain_number(v) {
                    let p = self.bind(v);
                    list.push(format!("CAST({p} AS NUMERIC)"));
                }
            }
            return format!("{q} {not_kw}IN ({})", list.join(", "));
        }
        let mut any = Vec::with_capacity(values.len());
        for v in values {
            any.push(match float_display_range(v) {
                Some((lo, hi)) => {
                    let (lo, hi) = (self.bind(&lo), self.bind(&hi));
                    format!("{q} BETWEEN {lo} AND {hi}")
                }
                None => format!("{q} = {}", self.typed(v, &column.base_type)),
            });
        }
        match any.as_slice() {
            [one] if !not => one.clone(),
            _ => format!("{not_kw}({})", any.join(" OR ")),
        }
    }

    /// A pattern (LIKE right-hand side).
    fn text(&mut self, v: &str) -> String {
        let p = self.bind(v);
        match self.d {
            Dialect::Postgres => format!("{p}::text"),
            Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => p,
        }
    }

    /// `%value%` with the value's own `!`, `%` and `_` escaped (`ESCAPE '!'`), and `[` on
    /// SQL Server (a character class there).
    fn contains_pattern(&mut self, v: &str) -> String {
        let mut escaped = v.replace('!', "!!").replace('%', "!%").replace('_', "!_");
        if self.d == Dialect::SqlServer {
            escaped = escaped.replace('[', "![");
        }
        if self.display {
            // Read as the one pattern the concatenation gives.
            return self.push(SqlParam::Text(format!("%{escaped}%")));
        }
        let p = self.text(&escaped);
        match self.d {
            Dialect::MySql => format!("CONCAT('%', {p}, '%')"),
            Dialect::Postgres | Dialect::Sqlite => format!("'%' || {p} || '%'"),
            Dialect::SqlServer => format!("N'%' + {p} + N'%'"),
        }
    }

    fn escape_clause(&self) -> &'static str {
        " ESCAPE '!'"
    }

    /// A column of type `base_type` as text (any-column search, and LIKE on PostgreSQL
    /// where non-text types have no LIKE operator). Only SQL Server looks at the type:
    /// dates and times in the grid's form (`CONVERT(nvarchar(max), c, 121)`).
    fn as_text(&self, quoted: &str, base_type: &str) -> String {
        let ty = match self.d {
            Dialect::SqlServer if sql_server_temporal(base_type) => {
                return format!("CONVERT(nvarchar(max), {quoted}, 121)");
            }
            Dialect::SqlServer => "nvarchar(max)",
            Dialect::Postgres => "text",
            Dialect::MySql => "CHAR",
            Dialect::Sqlite => "TEXT",
        };
        format!("CAST({quoted} AS {ty})")
    }

    /// ` WHERE c1 AND c2…`, or ` WHERE (c1) OR (c2)…`: under OR every condition has its
    /// own parentheses (a raw SQL condition keeps its own as well).
    fn push_where(
        &mut self,
        info: &TableInfo,
        filters: &[Filter],
        combine: FilterCombine,
    ) -> AppResult<()> {
        let mut conds = Vec::with_capacity(filters.len());
        for f in filters {
            let c = self.condition(info, f)?;
            conds.push(match combine {
                FilterCombine::And => c,
                FilterCombine::Or => format!("({c})"),
            });
        }
        if !conds.is_empty() {
            self.sql.push_str(" WHERE ");
            self.sql.push_str(&conds.join(match combine {
                FilterCombine::And => " AND ",
                FilterCombine::Or => " OR ",
            }));
        }
        Ok(())
    }

    fn condition(&mut self, info: &TableInfo, f: &Filter) -> AppResult<String> {
        if f.op == FilterOp::Raw {
            return match f.values.as_slice() {
                // Own lines: a trailing `--` comment cannot swallow the parenthesis.
                [sql] if !sql.trim().is_empty() => Ok(format!("(\n{sql}\n)")),
                _ => Err(invalid("filter on raw SQL: expected 1 value(s)")),
            };
        }
        match &f.column {
            Some(col) => self.column_condition(info, col, f),
            None => self.any_column_condition(info, f),
        }
    }

    fn column_condition(&mut self, info: &TableInfo, col: &str, f: &Filter) -> AppResult<String> {
        let column = info
            .column(col)
            .ok_or_else(|| invalid(format!("unknown column {col}")))?;
        check_values(col, f)?;
        let ty = column.base_type.as_str();
        let q = quote_ident(self.d, col);
        let v = &f.values;
        use FilterOp::*;
        Ok(match f.op {
            Eq | Neq | In | NotIn if self.loose_column(column) => {
                let values = if matches!(f.op, Eq | Neq) {
                    &v[..1]
                } else {
                    &v[..]
                };
                self.loose_equality(&q, column, values, matches!(f.op, Neq | NotIn))
            }
            Eq | Neq | Lt | Gt | Lte | Gte => {
                let op = match f.op {
                    Eq => "=",
                    Neq => "<>",
                    Lt => "<",
                    Gt => ">",
                    Lte => "<=",
                    _ => ">=",
                };
                format!("{q} {op} {}", self.compared(&v[0], column))
            }
            In | NotIn => {
                let list: Vec<String> = v.iter().map(|x| self.typed(x, ty)).collect();
                let not = if f.op == NotIn { "NOT " } else { "" };
                format!("{q} {not}IN ({})", list.join(", "))
            }
            Between | NotBetween => {
                let (lo, hi) = (self.compared(&v[0], column), self.compared(&v[1], column));
                let not = if f.op == NotBetween { "NOT " } else { "" };
                format!("{q} {not}BETWEEN {lo} AND {hi}")
            }
            Like | NotLike | Ilike => {
                let lhs = self.pattern_lhs(&q, ty);
                let pat = self.text(&v[0]);
                match (f.op, self.d) {
                    (NotLike, _) => format!("{lhs} NOT LIKE {pat}"),
                    (Ilike, Dialect::Postgres) => format!("{lhs} ILIKE {pat}"),
                    // LIKE under a `_bin` (or binary) collation compares case-sensitively:
                    // both sides lowered. SQLite's LIKE already folds ASCII case.
                    (Ilike, Dialect::MySql) => format!("LOWER({lhs}) LIKE LOWER({pat})"),
                    _ => format!("{lhs} LIKE {pat}"),
                }
            }
            Contains | NotContains => {
                let op = if f.op == NotContains {
                    "NOT LIKE"
                } else {
                    "LIKE"
                };
                let lhs = self.pattern_lhs(&q, ty);
                let pat = self.contains_pattern(&v[0]);
                format!("{lhs} {op} {pat}{}", self.escape_clause())
            }
            IsNull => format!("{q} IS NULL"),
            IsNotNull => format!("{q} IS NOT NULL"),
            Raw => unreachable!("handled by condition"),
        })
    }

    /// LIKE's left-hand side: PostgreSQL has no LIKE on non-text types; SQL Server would
    /// match dates against its default `mon dd yyyy` text, not the one the grid shows.
    fn pattern_lhs(&self, quoted: &str, base_type: &str) -> String {
        match self.d {
            Dialect::Postgres => self.as_text(quoted, base_type),
            Dialect::SqlServer if sql_server_temporal(base_type) => self.as_text(quoted, base_type),
            Dialect::MySql | Dialect::Sqlite | Dialect::SqlServer => quoted.to_string(),
        }
    }

    /// `(CAST(c1 AS text) <op> … OR …)` over the columns that hold no bytes
    /// ([`holds_bytes`]); `NotContains` is joined by AND and lets NULL cells through (a NULL
    /// contains nothing).
    fn any_column_condition(&mut self, info: &TableInfo, f: &Filter) -> AppResult<String> {
        use FilterOp::*;
        if !matches!(f.op, Eq | Contains | NotContains | Like) {
            return Err(invalid(format!(
                "filter on all columns: {:?} needs a column",
                f.op
            )));
        }
        if f.values.len() != 1 {
            return Err(invalid("filter on all columns: expected 1 value(s)"));
        }
        let v = &f.values[0];
        let mut parts = Vec::new();
        let d = self.d;
        for c in info.columns.iter().filter(|c| !holds_bytes(d, c)) {
            let q = quote_ident(self.d, &c.name);
            let lhs = self.as_text(&q, &c.base_type);
            parts.push(match f.op {
                Eq => format!("{lhs} = {}", self.text(v)),
                Like => format!("{lhs} LIKE {}", self.text(v)),
                Contains => {
                    let pat = self.contains_pattern(v);
                    format!("{lhs} LIKE {pat}{}", self.escape_clause())
                }
                _ => {
                    let pat = self.contains_pattern(v);
                    format!(
                        "({q} IS NULL OR {lhs} NOT LIKE {pat}{})",
                        self.escape_clause()
                    )
                }
            });
        }
        let (join, empty) = if f.op == NotContains {
            (" AND ", "1 = 1")
        } else {
            (" OR ", "1 = 0")
        };
        if parts.is_empty() {
            return Ok(format!("({empty})"));
        }
        Ok(format!("({})", parts.join(join)))
    }
}

/// A binary column, or a PostgreSQL array of `bytea` (its text form is escaped hex, not
/// text to search). An array of a domain over `bytea` keeps the domain's name in
/// `base_type` and is not recognised.
fn holds_bytes(d: Dialect, c: &ColumnInfo) -> bool {
    c.binary
        || (d == Dialect::Postgres
            && c.base_type
                .strip_suffix("[]")
                .is_some_and(|elem| elem.trim_end_matches("[]") == "bytea"))
}

/// How the preview shows `v` compared with a PostgreSQL column of type `base_type`, `lit`
/// being its text literal: as one would write it by hand rather than the page's
/// `CAST($n::text AS type)`. Text types: the literal; integer types: the bare number when `v`
/// is an integer within the type's range (else the cast that runs fails, and the preview
/// shows the typed literal); numeric: the bare number when `v` is one; booleans: TRUE /
/// FALSE; anything else, floats included (a bare 0.1 is a numeric): `'lit'::type`. The page
/// itself still binds text and casts it.
fn pg_display_typed(v: &str, base_type: &str, lit: String) -> String {
    let t = base_type.trim().to_ascii_lowercase();
    match t.as_str() {
        "text" | "varchar" | "character varying" | "bpchar" | "char" | "character" | "name"
        | "citext" => lit,
        // Bare only where the cast that runs accepts it: an integer within the type's range.
        "smallint" | "int2" if is_plain_integer(v) && v.parse::<i16>().is_ok() => v.to_string(),
        "integer" | "int4" if is_plain_integer(v) && v.parse::<i32>().is_ok() => v.to_string(),
        "bigint" | "int8" if is_plain_integer(v) && v.parse::<i64>().is_ok() => v.to_string(),
        "numeric" | "decimal" if is_plain_number(v) => v.to_string(),
        "boolean" | "bool" if v.eq_ignore_ascii_case("true") => "TRUE".into(),
        "boolean" | "bool" if v.eq_ignore_ascii_case("false") => "FALSE".into(),
        _ => format!("{lit}::{base_type}"),
    }
}

/// A SQLite declared type that gives its column no type affinity (BLOB affinity): none at
/// all, or one holding `BLOB` and none of the words that come first in SQLite's rules.
fn sqlite_without_affinity(type_name: &str) -> bool {
    let t = type_name.to_ascii_uppercase();
    let other = ["INT", "CHAR", "CLOB", "TEXT"]
        .iter()
        .any(|w| t.contains(w));
    !other && (t.trim().is_empty() || t.contains("BLOB"))
}

/// A MySQL / MariaDB `FLOAT` column (single precision; `FLOAT(p)` above 24 is a DOUBLE and
/// is shown so), signed or not.
fn mysql_single_float(base_type: &str) -> bool {
    let t = base_type.trim_start().to_ascii_lowercase();
    t == "float" || t.starts_with("float(") || t.starts_with("float ")
}

/// The bounds (decimal text) of the values a MySQL / MariaDB FLOAT shown as `v` may hold,
/// for an equality filter (#44): `v` read with at least 6 significant digits (MySQL rounds
/// a FLOAT to 6 when it shows one; a longer `v` keeps its own), ± half a unit of its last
/// digit. `123457` → 123456.5 … 123457.5; `1.1` → 1.099995 … 1.100005. Exact decimal
/// arithmetic, so the bounds read as written. None when `v` is not a number.
fn float_display_range(v: &str) -> Option<(String, String)> {
    let t = v.trim();
    let (neg, t) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (mant, exp) = match t.find(['e', 'E']) {
        Some(i) => (&t[..i], t[i + 1..].parse::<i32>().ok()?),
        None => (t, 0),
    };
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let digit = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if int.len() + frac.len() == 0 || !digit(int) || !digit(frac) {
        return None;
    }
    let digits = format!("{int}{frac}");
    let Some(first) = digits.find(|c: char| c != '0') else {
        return Some(("0".into(), "0".into()));
    };
    let shown = digits.len() - first;
    let sig = shown.max(6);
    if sig > 30 {
        return None;
    }
    let mut n: u128 = digits[first..].parse().ok()?;
    for _ in shown..sig {
        n *= 10;
    }
    // 10·n ± 5, in units of 10^k: the exponent of the first significant digit is
    // `int.len() - 1 - first + exp`, the last of `sig` digits sits `sig - 1` below it.
    let k = int.len() as i32 - 1 - first as i32 + exp - sig as i32;
    let (lo, hi) = (decimal_text(10 * n - 5, k), decimal_text(10 * n + 5, k));
    Some(if neg {
        (format!("-{hi}"), format!("-{lo}"))
    } else {
        (lo, hi)
    })
}

/// `m · 10^k` as plain decimal text (`m` ends with 5: no trailing zero to drop).
fn decimal_text(m: u128, k: i32) -> String {
    let s = m.to_string();
    if k >= 0 {
        return format!("{s}{}", "0".repeat(k as usize));
    }
    let point = s.len() as i32 + k;
    if point > 0 {
        let (a, b) = s.split_at(point as usize);
        format!("{a}.{b}")
    } else {
        format!("0.{}{s}", "0".repeat((-point) as usize))
    }
}

/// `^-?\d+$` (`parse` alone would also take a leading `+`).
fn is_plain_integer(v: &str) -> bool {
    let v = v.strip_prefix('-').unwrap_or(v);
    !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
}

/// `^-?\d+(\.\d+)?$`
fn is_plain_number(v: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let v = v.strip_prefix('-').unwrap_or(v);
    match v.split_once('.') {
        Some((int, frac)) => digits(int) && digits(frac),
        None => digits(v),
    }
}

fn check_values(col: &str, f: &Filter) -> AppResult<()> {
    use FilterOp::*;
    let n = f.values.len();
    let (ok, want) = match f.op {
        IsNull | IsNotNull => (n == 0, "0"),
        Between | NotBetween => (n == 2, "2"),
        In | NotIn => (n >= 1, "at least 1"),
        _ => (n == 1, "1"),
    };
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "filter on {col}: expected {want} value(s)"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ObjectKind, ObjectRef};

    /// `base_type` = `type_name` without its modifier, like PostgreSQL's
    /// `format_type(atttypid, -1)` for these simple types.
    fn column(name: &str, type_name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: type_name.into(),
            base_type: type_name.split('(').next().unwrap_or("").to_string(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: is_binary(Dialect::Postgres, type_name)
                || is_binary(Dialect::MySql, type_name)
                || is_binary(Dialect::Sqlite, type_name),
            comment: None,
        }
    }

    fn info_with(schema: &str, columns: Vec<ColumnInfo>) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some(schema.into()),
                name: "order".into(),
            },
            kind: ObjectKind::Table,
            columns,
            primary_key: vec!["id".into()],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
        }
    }

    /// `public.order (id integer, amount numeric(12,2), note text, data bytea)`.
    fn pg_info() -> TableInfo {
        info_with(
            "public",
            vec![
                column("id", "integer"),
                column("amount", "numeric(12,2)"),
                column("note", "text"),
                column("data", "bytea"),
            ],
        )
    }

    fn my_info() -> TableInfo {
        info_with(
            "shop",
            vec![
                column("id", "int"),
                column("note", "text"),
                column("data", "varbinary(16)"),
            ],
        )
    }

    fn f(col: &str, op: FilterOp, values: &[&str]) -> Filter {
        Filter {
            column: Some(col.into()),
            op,
            values: values.iter().map(|v| v.to_string()).collect(),
        }
    }

    fn any(op: FilterOp, v: &str) -> Filter {
        Filter {
            column: None,
            op,
            values: vec![v.into()],
        }
    }

    fn req_with(filters: Vec<Filter>) -> PageRequest {
        PageRequest {
            object: ObjectRef {
                schema: Some("public".into()),
                name: "order".into(),
            },
            limit: 300,
            offset: 0,
            sort: None,
            filters,
            combine: FilterCombine::And,
        }
    }

    fn texts(v: &[&str]) -> Vec<SqlParam> {
        v.iter().map(|s| SqlParam::Text(s.to_string())).collect()
    }

    #[test]
    fn eq_filter_casts_on_postgres() {
        let info = pg_info();
        let s = build_page(
            Dialect::Postgres,
            &info,
            &req_with(vec![f("amount", FilterOp::Eq, &["10.5"])]),
        )
        .unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT * FROM "public"."order" WHERE "amount" = CAST($1::text AS numeric) ORDER BY "id" LIMIT 300 OFFSET 0"#
        );
        assert_eq!(s.params, vec![SqlParam::Text("10.5".into())]);
    }

    #[test]
    fn mysql_and_sqlite_bind_text_as_is() {
        let req = req_with(vec![
            f("id", FilterOp::Gte, &["2"]),
            f("note", FilterOp::Neq, &["x"]),
        ]);
        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM `shop`.`order` WHERE `id` >= ? AND `note` <> ? ORDER BY `id` LIMIT 300 OFFSET 0"
        );
        assert_eq!(s.params, texts(&["2", "x"]));
        let s = build_page(Dialect::Sqlite, &info_with("main", my_info().columns), &req).unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT * FROM "main"."order" WHERE "id" >= ? AND "note" <> ? ORDER BY "id" LIMIT 300 OFFSET 0"#
        );
    }

    #[test]
    fn values_that_bound_text_never_equals_are_matched_loosely() {
        // #44: a SQLite column without type affinity (no declared type, or BLOB) compares
        // what it stores as is. Equality: each plain number as text and through NUMERIC in
        // one IN list (no affinity there: a stored 42 or '42' matches, the index is used).
        // Ranges: through NUMERIC. Text stays text, and so do columns with an affinity.
        let sqlite = info_with(
            "main",
            vec![
                column("id", "INTEGER"),
                column("loose", ""),
                column("blobby", "BLOB"),
                column("note", "TEXT"),
            ],
        );
        let req = req_with(vec![
            f("loose", FilterOp::Eq, &["42"]),
            f("blobby", FilterOp::In, &["-1.5", "x"]),
            f("loose", FilterOp::Between, &["1", "9"]),
            f("loose", FilterOp::Neq, &["abc"]),
            f("note", FilterOp::Eq, &["7"]),
            f("id", FilterOp::Eq, &["7"]),
        ]);
        let s = build_page(Dialect::Sqlite, &sqlite, &req).unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT * FROM "main"."order" WHERE "loose" IN (?, CAST(? AS NUMERIC)) AND "blobby" IN (?, CAST(? AS NUMERIC), ?) AND "loose" BETWEEN CAST(? AS NUMERIC) AND CAST(? AS NUMERIC) AND "loose" NOT IN (?) AND "note" = ? AND "id" = ? ORDER BY "id" LIMIT 300 OFFSET 0"#
        );
        assert_eq!(
            s.params,
            texts(&["42", "42", "-1.5", "-1.5", "x", "1", "9", "abc", "7", "7"])
        );
        let s = build_page(
            Dialect::Sqlite,
            &sqlite,
            &req_with(vec![f("loose", FilterOp::NotIn, &["1", "2"])]),
        )
        .unwrap();
        assert!(
            s.sql
                .contains(r#"WHERE "loose" NOT IN (?, CAST(? AS NUMERIC), ?, CAST(? AS NUMERIC))"#),
            "{}",
            s.sql
        );

        // MySQL / MariaDB FLOAT (single precision): the server shows it rounded, so equality
        // matches the values that read as the number; ranges and DOUBLE stay as they were.
        let my = info_with(
            "shop",
            vec![
                column("id", "int"),
                column("f", "float"),
                column("fu", "float unsigned"),
                column("d", "double"),
            ],
        );
        let req = req_with(vec![
            f("f", FilterOp::Eq, &["123457"]),
            f("fu", FilterOp::Lt, &["2"]),
            f("d", FilterOp::Eq, &["1.1"]),
            f("f", FilterOp::NotIn, &["1.1", "x"]),
        ]);
        let s = build_page(Dialect::MySql, &my, &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM `shop`.`order` WHERE `f` BETWEEN ? AND ? AND `fu` < ? AND `d` = ? AND NOT (`f` BETWEEN ? AND ? OR `f` = ?) ORDER BY `id` LIMIT 300 OFFSET 0"
        );
        assert_eq!(
            s.params,
            texts(&[
                "123456.5", "123457.5", "2", "1.1", "1.099995", "1.100005", "x"
            ])
        );

        // The preview shows the same conditions with the values in place.
        let shown = where_preview(
            Dialect::Sqlite,
            &sqlite,
            &[f("loose", FilterOp::Eq, &["42"])],
            FilterCombine::And,
        )
        .unwrap()
        .display;
        assert!(
            shown.contains(r#""loose" IN ('42', CAST('42' AS NUMERIC))"#),
            "{shown}"
        );
    }

    #[test]
    fn float_display_range_reads_at_least_six_digits() {
        let r = |v: &str| float_display_range(v).map(|(lo, hi)| format!("{lo}..{hi}"));
        assert_eq!(r("123457").as_deref(), Some("123456.5..123457.5"));
        assert_eq!(r("1.1").as_deref(), Some("1.099995..1.100005"));
        assert_eq!(r("123456.789").as_deref(), Some("123456.7885..123456.7895"));
        assert_eq!(r("-2.5").as_deref(), Some("-2.500005..-2.499995"));
        assert_eq!(r("0.5").as_deref(), Some("0.4999995..0.5000005"));
        assert_eq!(
            r("1e-7").as_deref(),
            Some("0.0000000999995..0.0000001000005")
        );
        assert_eq!(r("1.5e+3").as_deref(), Some("1499.995..1500.005"));
        assert_eq!(r("1000000").as_deref(), Some("999999.5..1000000.5"));
        assert_eq!(r("0").as_deref(), Some("0..0"));
        for not_a_number in ["", "x", "1.2.3", "1e", "--1", "nan", "inf"] {
            assert_eq!(r(not_a_number), None, "{not_a_number}");
        }
    }

    #[test]
    fn contains_escapes_wildcards() {
        let req = req_with(vec![f("note", FilterOp::Contains, &["50%"])]);
        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM `shop`.`order` WHERE `note` LIKE CONCAT('%', ?, '%') ESCAPE '!' ORDER BY `id` LIMIT 300 OFFSET 0"
        );
        assert_eq!(s.params, texts(&["50!%"]));

        let req = req_with(vec![f("note", FilterOp::NotContains, &["a_b\\c!"])]);
        let s = build_page(Dialect::Postgres, &pg_info(), &req).unwrap();
        assert!(
            s.sql.contains(
                r#"WHERE CAST("note" AS text) NOT LIKE '%' || $1::text || '%' ESCAPE '!' ORDER"#
            ),
            "{}",
            s.sql
        );
        // `!` is the escape character: backslashes are plain data.
        assert_eq!(s.params, texts(&["a!_b\\c!!"]));

        // Like keeps the user's pattern as is; Ilike is plain LIKE on SQLite (ASCII case
        // folding) and LOWER() on both sides on MySQL, where a `_bin` collation's LIKE
        // compares case-sensitively.
        let req = req_with(vec![
            f("note", FilterOp::Like, &["a%"]),
            f("note", FilterOp::Ilike, &["B_"]),
        ]);
        let s = build_page(Dialect::Sqlite, &info_with("main", my_info().columns), &req).unwrap();
        assert!(
            s.sql
                .contains(r#"WHERE "note" LIKE ? AND "note" LIKE ? ORDER"#),
            "{}",
            s.sql
        );
        assert_eq!(s.params, texts(&["a%", "B_"]));
        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert!(
            s.sql
                .contains("WHERE `note` LIKE ? AND LOWER(`note`) LIKE LOWER(?) ORDER"),
            "{}",
            s.sql
        );
        assert_eq!(s.params, texts(&["a%", "B_"]));
        let shown = where_preview(Dialect::MySql, &my_info(), &req.filters, FilterCombine::And)
            .unwrap()
            .display;
        assert_eq!(shown, "WHERE `note` LIKE 'a%' AND LOWER(`note`) LIKE LOWER('B_')");
        let s = build_page(Dialect::Postgres, &pg_info(), &req).unwrap();
        assert!(
            s.sql.contains(
                r#"WHERE CAST("note" AS text) LIKE $1::text AND CAST("note" AS text) ILIKE $2::text ORDER"#
            ),
            "{}",
            s.sql
        );
    }

    #[test]
    fn in_between_null_and_raw() {
        let req = req_with(vec![
            f("id", FilterOp::In, &["1", "2", "3"]),
            f("amount", FilterOp::NotBetween, &["1", "9.5"]),
            f("note", FilterOp::IsNull, &[]),
            f("note", FilterOp::IsNotNull, &[]),
            Filter {
                column: Some("ignored".into()),
                op: FilterOp::Raw,
                values: vec!["id % 2 = 0 OR note = 'x' -- trailing comment".into()],
            },
            f("id", FilterOp::NotIn, &["7"]),
        ]);
        let s = build_page(Dialect::Postgres, &pg_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM \"public\".\"order\" WHERE \
             \"id\" IN (CAST($1::text AS integer), CAST($2::text AS integer), CAST($3::text AS integer)) \
             AND \"amount\" NOT BETWEEN CAST($4::text AS numeric) AND CAST($5::text AS numeric) \
             AND \"note\" IS NULL AND \"note\" IS NOT NULL \
             AND (\nid % 2 = 0 OR note = 'x' -- trailing comment\n) \
             AND \"id\" NOT IN (CAST($6::text AS integer)) \
             ORDER BY \"id\" LIMIT 300 OFFSET 0"
        );
        assert_eq!(s.params, texts(&["1", "2", "3", "1", "9.5", "7"]));

        let req = req_with(vec![
            f("id", FilterOp::Between, &["1", "5"]),
            f("id", FilterOp::In, &["1", "2", "3"]),
        ]);
        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert!(
            s.sql
                .contains("WHERE `id` BETWEEN ? AND ? AND `id` IN (?, ?, ?) ORDER"),
            "{}",
            s.sql
        );
        assert_eq!(s.params.len(), 5);
    }

    #[test]
    fn any_column_contains_skips_binary_columns() {
        let req = req_with(vec![any(FilterOp::Contains, "x")]);
        let s = build_page(Dialect::Postgres, &pg_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM \"public\".\"order\" WHERE (\
             CAST(\"id\" AS text) LIKE '%' || $1::text || '%' ESCAPE '!' \
             OR CAST(\"amount\" AS text) LIKE '%' || $2::text || '%' ESCAPE '!' \
             OR CAST(\"note\" AS text) LIKE '%' || $3::text || '%' ESCAPE '!') \
             ORDER BY \"id\" LIMIT 300 OFFSET 0"
        );
        assert_eq!(s.params, texts(&["x", "x", "x"]));

        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert!(
            s.sql.contains(
                "WHERE (CAST(`id` AS CHAR) LIKE CONCAT('%', ?, '%') ESCAPE '!' \
                 OR CAST(`note` AS CHAR) LIKE CONCAT('%', ?, '%') ESCAPE '!') ORDER"
            ),
            "{}",
            s.sql
        );
        assert!(!s.sql.contains("`data`"), "{}", s.sql);

        let sq = info_with(
            "main",
            vec![
                column("id", "INTEGER"),
                column("pic", "BLOB"),
                column("n", ""),
            ],
        );
        let s = build_page(
            Dialect::Sqlite,
            &sq,
            &req_with(vec![any(FilterOp::Eq, "1")]),
        )
        .unwrap();
        assert!(
            s.sql
                .contains(r#"WHERE (CAST("id" AS TEXT) = ? OR CAST("n" AS TEXT) = ?) ORDER"#),
            "{}",
            s.sql
        );

        // NotContains: every column, AND-joined, NULL cells pass.
        let s = build_page(
            Dialect::Sqlite,
            &sq,
            &req_with(vec![any(FilterOp::NotContains, "z")]),
        )
        .unwrap();
        assert!(
            s.sql.contains(
                r#"WHERE (("id" IS NULL OR CAST("id" AS TEXT) NOT LIKE '%' || ? || '%' ESCAPE '!') AND ("n" IS NULL OR CAST("n" AS TEXT) NOT LIKE '%' || ? || '%' ESCAPE '!')) ORDER"#
            ),
            "{}",
            s.sql
        );

        // Like across columns; only Eq/Contains/NotContains/Like work without a column.
        let s = build_page(
            Dialect::Sqlite,
            &sq,
            &req_with(vec![any(FilterOp::Like, "1%")]),
        )
        .unwrap();
        assert!(s.sql.contains(r#"CAST("n" AS TEXT) LIKE ?)"#), "{}", s.sql);
        let e = build_page(
            Dialect::Sqlite,
            &sq,
            &req_with(vec![any(FilterOp::Gt, "1")]),
        )
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);

        // PostgreSQL bytea arrays hold bytes too (their text form is escaped hex): skipped;
        // other arrays are searched.
        let arrays = info_with(
            "public",
            vec![
                column("id", "integer"),
                column("blobs", "bytea[]"),
                column("tags", "text[]"),
            ],
        );
        let s = build_page(
            Dialect::Postgres,
            &arrays,
            &req_with(vec![any(FilterOp::Contains, "7a")]),
        )
        .unwrap();
        assert!(!s.sql.contains(r#""blobs""#), "{}", s.sql);
        assert!(s.sql.contains(r#"CAST("tags" AS text) LIKE"#), "{}", s.sql);
        assert_eq!(s.params.len(), 2);

        // Only binary columns: nothing can match.
        let bin = info_with("main", vec![column("pic", "blob")]);
        let s = build_page(
            Dialect::Sqlite,
            &bin,
            &req_with(vec![any(FilterOp::Contains, "x")]),
        )
        .unwrap();
        assert!(s.sql.contains("WHERE (1 = 0)"), "{}", s.sql);
        assert!(s.params.is_empty());
    }

    #[test]
    fn wrong_value_count_is_invalid() {
        for (op, values, want) in [
            (FilterOp::Eq, vec![], "expected 1 value(s)"),
            (FilterOp::Contains, vec!["a", "b"], "expected 1 value(s)"),
            (FilterOp::Between, vec!["1"], "expected 2 value(s)"),
            (
                FilterOp::NotBetween,
                vec!["1", "2", "3"],
                "expected 2 value(s)",
            ),
            (FilterOp::In, vec![], "expected at least 1 value(s)"),
            (FilterOp::IsNull, vec!["x"], "expected 0 value(s)"),
        ] {
            let e = build_page(
                Dialect::Postgres,
                &pg_info(),
                &req_with(vec![f("id", op, &values)]),
            )
            .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, format!("filter on id: {want}"), "{op:?}");
        }
        let raw = Filter {
            column: None,
            op: FilterOp::Raw,
            values: vec!["  ".into()],
        };
        let e = build_page(Dialect::Postgres, &pg_info(), &req_with(vec![raw])).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[test]
    fn unknown_column_is_invalid() {
        let e = build_page(
            Dialect::Postgres,
            &pg_info(),
            &req_with(vec![f("nope", FilterOp::Eq, &["1"])]),
        )
        .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "unknown column nope")
        );
        let mut req = req_with(vec![]);
        req.sort = Some(("nope\"; --".into(), SortDir::Asc));
        let e = build_page(Dialect::Postgres, &pg_info(), &req).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = build_filtered_count(
            Dialect::MySql,
            &my_info(),
            &[f("nope", FilterOp::IsNull, &[])],
            FilterCombine::And,
            10,
        )
        .unwrap_err();
        assert_eq!(e.message, "unknown column nope");
    }

    #[test]
    fn default_order_uses_row_key_then_rowid() {
        let mut info = info_with("main", vec![column("a", "INT"), column("b", "INT")]);
        let mut req = req_with(vec![]);
        req.sort = Some(("b".into(), SortDir::Desc));
        req.offset = 600;
        // An explicit sort is completed by the key (ties would make OFFSET paging unstable).
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT * FROM "main"."order" ORDER BY "b" DESC, "id" LIMIT 300 OFFSET 600"#
        );
        // Key columns already sorted on are not repeated.
        info.row_key = Some(vec!["b".into(), "a".into()]);
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql
                .ends_with(r#"ORDER BY "b" DESC, "a" LIMIT 300 OFFSET 600"#),
            "{}",
            s.sql
        );
        info.row_key = Some(vec!["b".into()]);
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql.ends_with(r#"ORDER BY "b" DESC LIMIT 300 OFFSET 600"#),
            "{}",
            s.sql
        );
        info.row_key = None;
        info.has_rowid = true;
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql
                .ends_with(r#"ORDER BY "b" DESC, rowid LIMIT 300 OFFSET 600"#),
            "{}",
            s.sql
        );
        info.has_rowid = false;
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql.ends_with(r#"ORDER BY "b" DESC LIMIT 300 OFFSET 600"#),
            "{}",
            s.sql
        );
        req.sort = None;
        info.row_key = Some(vec!["a".into(), "b".into()]);
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql.ends_with(r#"ORDER BY "a", "b" LIMIT 300 OFFSET 600"#),
            "{}",
            s.sql
        );

        info.row_key = None;
        info.has_rowid = true;
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql.ends_with("ORDER BY rowid LIMIT 300 OFFSET 600"),
            "{}",
            s.sql
        );
        info.columns.push(column("RowId", "TEXT"));
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert!(
            s.sql.ends_with("ORDER BY _rowid_ LIMIT 300 OFFSET 600"),
            "{}",
            s.sql
        );

        // No key and no rowid (WITHOUT ROWID is always keyed; views, keyless tables).
        info.has_rowid = false;
        let s = build_page(Dialect::Sqlite, &info, &req).unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT * FROM "main"."order" LIMIT 300 OFFSET 600"#
        );
        // has_rowid only means something on SQLite.
        info.has_rowid = true;
        let s = build_page(Dialect::MySql, &info, &req).unwrap();
        assert_eq!(s.sql, "SELECT * FROM `main`.`order` LIMIT 300 OFFSET 600");
    }

    #[test]
    fn filtered_count_is_capped() {
        let s = build_filtered_count(
            Dialect::Postgres,
            &pg_info(),
            &[f("note", FilterOp::Eq, &["x"])],
            FilterCombine::And,
            500_001,
        )
        .unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT COUNT(*) FROM (SELECT 1 FROM "public"."order" WHERE "note" = CAST($1::text AS text) LIMIT 500001) AS t"#
        );
        assert_eq!(s.params, texts(&["x"]));
        let s =
            build_filtered_count(Dialect::MySql, &my_info(), &[], FilterCombine::Or, 11).unwrap();
        assert_eq!(
            s.sql,
            "SELECT COUNT(*) FROM (SELECT 1 FROM `shop`.`order` LIMIT 11) AS t"
        );

        let rs = |cell: CellValue| ResultSet {
            columns: vec![],
            rows: vec![vec![cell]],
            truncated: false,
        };
        assert_eq!(
            read_count(&rs(CellValue::Int(7)), 11).unwrap(),
            RowCount::Exact(7)
        );
        assert_eq!(
            read_count(&rs(CellValue::Int(10)), 11).unwrap(),
            RowCount::Exact(10)
        );
        assert_eq!(
            read_count(&rs(CellValue::Int(11)), 11).unwrap(),
            RowCount::Estimate(10)
        );
        assert_eq!(
            read_count(&rs(CellValue::Int(500_001)), 500_001).unwrap(),
            RowCount::Estimate(500_000)
        );
        assert_eq!(
            read_count(&rs(CellValue::Null), 11).unwrap_err().kind,
            ErrorKind::Query
        );
    }

    #[test]
    fn filters_combined_with_or() {
        // OR: every filter in its own parentheses, values still bound in textual order.
        let mut req = req_with(vec![
            f("id", FilterOp::Between, &["1", "5"]),
            f("note", FilterOp::Contains, &["x"]),
            Filter {
                column: None,
                op: FilterOp::Raw,
                values: vec!["id = 9 -- trailing comment".into()],
            },
            any(FilterOp::Eq, "7"),
        ]);
        req.combine = FilterCombine::Or;
        let s = build_page(Dialect::Postgres, &pg_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM \"public\".\"order\" WHERE \
             (\"id\" BETWEEN CAST($1::text AS integer) AND CAST($2::text AS integer)) \
             OR (CAST(\"note\" AS text) LIKE '%' || $3::text || '%' ESCAPE '!') \
             OR ((\nid = 9 -- trailing comment\n)) \
             OR ((CAST(\"id\" AS text) = $4::text OR CAST(\"amount\" AS text) = $5::text \
             OR CAST(\"note\" AS text) = $6::text)) \
             ORDER BY \"id\" LIMIT 300 OFFSET 0"
        );
        assert_eq!(s.params, texts(&["1", "5", "x", "7", "7", "7"]));

        // MySQL / SQLite placeholders, and the capped count follows the same combination.
        let req = PageRequest {
            combine: FilterCombine::Or,
            ..req_with(vec![
                f("id", FilterOp::Eq, &["1"]),
                f("note", FilterOp::IsNull, &[]),
            ])
        };
        let s = build_page(Dialect::MySql, &my_info(), &req).unwrap();
        assert!(
            s.sql.contains("WHERE (`id` = ?) OR (`note` IS NULL) ORDER"),
            "{}",
            s.sql
        );
        let s = build_filtered_count(
            Dialect::Sqlite,
            &info_with("main", my_info().columns),
            &req.filters,
            FilterCombine::Or,
            11,
        )
        .unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT COUNT(*) FROM (SELECT 1 FROM "main"."order" WHERE ("id" = ?) OR ("note" IS NULL) LIMIT 11) AS t"#
        );
        assert_eq!(s.params, texts(&["1"]));

        // AND keeps its SQL unchanged; one filter or none reads the same either way.
        let and = build_filtered_count(
            Dialect::MySql,
            &my_info(),
            &req.filters,
            FilterCombine::And,
            11,
        )
        .unwrap();
        assert!(
            and.sql.contains("WHERE `id` = ? AND `note` IS NULL LIMIT"),
            "{}",
            and.sql
        );
        let one = PageRequest {
            combine: FilterCombine::Or,
            ..req_with(vec![f("id", FilterOp::Eq, &["1"])])
        };
        let s = build_page(Dialect::MySql, &my_info(), &one).unwrap();
        assert!(s.sql.contains("WHERE (`id` = ?) ORDER"), "{}", s.sql);
        let none = PageRequest {
            combine: FilterCombine::Or,
            ..req_with(vec![])
        };
        let s = build_page(Dialect::MySql, &my_info(), &none).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM `shop`.`order` ORDER BY `id` LIMIT 300 OFFSET 0"
        );

        // A bad filter is still refused under OR.
        let bad = PageRequest {
            combine: FilterCombine::Or,
            ..req_with(vec![f("nope", FilterOp::Eq, &["1"])])
        };
        assert_eq!(
            build_page(Dialect::MySql, &my_info(), &bad)
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
    }

    #[test]
    fn where_preview_is_the_page_where_without_values() {
        // The filter bar's SQL button: `sql` is the page's own WHERE, placeholders in place
        // of the values (never written into it), on every dialect, AND and OR.
        let filters = vec![
            f("id", FilterOp::Between, &["1", "secret-low"]),
            f("note", FilterOp::Contains, &["secret-text"]),
            any(FilterOp::Eq, "secret-any"),
        ];
        for (d, info) in [
            (Dialect::Postgres, pg_info()),
            (Dialect::MySql, my_info()),
            (Dialect::Sqlite, info_with("main", my_info().columns)),
        ] {
            for combine in [FilterCombine::And, FilterCombine::Or] {
                let w = where_preview(d, &info, &filters, combine).unwrap();
                assert!(w.sql.starts_with("WHERE "), "{}", w.sql);
                assert!(!w.sql.contains("secret"), "{}", w.sql);
                let req = PageRequest {
                    combine,
                    ..req_with(filters.clone())
                };
                let page = build_page(d, &info, &req).unwrap();
                assert!(
                    page.sql.contains(&format!(" {} ORDER BY", w.sql)),
                    "{}\n{}",
                    page.sql,
                    w.sql
                );
                // The page still binds every value: the display text is never what runs.
                assert!(!page.sql.contains("secret"), "{}", page.sql);
                assert!(!page.sql.contains(&w.display), "{}", page.sql);
                assert!(w.display.starts_with("WHERE "), "{}", w.display);
                assert!(w.display.contains("secret-text"), "{}", w.display);
            }
        }
        assert_eq!(
            where_preview(
                Dialect::Postgres,
                &pg_info(),
                &filters[..1],
                FilterCombine::And
            )
            .unwrap()
            .sql,
            "WHERE \"id\" BETWEEN CAST($1::text AS integer) AND CAST($2::text AS integer)"
        );
        // No filter: no clause. A bad filter is refused as the page refuses it.
        assert_eq!(
            where_preview(Dialect::MySql, &my_info(), &[], FilterCombine::Or).unwrap(),
            WherePreview {
                sql: String::new(),
                display: String::new()
            }
        );
        assert_eq!(
            where_preview(
                Dialect::MySql,
                &my_info(),
                &[f("nope", FilterOp::Eq, &["1"])],
                FilterCombine::And
            )
            .unwrap_err()
            .kind,
            ErrorKind::Invalid
        );
    }

    /// The preview's display text for `filters` (AND) on `d`.
    fn shown(d: Dialect, info: &TableInfo, filters: Vec<Filter>) -> String {
        where_preview(d, info, &filters, FilterCombine::And)
            .unwrap()
            .display
    }

    #[test]
    fn where_preview_display_inlines_values_on_postgres() {
        let info = pg_info();
        // Readable, not the page's casts (review #109): numbers bare, text a plain literal
        // with its quotes doubled.
        assert_eq!(
            shown(
                Dialect::Postgres,
                &info,
                vec![
                    f("id", FilterOp::Eq, &["42"]),
                    f("note", FilterOp::Neq, &["it's"]),
                    f("amount", FilterOp::Between, &["1", "9.5"]),
                    f("id", FilterOp::In, &["1", "2"]),
                    f("note", FilterOp::IsNull, &[]),
                ]
            ),
            "WHERE \"id\" = 42 \
             AND \"note\" <> 'it''s' \
             AND \"amount\" BETWEEN 1 AND 9.5 \
             AND \"id\" IN (1, 2) \
             AND \"note\" IS NULL"
        );
        // Contains reads as the pattern the page builds ('%' || value || '%'), its own
        // wildcards escaped with `!`; a backslash makes an E'' literal with `\` doubled.
        assert_eq!(
            shown(
                Dialect::Postgres,
                &info,
                vec![
                    f("note", FilterOp::Contains, &["x"]),
                    f("note", FilterOp::NotContains, &["50%_a\\b"]),
                    f("note", FilterOp::Like, &["a%"]),
                ]
            ),
            "WHERE CAST(\"note\" AS text) LIKE '%x%' ESCAPE '!' \
             AND CAST(\"note\" AS text) NOT LIKE E'%50!%!_a\\\\b%' ESCAPE '!' \
             AND CAST(\"note\" AS text) LIKE 'a%'::text"
        );
        // `$1` and `?` inside a value are plain text; bytea is shown as the text it is bound as.
        assert_eq!(
            shown(
                Dialect::Postgres,
                &info,
                vec![
                    f("note", FilterOp::Eq, &["$1 or ?"]),
                    f("data", FilterOp::Eq, &["\\xdead"]),
                    f("note", FilterOp::Eq, &["$2"]),
                ]
            ),
            "WHERE \"note\" = '$1 or ?' \
             AND \"data\" = E'\\\\xdead'::bytea \
             AND \"note\" = '$2'"
        );
    }

    #[test]
    fn where_preview_display_inlines_values_on_mysql_and_sqlite() {
        let my = my_info();
        let lite = info_with("main", my_info().columns);
        let filters = || {
            vec![
                f("id", FilterOp::Gte, &["2"]),
                f("note", FilterOp::Eq, &["it's \\'; DROP TABLE x; --"]),
                f("note", FilterOp::Contains, &["a?b"]),
                f("note", FilterOp::Eq, &["{\"k\": \"v's\"}"]),
            ]
        };
        // MySQL: backslashes are escapes under its default sql_mode, so they are doubled.
        assert_eq!(
            shown(Dialect::MySql, &my, filters()),
            "WHERE `id` >= '2' \
             AND `note` = 'it''s \\\\''; DROP TABLE x; --' \
             AND `note` LIKE '%a?b%' ESCAPE '!' \
             AND `note` = '{\"k\": \"v''s\"}'"
        );
        // SQLite: only quotes are doubled.
        assert_eq!(
            shown(Dialect::Sqlite, &lite, filters()),
            "WHERE \"id\" >= '2' \
             AND \"note\" = 'it''s \\''; DROP TABLE x; --' \
             AND \"note\" LIKE '%a?b%' ESCAPE '!' \
             AND \"note\" = '{\"k\": \"v''s\"}'"
        );
        // Booleans, dates and NULL-like words are values like any other: bound as text, so
        // shown as text literals.
        assert_eq!(
            shown(
                Dialect::Sqlite,
                &lite,
                vec![
                    f("note", FilterOp::In, &["true", "2024-01-31", "NULL"]),
                    f("id", FilterOp::IsNotNull, &[]),
                ]
            ),
            "WHERE \"note\" IN ('true', '2024-01-31', 'NULL') AND \"id\" IS NOT NULL"
        );
    }

    #[test]
    fn where_preview_display_keeps_raw_sql_as_typed() {
        // A raw SQL row is the user's own text: a `?`, a `$1` or a quote in it is never taken
        // for a placeholder, and the values around it keep their order.
        let raw = |sql: &str| Filter {
            column: None,
            op: FilterOp::Raw,
            values: vec![sql.into()],
        };
        let filters = vec![
            f("id", FilterOp::Eq, &["1"]),
            raw("note ? 'k' OR note = '?' -- it's $1"),
            f("note", FilterOp::Eq, &["after"]),
        ];
        assert_eq!(
            shown(Dialect::MySql, &my_info(), filters.clone()),
            "WHERE `id` = '1' AND (\nnote ? 'k' OR note = '?' -- it's $1\n) AND `note` = 'after'"
        );
        assert_eq!(
            shown(Dialect::Postgres, &pg_info(), filters.clone()),
            "WHERE \"id\" = 1 \
             AND (\nnote ? 'k' OR note = '?' -- it's $1\n) \
             AND \"note\" = 'after'"
        );
        // The executed page is unchanged: placeholders, the values bound in order.
        let page = build_page(Dialect::MySql, &my_info(), &req_with(filters.clone())).unwrap();
        assert_eq!(
            page.sql,
            "SELECT * FROM `shop`.`order` WHERE `id` = ? \
             AND (\nnote ? 'k' OR note = '?' -- it's $1\n) AND `note` = ? \
             ORDER BY `id` LIMIT 300 OFFSET 0"
        );
        assert_eq!(page.params, texts(&["1", "after"]));
        let page = build_page(Dialect::Postgres, &pg_info(), &req_with(filters)).unwrap();
        assert!(
            page.sql.contains(
                "WHERE \"id\" = CAST($1::text AS integer) \
                 AND (\nnote ? 'k' OR note = '?' -- it's $1\n) \
                 AND \"note\" = CAST($2::text AS text) ORDER"
            ),
            "{}",
            page.sql
        );
        assert_eq!(page.params, texts(&["1", "after"]));
    }

    /// The PostgreSQL display of `value` compared with a column of type `ty`.
    fn pg_shown(ty: &str, value: &str) -> String {
        let info = info_with("public", vec![column("c", ty)]);
        shown(
            Dialect::Postgres,
            &info,
            vec![f("c", FilterOp::Eq, &[value])],
        )
    }

    #[test]
    fn where_preview_display_reads_like_postgres_sql() {
        // Text types: the plain literal (E'' kept when a backslash needs it).
        for ty in [
            "text",
            "character varying(20)",
            "varchar",
            "character(3)",
            "bpchar",
            "char",
            "name",
            "citext",
        ] {
            assert_eq!(pg_shown(ty, "it's"), "WHERE \"c\" = 'it''s'", "{ty}");
        }
        assert_eq!(pg_shown("text", "a\\b"), "WHERE \"c\" = E'a\\\\b'");
        // Integers and numeric: a bare number when the value is one, else a typed literal.
        for ty in [
            "smallint",
            "integer",
            "bigint",
            "int2",
            "int4",
            "int8",
            "numeric(12,2)",
            "decimal",
        ] {
            assert_eq!(pg_shown(ty, "-42"), "WHERE \"c\" = -42", "{ty}");
        }
        for ty in ["numeric(12,2)", "decimal"] {
            assert_eq!(pg_shown(ty, "3.25"), "WHERE \"c\" = 3.25", "{ty}");
        }
        // Integer types: bare only for an integer within the column's range; what runs
        // (`CAST('v'::text AS type)`) refuses anything else, so the preview shows the cast.
        for (ty, v) in [
            ("integer", "3.25"),
            ("int4", "3.25"),
            ("smallint", "40000"),
            ("int2", "-32769"),
            ("integer", "99999999999"),
            ("int4", "2147483648"),
            ("bigint", "9223372036854775808"),
            ("int8", "-9223372036854775809"),
            ("integer", "+5"),
        ] {
            assert_eq!(
                pg_shown(ty, v),
                format!("WHERE \"c\" = '{v}'::{ty}"),
                "{ty} {v}"
            );
        }
        for (ty, v) in [
            ("integer", "007"),
            ("integer", "-0"),
            ("smallint", "32767"),
            ("int2", "-32768"),
            ("integer", "2147483647"),
            ("bigint", "9223372036854775807"),
            ("int8", "-9223372036854775808"),
        ] {
            assert_eq!(pg_shown(ty, v), format!("WHERE \"c\" = {v}"), "{ty} {v}");
        }
        let base = |ty: &str| ty.split('(').next().unwrap().to_string();
        for (ty, v) in [
            ("integer", "1e3"),
            ("bigint", "12abc"),
            ("numeric", "1."),
            ("integer", " 1"),
        ] {
            assert_eq!(
                pg_shown(ty, v),
                format!("WHERE \"c\" = '{v}'::{}", base(ty)),
                "{ty} {v}"
            );
        }
        // Floating point: never bare (a bare 0.1 is numeric, not the float compared).
        assert_eq!(pg_shown("real", "0.1"), "WHERE \"c\" = '0.1'::real");
        assert_eq!(
            pg_shown("double precision", "2"),
            "WHERE \"c\" = '2'::double precision"
        );
        // Booleans: TRUE / FALSE for true / false in any case, else a typed literal.
        assert_eq!(pg_shown("boolean", "true"), "WHERE \"c\" = TRUE");
        assert_eq!(pg_shown("boolean", "FaLsE"), "WHERE \"c\" = FALSE");
        assert_eq!(pg_shown("boolean", "yes"), "WHERE \"c\" = 'yes'::boolean");
        // Any other type: 'literal'::type.
        assert_eq!(
            pg_shown("date", "2024-01-31"),
            "WHERE \"c\" = '2024-01-31'::date"
        );
        assert_eq!(
            pg_shown("jsonb", "{\"k\": \"v's\"}"),
            "WHERE \"c\" = '{\"k\": \"v''s\"}'::jsonb"
        );
        assert_eq!(pg_shown("uuid", "x"), "WHERE \"c\" = 'x'::uuid");
        // The executed page keeps its casts and binds the value.
        let info = info_with("public", vec![column("c", "boolean")]);
        let page = build_page(
            Dialect::Postgres,
            &info,
            &req_with(vec![f("c", FilterOp::Eq, &["true"])]),
        )
        .unwrap();
        assert!(
            page.sql
                .contains("WHERE \"c\" = CAST($1::text AS boolean) ORDER"),
            "{}",
            page.sql
        );
        assert_eq!(page.params, texts(&["true"]));
    }

    #[test]
    fn display_literals_per_dialect() {
        let t = |s: &str| SqlParam::Text(s.into());
        assert_eq!(display_literal(Dialect::Sqlite, &t("a'b\\c")), "'a''b\\c'");
        assert_eq!(display_literal(Dialect::MySql, &t("a'b\\c")), "'a''b\\\\c'");
        assert_eq!(display_literal(Dialect::Postgres, &t("a'b")), "'a''b'");
        assert_eq!(
            display_literal(Dialect::Postgres, &t("a'b\\c")),
            "E'a''b\\\\c'"
        );
        let b = SqlParam::Bytes(vec![0x00, 0xff]);
        assert_eq!(display_literal(Dialect::Postgres, &b), "E'\\\\x00ff'");
        assert_eq!(display_literal(Dialect::MySql, &b), "X'00ff'");
        assert_eq!(display_literal(Dialect::Sqlite, &b), "X'00ff'");
    }

    #[test]
    fn where_preview_debug_hides_the_values() {
        let w = where_preview(
            Dialect::Sqlite,
            &info_with("main", my_info().columns),
            &[f("note", FilterOp::Eq, &["s3cret-value"])],
            FilterCombine::And,
        )
        .unwrap();
        let out = format!("{w:?}");
        assert!(!out.contains("s3cret-value"), "{out}");
        assert!(out.contains(&format!("{:?}", w.sql)), "{out}");
        assert_eq!(
            serde_json::to_value(&w).unwrap(),
            serde_json::json!({"sql": "WHERE \"note\" = ?", "display": "WHERE \"note\" = 's3cret-value'"})
        );
    }

    #[test]
    fn statement_debug_hides_params() {
        let s = Statement {
            sql: "SELECT ?".into(),
            params: texts(&["s3cret-value", "other"]),
        };
        let out = format!("{s:?}");
        assert!(!out.contains("s3cret-value"), "{out}");
        assert!(out.contains("params: <2>"), "{out}");
        assert!(out.contains("SELECT ?"), "{out}");
    }

    #[test]
    fn serde_shapes() {
        assert_eq!(
            serde_json::to_value(SqlParam::Text("a".into())).unwrap(),
            serde_json::json!({"t": "text", "v": "a"})
        );
        let f: Filter = serde_json::from_value(serde_json::json!({
            "column": null, "op": "notContains", "values": ["x"]
        }))
        .unwrap();
        assert_eq!((f.column, f.op), (None, FilterOp::NotContains));
        // The frontend still sends pages without filters.
        let req: PageRequest = serde_json::from_value(serde_json::json!({
            "object": {"schema": "public", "name": "t"},
            "limit": 300, "offset": 0, "sort": null
        }))
        .unwrap();
        assert!(req.filters.is_empty());
        // Absent combine = AND (older frontends); camelCase on the wire.
        assert_eq!(req.combine, FilterCombine::And);
        let req: PageRequest = serde_json::from_value(serde_json::json!({
            "object": {"schema": "public", "name": "t"},
            "limit": 300, "offset": 0, "sort": null, "filters": [], "combine": "or"
        }))
        .unwrap();
        assert_eq!(req.combine, FilterCombine::Or);
        assert_eq!(
            serde_json::to_value(FilterCombine::And).unwrap(),
            serde_json::json!("and")
        );
        assert!(serde_json::from_value::<FilterCombine>(serde_json::json!("xor")).is_err());
    }

    /// A SQL Server column: `base_type` = `type_name` without its modifier.
    fn ms_column(name: &str, type_name: &str) -> ColumnInfo {
        ColumnInfo {
            binary: is_binary(Dialect::SqlServer, type_name),
            ..column(name, type_name)
        }
    }

    /// `dbo.order (id int, note nvarchar(50), created datetime2(3), data varbinary(16))`.
    fn ms_info() -> TableInfo {
        info_with(
            "dbo",
            vec![
                ms_column("id", "int"),
                ms_column("note", "nvarchar(50)"),
                ms_column("created", "datetime2(3)"),
                ms_column("data", "varbinary(16)"),
            ],
        )
    }

    fn ms_req(filters: Vec<Filter>) -> PageRequest {
        PageRequest {
            limit: 300,
            offset: 600,
            ..req_with(filters)
        }
    }

    #[test]
    fn sql_server_page_uses_offset_fetch() {
        let s = build_page(Dialect::SqlServer, &ms_info(), &ms_req(vec![])).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM [dbo].[order] ORDER BY [id] OFFSET 600 ROWS FETCH NEXT 300 ROWS ONLY"
        );
        assert!(s.params.is_empty());

        // The sort first, the row key as the tiebreaker.
        let mut req = ms_req(vec![f("note", FilterOp::Eq, &["x"])]);
        req.sort = Some(("note".into(), SortDir::Desc));
        let s = build_page(Dialect::SqlServer, &ms_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM [dbo].[order] WHERE [note] = @P1 ORDER BY [note] DESC, [id] OFFSET 600 ROWS FETCH NEXT 300 ROWS ONLY"
        );
        assert_eq!(s.params, texts(&["x"]));

        // OFFSET needs an ORDER BY: without a sort or a key, `(SELECT NULL)`.
        let mut heap = ms_info();
        heap.row_key = None;
        heap.primary_key = vec![];
        let s = build_page(Dialect::SqlServer, &heap, &ms_req(vec![])).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM [dbo].[order] ORDER BY (SELECT NULL) OFFSET 600 ROWS FETCH NEXT 300 ROWS ONLY"
        );
        // A sort alone is the whole order.
        let mut req = ms_req(vec![]);
        req.sort = Some(("created".into(), SortDir::Asc));
        let s = build_page(Dialect::SqlServer, &heap, &req).unwrap();
        assert!(
            s.sql
                .ends_with(" ORDER BY [created] ASC OFFSET 600 ROWS FETCH NEXT 300 ROWS ONLY"),
            "{}",
            s.sql
        );
    }

    #[test]
    fn sql_server_page_zero_limit() {
        // `FETCH NEXT 0 ROWS` is error 10744: TOP (0) returns the columns and no row.
        let mut req = ms_req(vec![f("note", FilterOp::Eq, &["x"])]);
        req.limit = 0;
        let s = build_page(Dialect::SqlServer, &ms_info(), &req).unwrap();
        assert_eq!(
            s.sql,
            "SELECT TOP (0) * FROM [dbo].[order] WHERE [note] = @P1 ORDER BY [id]"
        );
        assert_eq!(s.params, texts(&["x"]));
        let mut heap = ms_info();
        heap.row_key = None;
        let mut req = ms_req(vec![]);
        req.limit = 0;
        assert_eq!(
            build_page(Dialect::SqlServer, &heap, &req).unwrap().sql,
            "SELECT TOP (0) * FROM [dbo].[order] ORDER BY (SELECT NULL)"
        );
        // The other dialects keep LIMIT 0.
        let mut req = req_with(vec![]);
        req.limit = 0;
        assert!(
            build_page(Dialect::MySql, &my_info(), &req)
                .unwrap()
                .sql
                .ends_with(" LIMIT 0 OFFSET 0")
        );
    }

    #[test]
    fn sql_server_filtered_count_uses_top() {
        let s = build_filtered_count(
            Dialect::SqlServer,
            &ms_info(),
            &[f("id", FilterOp::Gt, &["5"])],
            FilterCombine::And,
            500_001,
        )
        .unwrap();
        assert_eq!(
            s.sql,
            "SELECT COUNT_BIG(*) FROM (SELECT TOP (500001) 1 AS x FROM [dbo].[order] WHERE [id] > @P1) AS t"
        );
        assert_eq!(s.params, texts(&["5"]));
        let s = build_filtered_count(Dialect::SqlServer, &ms_info(), &[], FilterCombine::Or, 11)
            .unwrap();
        assert_eq!(
            s.sql,
            "SELECT COUNT_BIG(*) FROM (SELECT TOP (11) 1 AS x FROM [dbo].[order]) AS t"
        );
    }

    #[test]
    fn sql_server_placeholders_are_numbered() {
        let filters = vec![
            f("id", FilterOp::Eq, &["1"]),
            f("id", FilterOp::Neq, &["2"]),
            f("id", FilterOp::In, &["3", "4", "5"]),
            f("id", FilterOp::Between, &["6", "7"]),
            f("note", FilterOp::Like, &["8%"]),
            f("note", FilterOp::Contains, &["9"]),
            f("note", FilterOp::IsNull, &[]),
            f("created", FilterOp::Gte, &["10"]),
            f("id", FilterOp::NotIn, &["11", "12"]),
        ];
        let s = build_page(Dialect::SqlServer, &ms_info(), &ms_req(filters)).unwrap();
        assert_eq!(
            s.sql,
            "SELECT * FROM [dbo].[order] WHERE [id] = @P1 AND [id] <> @P2 \
             AND [id] IN (@P3, @P4, @P5) AND [id] BETWEEN @P6 AND @P7 AND [note] LIKE @P8 \
             AND [note] LIKE N'%' + @P9 + N'%' ESCAPE '!' AND [note] IS NULL \
             AND [created] >= @P10 AND [id] NOT IN (@P11, @P12) \
             ORDER BY [id] OFFSET 600 ROWS FETCH NEXT 300 ROWS ONLY"
        );
        assert_eq!(
            s.params,
            texts(&[
                "1", "2", "3", "4", "5", "6", "7", "8%", "9", "10", "11", "12"
            ])
        );
    }

    #[test]
    fn sql_server_contains_escapes_brackets() {
        let s = build_page(
            Dialect::SqlServer,
            &ms_info(),
            &ms_req(vec![f("note", FilterOp::NotContains, &["a[b%_!"])]),
        )
        .unwrap();
        assert!(
            s.sql
                .contains("WHERE [note] NOT LIKE N'%' + @P1 + N'%' ESCAPE '!' ORDER"),
            "{}",
            s.sql
        );
        // `[` opens a character class in T-SQL patterns: escaped like `%` and `_`.
        assert_eq!(s.params, texts(&["a![b!%!_!!"]));
        // Outside a class `]`, `^` and `-` are plain characters: bound as typed; a class
        // the user types is escaped by its `[`.
        let s = build_page(
            Dialect::SqlServer,
            &ms_info(),
            &ms_req(vec![
                f("note", FilterOp::Contains, &["a]b^c-d"]),
                f("note", FilterOp::Contains, &["[^a-z]"]),
            ]),
        )
        .unwrap();
        assert_eq!(s.params, texts(&["a]b^c-d", "![^a-z]"]));
        // The other dialects keep their own escaping (no `[`).
        let s = build_page(
            Dialect::MySql,
            &my_info(),
            &req_with(vec![f("note", FilterOp::Contains, &["a[b"])]),
        )
        .unwrap();
        assert_eq!(s.params, texts(&["a[b"]));
        // The preview shows the one pattern the concatenation gives.
        assert_eq!(
            shown(
                Dialect::SqlServer,
                &ms_info(),
                vec![f("note", FilterOp::Contains, &["a[b"])]
            ),
            "WHERE [note] LIKE N'%a![b%' ESCAPE '!'"
        );
    }

    #[test]
    fn sql_server_any_column_casts_and_formats_dates() {
        let info = info_with(
            "dbo",
            vec![
                ms_column("id", "int"),
                ms_column("note", "nvarchar(max)"),
                ms_column("d", "date"),
                ms_column("t", "time(7)"),
                ms_column("dt", "datetime"),
                ms_column("dt2", "datetime2(3)"),
                ms_column("sdt", "smalldatetime"),
                ms_column("dto", "datetimeoffset(7)"),
                ms_column("data", "varbinary(max)"),
                ms_column("shape", "geography"),
            ],
        );
        let s = build_page(
            Dialect::SqlServer,
            &info,
            &ms_req(vec![any(FilterOp::Contains, "2024")]),
        )
        .unwrap();
        let date = |c: &str, n: usize| {
            format!("CONVERT(nvarchar(max), [{c}], 121) LIKE N'%' + @P{n} + N'%' ESCAPE '!'")
        };
        let want = [
            "CAST([id] AS nvarchar(max)) LIKE N'%' + @P1 + N'%' ESCAPE '!'".to_string(),
            "CAST([note] AS nvarchar(max)) LIKE N'%' + @P2 + N'%' ESCAPE '!'".to_string(),
            date("d", 3),
            date("t", 4),
            date("dt", 5),
            date("dt2", 6),
            date("sdt", 7),
            date("dto", 8),
        ]
        .join(" OR ");
        assert!(
            s.sql.contains(&format!("WHERE ({want}) ORDER")),
            "{}",
            s.sql
        );
        // Binary and CLR columns are skipped.
        assert_eq!(s.params.len(), 8);

        let s = build_page(
            Dialect::SqlServer,
            &info,
            &ms_req(vec![any(FilterOp::Eq, "1")]),
        )
        .unwrap();
        assert!(
            s.sql
                .contains("WHERE (CAST([id] AS nvarchar(max)) = @P1 OR "),
            "{}",
            s.sql
        );
        assert!(
            s.sql.contains("CONVERT(nvarchar(max), [d], 121) = @P3"),
            "{}",
            s.sql
        );

        // A pattern on one date column reads the text the grid shows, not the server's
        // default `mon dd yyyy` conversion; other columns stay bare.
        let s = build_page(
            Dialect::SqlServer,
            &info,
            &ms_req(vec![
                f("dt2", FilterOp::Like, &["2024-01%"]),
                f("note", FilterOp::Like, &["a%"]),
            ]),
        )
        .unwrap();
        assert!(
            s.sql.contains(
                "WHERE CONVERT(nvarchar(max), [dt2], 121) LIKE @P1 AND [note] LIKE @P2 ORDER"
            ),
            "{}",
            s.sql
        );
    }

    #[test]
    fn sql_server_where_preview_writes_n_literals() {
        let w = where_preview(
            Dialect::SqlServer,
            &ms_info(),
            &[
                f("note", FilterOp::Eq, &["it's"]),
                f("note", FilterOp::Neq, &[r"C:\new"]),
                f("id", FilterOp::In, &["1", "2"]),
            ],
            FilterCombine::And,
        )
        .unwrap();
        assert_eq!(
            w.sql,
            "WHERE [note] = @P1 AND [note] <> @P2 AND [id] IN (@P3, @P4)"
        );
        assert_eq!(
            w.display,
            r"WHERE [note] = N'it''s' AND [note] <> N'C:\new' AND [id] IN (N'1', N'2')"
        );
        let t = |s: &str| SqlParam::Text(s.into());
        assert_eq!(display_literal(Dialect::SqlServer, &t("it's")), "N'it''s'");
        assert_eq!(
            display_literal(Dialect::SqlServer, &t(r"a\'b")),
            r"N'a\''b'"
        );
        assert_eq!(
            display_literal(Dialect::SqlServer, &SqlParam::Bytes(vec![0x0a, 0xff])),
            "0x0aff"
        );
        assert_eq!(
            display_literal(Dialect::SqlServer, &SqlParam::Bytes(vec![])),
            "0x"
        );
    }

    #[test]
    fn sql_server_binary_types() {
        for t in [
            "binary(16)",
            "varbinary(max)",
            "VARBINARY(8)",
            "image",
            "timestamp",
            "rowversion",
            "geography",
            "geometry",
            "hierarchyid",
        ] {
            assert!(is_binary(Dialect::SqlServer, t), "{t}");
        }
        for t in [
            "nvarchar(max)",
            "varchar(10)",
            "int",
            "bit",
            "uniqueidentifier",
            "xml",
            "datetime2(7)",
            "blob",
            "bytea",
        ] {
            assert!(!is_binary(Dialect::SqlServer, t), "{t}");
        }
    }

    // ---- File export (build_export, build_rows_by_keys, key_chunks) ----

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn rk(pairs: &[(&str, CellValue)]) -> RowKey {
        RowKey(pairs.iter().map(|(n, v)| (n.to_string(), v.clone())).collect())
    }

    fn id_key(i: i64) -> RowKey {
        rk(&[("id", CellValue::Int(i))])
    }

    #[test]
    fn build_export_selects_columns_in_order() {
        let info = pg_info();
        let sort = ("note".to_string(), SortDir::Desc);
        let s = build_export(
            Dialect::Postgres,
            &info,
            &names(&["note", "id"]),
            &[f("amount", FilterOp::Gt, &["5"]), f("note", FilterOp::IsNotNull, &[])],
            FilterCombine::Or,
            Some(&sort),
            None,
        )
        .unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT "note", "id" FROM "public"."order" WHERE ("amount" > CAST($1::text AS numeric)) OR ("note" IS NOT NULL) ORDER BY "note" DESC, "id""#
        );
        assert_eq!(s.params, texts(&["5"]));
        // No column chosen: all of them, in definition order; no LIMIT without a page.
        let all = build_export(Dialect::MySql, &my_info(), &[], &[], FilterCombine::And, None, None)
            .unwrap();
        assert_eq!(
            all.sql,
            "SELECT `id`, `note`, `data` FROM `shop`.`order` ORDER BY `id`"
        );
        // Refused before anything is built.
        let err = |columns: &[&str], sort: Option<&(String, SortDir)>| {
            build_export(Dialect::Sqlite, &info, &names(columns), &[], FilterCombine::And, sort, None)
                .unwrap_err()
                .message
        };
        assert_eq!(err(&["id", "nope"], None), "unknown column nope");
        assert_eq!(err(&["id", "note", "id"], None), "column id is exported twice");
        let bad_sort = ("nope".to_string(), SortDir::Asc);
        assert_eq!(err(&["id"], Some(&bad_sort)), "unknown column nope");
        let e = build_export(Dialect::SqlServer, &info, &[], &[], FilterCombine::And, None, None)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        // An identifier is always quoted by the dialect.
        let mut odd = pg_info();
        odd.columns.push(column("we\"ird", "text"));
        let s = build_export(Dialect::Postgres, &odd, &names(&["we\"ird"]), &[], FilterCombine::And, None, None)
            .unwrap();
        assert!(s.sql.starts_with(r#"SELECT "we""ird" FROM"#), "{}", s.sql);
    }

    #[test]
    fn build_export_page_matches_build_page() {
        let mut sqlite = info_with("main", vec![column("a", "text"), column("b", "")]);
        sqlite.row_key = None;
        sqlite.primary_key = vec![];
        sqlite.has_rowid = true;
        let cases = [
            (Dialect::Postgres, pg_info()),
            (Dialect::MySql, my_info()),
            (Dialect::Sqlite, sqlite),
        ];
        for (d, info) in cases {
            for (filters, combine, sort) in [
                (vec![], FilterCombine::And, None),
                (
                    vec![f(&info.columns[1].name, FilterOp::Contains, &["x%"]), any(FilterOp::Eq, "7")],
                    FilterCombine::Or,
                    Some((info.columns[0].name.clone(), SortDir::Desc)),
                ),
            ] {
                let req = PageRequest {
                    object: info.object.clone(),
                    limit: 300,
                    offset: 600,
                    sort: sort.clone(),
                    filters: filters.clone(),
                    combine,
                };
                let page = build_page(d, &info, &req).unwrap();
                let export = build_export(d, &info, &[], &filters, combine, sort.as_ref(), Some((300, 600)))
                    .unwrap();
                let all: Vec<String> = info.columns.iter().map(|c| quote_ident(d, &c.name)).collect();
                assert_eq!(
                    export.sql,
                    page.sql.replacen("SELECT *", &format!("SELECT {}", all.join(", ")), 1),
                    "{d:?}"
                );
                assert_eq!(export.params, page.params, "{d:?}");
                // The whole filtered grid: the same statement without its LIMIT.
                let whole = build_export(d, &info, &[], &filters, combine, sort.as_ref(), None).unwrap();
                assert_eq!(
                    format!("{} LIMIT 300 OFFSET 600", whole.sql),
                    export.sql,
                    "{d:?}"
                );
            }
        }
    }

    #[test]
    fn build_rows_by_keys_or_of_keys() {
        // One key column: an IN list, bound like a row change's key.
        let s = build_rows_by_keys(
            Dialect::Postgres,
            &pg_info(),
            &names(&["note"]),
            &[id_key(3), id_key(1)],
        )
        .unwrap();
        assert_eq!(
            s.sql,
            r#"SELECT "note" FROM "public"."order" WHERE "id" IN (CAST($1::text AS integer), CAST($2::text AS integer)) ORDER BY "id""#
        );
        assert_eq!(s.params, texts(&["3", "1"]));
        // Several key columns: one condition per key, in the row key's order whatever the
        // pairs' order; bytes bound natively.
        let mut info = my_info();
        info.row_key = Some(names(&["id", "data"]));
        let keys = [
            rk(&[("data", CellValue::Bytes { len: 2, hex_preview: "00ff".into() }), ("id", CellValue::Int(1))]),
            rk(&[("id", CellValue::Text("2".into())), ("data", CellValue::Bytes { len: 0, hex_preview: String::new() })]),
        ];
        let s = build_rows_by_keys(Dialect::MySql, &info, &[], &keys).unwrap();
        assert_eq!(
            s.sql,
            "SELECT `id`, `note`, `data` FROM `shop`.`order` WHERE (`id` = ? AND `data` = ?) OR (`id` = ? AND `data` = ?) ORDER BY `id`, `data`"
        );
        assert_eq!(
            s.params,
            vec![
                SqlParam::Text("1".into()),
                SqlParam::Bytes(vec![0, 255]),
                SqlParam::Text("2".into()),
                SqlParam::Bytes(vec![]),
            ]
        );
    }

    #[test]
    fn rows_by_keys_refuses_without_key_and_over_limit() {
        let info = pg_info();
        let msg = |info: &TableInfo, keys: &[RowKey]| {
            let e = build_rows_by_keys(Dialect::Postgres, info, &[], keys).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            e.message
        };
        let mut view = pg_info();
        view.kind = ObjectKind::View;
        assert!(msg(&view, &[id_key(1)]).contains("view"));
        let mut keyless = pg_info();
        keyless.row_key = None;
        assert!(msg(&keyless, &[id_key(1)]).contains("no primary key"));
        assert_eq!(msg(&info, &[]), "no row is selected");
        let many: Vec<RowKey> = (0..=MAX_EXPORT_KEYS as i64).map(id_key).collect();
        assert_eq!(msg(&info, &many), "at most 1000 selected rows can be exported");
        assert!(build_rows_by_keys(Dialect::Postgres, &info, &[], &many[..MAX_EXPORT_KEYS]).is_ok());
        assert!(msg(&info, &[rk(&[])]).contains("no value for id"));
        assert!(msg(&info, &[rk(&[("id", CellValue::Int(1)), ("note", CellValue::Null)])]).contains("note is not part"));
        assert!(msg(&info, &[rk(&[("id", CellValue::Int(1)), ("id", CellValue::Int(2))])]).contains("twice"));
        assert!(msg(&info, &[rk(&[("id", CellValue::Null)])]).contains("no value for its key column id"));
        let cut_text = CellValue::LongText { preview: "abc".into(), len: 20_000 };
        assert!(msg(&info, &[rk(&[("id", cut_text)])]).contains("was cut"));
        let cut_bytes = CellValue::Bytes { len: 100, hex_preview: "00".repeat(64) };
        assert!(msg(&info, &[rk(&[("id", cut_bytes)])]).contains("was cut"));
        let e = build_rows_by_keys(Dialect::SqlServer, &info, &[], &[id_key(1)]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    #[test]
    fn key_chunks_bound_params_and_bytes() {
        assert!(key_chunks(&[]).is_empty());
        let small: Vec<RowKey> = (0..MAX_EXPORT_KEYS as i64).map(id_key).collect();
        assert_eq!(key_chunks(&small).len(), 1, "a thousand integer keys fit one statement");
        // Wide keys: at most MAX_KEY_PARAMS values per statement.
        let wide: Vec<RowKey> = (0..1000)
            .map(|i| RowKey((0..32).map(|c| (format!("k{c}"), CellValue::Int(i))).collect()))
            .collect();
        let chunks = key_chunks(&wide);
        assert!(chunks.len() >= 4, "{}", chunks.len());
        assert!(chunks.iter().all(|c| c.len() * 32 <= MAX_KEY_PARAMS));
        assert_eq!(chunks.iter().map(|c| c.len()).sum::<usize>(), 1000);
        // Long text keys: at most MAX_KEY_BYTES of values per statement, in order.
        let long: Vec<RowKey> = (0..1000)
            .map(|i| rk(&[("id", CellValue::Text(format!("{i:04}{}", "x".repeat(3000))))]))
            .collect();
        let chunks = key_chunks(&long);
        assert!(chunks.len() >= 3, "{}", chunks.len());
        for c in &chunks {
            let bytes: usize = c.iter().map(|k| key_value_bytes(&k.0[0].1)).sum();
            assert!(bytes <= MAX_KEY_BYTES, "{bytes}");
        }
        let flat: Vec<&RowKey> = chunks.iter().flat_map(|c| c.iter()).collect();
        assert!(flat.iter().zip(&long).all(|(a, b)| *a == b));
        // A key larger than the bound still gets a statement of its own.
        let huge = [rk(&[("id", CellValue::Text("y".repeat(MAX_KEY_BYTES + 1)))]), id_key(1)];
        assert_eq!(key_chunks(&huge).iter().map(|c| c.len()).collect::<Vec<_>>(), vec![1, 1]);
    }
}
