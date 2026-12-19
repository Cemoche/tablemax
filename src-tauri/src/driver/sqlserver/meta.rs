//! Table metadata, the completion catalog, routines and row counts (plan Task 11).
//!
//! Every statement is a fixed text over the `sys.` catalog views, compatible with SQL
//! Server 2012 and Azure SQL Database (no `STRING_AGG`, no `TRIM`). What the user chose (a
//! schema, a table name) is a bound parameter compared as a value, never written into SQL;
//! the one exception is a row count, which has to name its table: there the names are
//! quoted (`[x]`, `]` doubled), and they are the names the catalog returned for the object
//! just resolved. The table's `object_id`, read first, is bound again as text
//! (`CONVERT(int, @P1)`) by the reads that follow, so they all describe the same object:
//! a table dropped between two of them answers `NotFound`.
//!
//! Each read is a browse read (`browse::read`): `SET LOCK_TIMEOUT` first, at most
//! `MAX_BROWSE_ROWS` rows, bounded by `BROWSE_TIMEOUT` (#935), through `sp_executesql`.
//!
//! What a login may not see is not listed: the catalog views show the objects, columns,
//! indexes and keys the user has a permission on (a foreign key of another table that
//! references this one shows only when that table is visible).
//!
//! # Table identity (#791)
//!
//! `TableInfo::identity` is, after the server identity of the session (`dml::bind_server`,
//! #790; see `connect::SERVER_QUERY`), `<object_id>:<sha256>` where the SHA-256 covers the
//! table's `create_date` and its column list in `column_id` order (name, `user_type_id`,
//! `max_length`, `precision`, `scale`, `is_nullable`, `collation_name`, `is_identity`,
//! `is_computed`; [`COLUMNS_SIGNATURE`]), as MySQL / MariaDB do. A table dropped and created
//! again gets a new `create_date` even when SQL Server gives it the same `object_id` back;
//! an `ALTER TABLE` that adds, drops, retypes or renames a column (two columns swapped with
//! `sp_rename`) changes the column list. `modify_date` is not used: it also moves when an
//! index is created, which must not refuse a commit. What it does not see: a change that
//! leaves every listed property as it was (a constraint, a default, a trigger, an index),
//! and a table dropped and created again, identical, with the same `object_id` within the
//! same `create_date` step (a `datetime`, about 3 ms). The column list is what the login
//! may see (`sys.columns`), the same at both reads.

use super::SqlServerSession;
use super::browse::read;
use crate::driver::catalog::{Catalog, CatalogColumn, DbRoutine, RoutineKind, group_rows};
use crate::driver::dml;
use crate::driver::meta::{
    ColumnInfo, ForeignKeyInfo, IndexInfo, IndexOwner, IndexOwnerKind, TableInfo,
    derive_row_key, non_null_default, sort_indexes,
};
use crate::driver::query::{SqlParam, is_binary};
use crate::driver::sql::{qualified, quote_ident};
use crate::driver::{Dialect, ObjectKind, ObjectRef, RowCount, Session};
use crate::error::{AppError, AppResult, ErrorKind};

/// The column list of the object `o` hashed into its identity (module docs), one text:
/// each column as `<name length>:<name>|<user_type_id>|<max_length>|<precision>|<scale>|
/// <is_nullable>|<collation>|<is_identity>|<is_computed>;`, in `column_id` order. Built with
/// `FOR XML PATH` (no `STRING_AGG` before SQL Server 2017); `.value` gives back the text.
macro_rules! columns_signature {
    () => {
        "ISNULL(CONVERT(nvarchar(max), (SELECT \
         CONVERT(nvarchar(11), DATALENGTH(c.name) / 2) + N':' + c.name \
         + N'|' + CONVERT(nvarchar(11), c.user_type_id) \
         + N'|' + CONVERT(nvarchar(6), c.max_length) \
         + N'|' + CONVERT(nvarchar(3), c.precision) \
         + N'|' + CONVERT(nvarchar(3), c.scale) \
         + N'|' + CONVERT(nvarchar(1), c.is_nullable) \
         + N'|' + ISNULL(c.collation_name, N'') \
         + N'|' + CONVERT(nvarchar(1), c.is_identity) \
         + N'|' + CONVERT(nvarchar(1), c.is_computed) + N';' \
         FROM sys.columns AS c WHERE c.object_id = o.object_id ORDER BY c.column_id \
         FOR XML PATH(''), TYPE).value('.', 'nvarchar(max)')), N'')"
    };
}

/// [`columns_signature!`] as a value, for the tests.
#[cfg(test)]
pub(crate) const COLUMNS_SIGNATURE: &str = columns_signature!();

macro_rules! object_sql {
    ($schema:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT CONVERT(nvarchar(11), o.object_id), SCHEMA_NAME(o.schema_id), o.name, \
             CONVERT(int, CASE o.type WHEN 'V' THEN 1 ELSE 0 END), \
             CONVERT(nvarchar(30), o.create_date, 126), ",
            columns_signature!(),
            " FROM sys.objects AS o \
             WHERE o.schema_id = ",
            $schema,
            " AND o.name = @P1 \
             AND o.type IN ('U', 'V') AND o.is_ms_shipped = 0"
        )
    };
}

/// The table or view `@P1` in the schema `@P2`: id, schema, name, view flag, creation,
/// column signature (module docs, "Table identity").
pub(crate) const OBJECT_SQL: &str = object_sql!("SCHEMA_ID(@P2)");

/// [`OBJECT_SQL`] in the user's default schema.
pub(crate) const OBJECT_DEFAULT_SCHEMA_SQL: &str = object_sql!("SCHEMA_ID()");

macro_rules! columns_sql {
    ($generated:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT TOP (100001) c.name, t.name, bt.name, CONVERT(int, t.is_user_defined), \
             CONVERT(int, t.is_assembly_type), CONVERT(int, c.max_length), \
             CONVERT(int, c.precision), CONVERT(int, c.scale), CONVERT(int, c.is_nullable), \
             CONVERT(int, c.is_identity), CONVERT(int, c.is_computed), CONVERT(int, ",
            $generated,
            "), dc.definition, CONVERT(nvarchar(4000), ep.value) \
             FROM sys.columns AS c \
             JOIN sys.types AS t ON t.user_type_id = c.user_type_id \
             LEFT JOIN sys.types AS bt ON bt.user_type_id = c.system_type_id \
             LEFT JOIN sys.default_constraints AS dc ON dc.object_id = c.default_object_id \
             LEFT JOIN sys.extended_properties AS ep ON ep.class = 1 \
             AND ep.major_id = c.object_id AND ep.minor_id = c.column_id \
             AND ep.name = N'MS_Description' \
             WHERE c.object_id = CONVERT(int, @P1) \
             ORDER BY c.column_id"
        )
    };
}

/// The columns of the object `@P1`, in order (SQL Server 2016 and later: system-versioned
/// period and ledger columns are `generated_always_type` ≠ 0).
pub(crate) const COLUMNS_SQL: &str = columns_sql!("c.generated_always_type");

/// [`COLUMNS_SQL`] before SQL Server 2016, which has no `generated_always_type`.
pub(crate) const COLUMNS_SQL_2012: &str = columns_sql!("0");

/// The first major version with `sys.columns.generated_always_type` (SQL Server 2016).
const GENERATED_ALWAYS_MAJOR: u32 = 13;

/// The indexes of the object `@P1` (not the heap), one row per column: key columns in key
/// order, then the included ones.
pub(crate) const INDEXES_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) i.name, CONVERT(int, i.index_id), CONVERT(int, i.type), \
     CONVERT(int, i.is_unique), CONVERT(int, i.is_primary_key), \
     CONVERT(int, i.is_unique_constraint), CONVERT(int, i.is_disabled), \
     CONVERT(int, i.is_hypothetical), CONVERT(int, i.has_filter), i.filter_definition, \
     c.name, CONVERT(int, ic.is_included_column), CONVERT(int, ic.is_descending_key) \
     FROM sys.indexes AS i \
     LEFT JOIN sys.index_columns AS ic ON ic.object_id = i.object_id \
     AND ic.index_id = i.index_id \
     LEFT JOIN sys.columns AS c ON c.object_id = ic.object_id AND c.column_id = ic.column_id \
     WHERE i.object_id = CONVERT(int, @P1) AND i.index_id > 0 \
     ORDER BY i.index_id, ic.is_included_column, ic.key_ordinal, ic.index_column_id";

/// The foreign keys of the object `@P1` and those that reference it, one row per column
/// pair, in key order.
pub(crate) const FOREIGN_KEYS_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) fk.name, CONVERT(nvarchar(11), fk.object_id), \
     CONVERT(nvarchar(11), fk.parent_object_id), SCHEMA_NAME(pt.schema_id), pt.name, \
     CONVERT(nvarchar(11), fk.referenced_object_id), SCHEMA_NAME(rt.schema_id), rt.name, \
     CONVERT(int, fk.key_index_id), fk.update_referential_action_desc, \
     fk.delete_referential_action_desc, pc.name, rc.name \
     FROM sys.foreign_keys AS fk \
     JOIN sys.objects AS pt ON pt.object_id = fk.parent_object_id \
     JOIN sys.objects AS rt ON rt.object_id = fk.referenced_object_id \
     JOIN sys.foreign_key_columns AS fkc ON fkc.constraint_object_id = fk.object_id \
     JOIN sys.columns AS pc ON pc.object_id = fkc.parent_object_id \
     AND pc.column_id = fkc.parent_column_id \
     JOIN sys.columns AS rc ON rc.object_id = fkc.referenced_object_id \
     AND rc.column_id = fkc.referenced_column_id \
     WHERE fk.parent_object_id = CONVERT(int, @P1) \
     OR fk.referenced_object_id = CONVERT(int, @P1) \
     ORDER BY fk.name, fk.object_id, fkc.constraint_column_id";

macro_rules! catalog_sql {
    ($schema:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT TOP (100001) o.name, CONVERT(int, CASE o.type WHEN 'V' THEN 1 ELSE 0 END), \
             c.name, t.name, bt.name, CONVERT(int, t.is_user_defined), \
             CONVERT(int, c.max_length), CONVERT(int, c.precision), CONVERT(int, c.scale) \
             FROM sys.objects AS o \
             LEFT JOIN sys.columns AS c ON c.object_id = o.object_id \
             LEFT JOIN sys.types AS t ON t.user_type_id = c.user_type_id \
             LEFT JOIN sys.types AS bt ON bt.user_type_id = c.system_type_id \
             WHERE o.schema_id = ",
            $schema,
            " AND o.type IN ('U', 'V') AND o.is_ms_shipped = 0 \
             ORDER BY o.name, c.column_id"
        )
    };
}

/// Tables, views and their columns of the schema `@P1`, in one read.
pub(crate) const CATALOG_SQL: &str = catalog_sql!("SCHEMA_ID(@P1)");

/// [`CATALOG_SQL`] in the user's default schema.
pub(crate) const CATALOG_DEFAULT_SCHEMA_SQL: &str = catalog_sql!("SCHEMA_ID()");

macro_rules! routines_sql {
    ($schema:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT TOP (100001) o.name, o.type, SCHEMA_NAME(o.schema_id) \
             FROM sys.objects AS o \
             WHERE o.schema_id = ",
            $schema,
            " AND o.type IN ('P', 'PC', 'FN', 'IF', 'TF', 'FS', 'FT') \
             AND o.is_ms_shipped = 0 \
             ORDER BY o.name"
        )
    };
}

/// Procedures (`P` T-SQL, `PC` CLR) and functions (`FN` scalar, `IF` inline table, `TF`
/// table, `FS` / `FT` CLR) of the schema `@P1`.
pub(crate) const ROUTINES_SQL: &str = routines_sql!("SCHEMA_ID(@P1)");

/// [`ROUTINES_SQL`] in the user's default schema.
pub(crate) const ROUTINES_DEFAULT_SCHEMA_SQL: &str = routines_sql!("SCHEMA_ID()");

/// The rows of the table `@P1` as its partitions count them (heap or clustered index):
/// kept up to date by the server, but not transactionally exact.
pub(crate) const PARTITION_ROWS_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT SUM(p.rows) FROM sys.partitions AS p \
     WHERE p.object_id = CONVERT(int, @P1) AND p.index_id IN (0, 1)";

/// Every fixed statement of this file, for the tests.
#[cfg(test)]
pub(crate) const ALL_SQL: &[&str] = &[
    OBJECT_SQL,
    OBJECT_DEFAULT_SCHEMA_SQL,
    COLUMNS_SQL,
    COLUMNS_SQL_2012,
    INDEXES_SQL,
    FOREIGN_KEYS_SQL,
    CATALOG_SQL,
    CATALOG_DEFAULT_SCHEMA_SQL,
    ROUTINES_SQL,
    ROUTINES_DEFAULT_SCHEMA_SQL,
    PARTITION_ROWS_SQL,
];

pub(crate) fn unexpected() -> AppError {
    AppError::new(
        ErrorKind::Query,
        "SQL Server sent an unexpected value in a catalog row",
    )
}

pub(crate) fn opt_text(row: &tiberius::Row, i: usize) -> AppResult<Option<String>> {
    row.try_get::<&str, _>(i)
        .map(|v| v.map(String::from))
        .map_err(|_| unexpected())
}

pub(crate) fn text(row: &tiberius::Row, i: usize) -> AppResult<String> {
    opt_text(row, i)?.ok_or_else(unexpected)
}

pub(crate) fn int(row: &tiberius::Row, i: usize) -> AppResult<i32> {
    match row.try_get::<i32, _>(i) {
        Ok(Some(v)) => Ok(v),
        _ => Err(unexpected()),
    }
}

pub(crate) fn opt_int(row: &tiberius::Row, i: usize) -> AppResult<Option<i32>> {
    row.try_get::<i32, _>(i).map_err(|_| unexpected())
}

/// The table or view as the catalog has it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Resolved {
    pub object_id: String,
    pub schema: String,
    pub name: String,
    pub kind: ObjectKind,
    pub created: String,
    /// The column list ([`columns_signature!`]).
    pub columns: String,
}

impl Resolved {
    /// `[schema].[name]`.
    pub(crate) fn qualified(&self) -> String {
        qualified(
            Dialect::SqlServer,
            &ObjectRef {
                schema: Some(self.schema.clone()),
                name: self.name.clone(),
            },
        )
    }

    /// The table's own part of its identity (module docs).
    pub fn identity(&self) -> String {
        let hashed = dml::server_identity_of(&format!("{}\n{}", self.created, self.columns));
        format!("{}:{hashed}", self.object_id)
    }

    /// The object of an [`OBJECT_SQL`] row.
    pub(crate) fn from_row(row: &tiberius::Row) -> AppResult<Resolved> {
        let object_id = text(row, 0)?;
        // Bound again as `CONVERT(int, @P1)`: it must be the integer the server wrote.
        object_id.parse::<i32>().map_err(|_| unexpected())?;
        Ok(Resolved {
            object_id,
            schema: text(row, 1)?,
            name: text(row, 2)?,
            kind: if int(row, 3)? == 1 {
                ObjectKind::View
            } else {
                ObjectKind::Table
            },
            created: text(row, 4)?,
            columns: opt_text(row, 5)?.unwrap_or_default(),
        })
    }
}

/// `NotFound` for `obj`.
fn not_found(obj: &ObjectRef) -> AppError {
    match &obj.schema {
        Some(schema) => crate::driver::meta::object_not_found(schema, &obj.name),
        None => AppError::new(ErrorKind::NotFound, format!("{} not found", obj.name)),
    }
}

/// The statement and parameters that resolve `obj`.
pub(crate) fn object_statement(obj: &ObjectRef) -> (&'static str, Vec<SqlParam>) {
    let name = SqlParam::Text(obj.name.clone());
    match &obj.schema {
        Some(schema) => (OBJECT_SQL, vec![name, SqlParam::Text(schema.clone())]),
        None => (OBJECT_DEFAULT_SCHEMA_SQL, vec![name]),
    }
}

/// Resolves `obj` to the table or view the catalog has (`NotFound` when there is none).
pub(crate) async fn resolve(s: &SqlServerSession, obj: &ObjectRef) -> AppResult<Resolved> {
    let (sql, params) = object_statement(obj);
    let rows = read(s, sql, &params).await?;
    let row = rows.rows.first().ok_or_else(|| not_found(obj))?;
    Resolved::from_row(row)
}

/// A column's type as `sys.columns` and `sys.types` describe it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TypeParts {
    /// `sys.types.name` of the column's type (an alias or CLR type by its own name).
    pub name: String,
    /// The system type under it (`None`: a CLR type, which has none).
    pub system: Option<String>,
    pub user_defined: bool,
    /// Bytes; -1 for `(max)`.
    pub max_length: i32,
    pub precision: i32,
    pub scale: i32,
}

/// The type in full: `nvarchar(50)` (`max_length / 2`), `varbinary(max)`, `decimal(12,2)`,
/// `datetime2(3)`; an alias or CLR type by its name; `timestamp` as `rowversion`.
pub(crate) fn type_name(t: &TypeParts) -> String {
    if t.user_defined {
        return t.name.clone();
    }
    let length = |chars: i32| {
        if t.max_length == -1 {
            format!("{}(max)", t.name)
        } else {
            format!("{}({chars})", t.name)
        }
    };
    match t.name.as_str() {
        "varchar" | "char" | "varbinary" | "binary" => length(t.max_length),
        "nvarchar" | "nchar" => length(t.max_length / 2),
        "decimal" | "numeric" => format!("{}({},{})", t.name, t.precision, t.scale),
        "datetime2" | "time" | "datetimeoffset" => format!("{}({})", t.name, t.scale),
        "timestamp" => "rowversion".into(),
        _ => t.name.clone(),
    }
}

/// The system type without its modifier (`nvarchar`, `decimal`; an alias's base type; a
/// CLR type by its own name; `rowversion`).
pub(crate) fn base_type(t: &TypeParts) -> String {
    match t.system.as_deref().unwrap_or(&t.name) {
        "timestamp" => "rowversion".into(),
        other => other.to_string(),
    }
}

/// A default as SQL Server stores it, without the parentheses it adds around it:
/// `((0))` → `0`, `(getdate())` → `getdate()`, `(N'a)b')` → `N'a)b'`.
pub(crate) fn strip_default(definition: &str) -> String {
    let mut d = definition.trim();
    while d.starts_with('(') && d.ends_with(')') && closes_at_end(d) {
        d = d[1..d.len() - 1].trim();
    }
    d.to_string()
}

/// Whether the `(` that starts `d` is closed by its last character (strings and `[names]`
/// skipped).
fn closes_at_end(d: &str) -> bool {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let last = d.char_indices().last().map(|(i, _)| i).unwrap_or(0);
    let mut chars = d.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    // A doubled quote stays inside.
                    if chars.peek().is_some_and(|&(_, n)| n == q) {
                        chars.next();
                    } else {
                        quote = None;
                    }
                }
            }
            None => match c {
                '\'' => quote = Some('\''),
                '"' => quote = Some('"'),
                '[' => quote = Some(']'),
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return i == last;
                    }
                }
                _ => {}
            },
        }
    }
    false
}

/// One row of [`COLUMNS_SQL`].
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct ColumnRow {
    pub name: String,
    pub ty: TypeParts,
    pub assembly: bool,
    pub nullable: bool,
    pub identity: bool,
    pub computed: bool,
    /// `generated_always_type`: period start / end, ledger columns.
    pub generated_always: bool,
    pub default: Option<String>,
    pub comment: Option<String>,
}

fn column_row(row: &tiberius::Row) -> AppResult<ColumnRow> {
    Ok(ColumnRow {
        name: text(row, 0)?,
        ty: TypeParts {
            name: text(row, 1)?,
            system: opt_text(row, 2)?,
            user_defined: int(row, 3)? == 1,
            max_length: int(row, 5)?,
            precision: int(row, 6)?,
            scale: int(row, 7)?,
        },
        assembly: int(row, 4)? == 1,
        nullable: int(row, 8)? == 1,
        identity: int(row, 9)? == 1,
        computed: int(row, 10)? == 1,
        generated_always: int(row, 11)? != 0,
        default: opt_text(row, 12)?,
        comment: opt_text(row, 13)?,
    })
}

/// A column of `TableInfo` from its catalog row.
pub(crate) fn column_info(c: ColumnRow) -> ColumnInfo {
    let base = base_type(&c.ty);
    ColumnInfo {
        type_name: type_name(&c.ty),
        binary: c.assembly || is_binary(Dialect::SqlServer, &base),
        generated: c.computed || c.generated_always || base == "rowversion",
        base_type: base,
        name: c.name,
        nullable: c.nullable,
        default: non_null_default(c.default.as_deref().map(strip_default)),
        auto_increment: c.identity,
        comment: c.comment,
    }
}

/// `sys.indexes.type` values.
const CLUSTERED: i32 = 1;
const NONCLUSTERED: i32 = 2;
const CLUSTERED_COLUMNSTORE: i32 = 5;
const NONCLUSTERED_COLUMNSTORE: i32 = 6;

/// One row of [`INDEXES_SQL`].
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct IndexRow {
    pub name: String,
    pub index_id: i32,
    pub kind: i32,
    pub unique: bool,
    pub primary: bool,
    pub unique_constraint: bool,
    pub disabled: bool,
    pub hypothetical: bool,
    pub filter: Option<String>,
    /// `None`: an index without columns in `sys.index_columns`.
    pub column: Option<String>,
    pub included: bool,
    pub descending: bool,
}

pub(crate) fn index_row(row: &tiberius::Row) -> AppResult<IndexRow> {
    Ok(IndexRow {
        name: text(row, 0)?,
        index_id: int(row, 1)?,
        kind: int(row, 2)?,
        unique: int(row, 3)? == 1,
        primary: int(row, 4)? == 1,
        unique_constraint: int(row, 5)? == 1,
        disabled: int(row, 6)? == 1,
        hypothetical: int(row, 7)? == 1,
        filter: if int(row, 8)? == 1 {
            opt_text(row, 9)?
        } else {
            None
        },
        column: opt_text(row, 10)?,
        included: opt_int(row, 11)? == Some(1),
        descending: opt_int(row, 12)? == Some(1),
    })
}

/// One index of the table, its rows gathered.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Index {
    pub info: IndexInfo,
    pub index_id: i32,
    /// May identify a row: unique, enabled, not hypothetical, not filtered, a B-tree.
    pub candidate: bool,
}

/// `[a], [b] DESC`.
fn column_list(columns: &[(String, bool)]) -> String {
    columns
        .iter()
        .map(|(name, desc)| {
            let q = quote_ident(Dialect::SqlServer, name);
            if *desc { format!("{q} DESC") } else { q }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The statement that creates an index like `first`'s (`None` for the kinds it does not
/// write: XML, spatial, hash).
fn index_definition(
    first: &IndexRow,
    table: &str,
    keys: &[(String, bool)],
    included: &[String],
) -> Option<String> {
    let name = quote_ident(Dialect::SqlServer, &first.name);
    let clustering = match first.kind {
        CLUSTERED => "CLUSTERED",
        NONCLUSTERED => "NONCLUSTERED",
        CLUSTERED_COLUMNSTORE => {
            return Some(format!("CREATE CLUSTERED COLUMNSTORE INDEX {name} ON {table}"));
        }
        NONCLUSTERED_COLUMNSTORE => {
            let mut all: Vec<(String, bool)> = keys.to_vec();
            all.extend(included.iter().map(|c| (c.clone(), false)));
            let mut out = format!(
                "CREATE NONCLUSTERED COLUMNSTORE INDEX {name} ON {table} ({})",
                column_list(&all)
            );
            if let Some(filter) = &first.filter {
                out.push_str(&format!(" WHERE {filter}"));
            }
            return Some(out);
        }
        _ => return None,
    };
    if first.primary || first.unique_constraint {
        let constraint = if first.primary { "PRIMARY KEY" } else { "UNIQUE" };
        return Some(format!(
            "ALTER TABLE {table} ADD CONSTRAINT {name} {constraint} {clustering} ({})",
            column_list(keys)
        ));
    }
    let mut out = format!(
        "CREATE {}{clustering} INDEX {name} ON {table} ({})",
        if first.unique { "UNIQUE " } else { "" },
        column_list(keys)
    );
    if !included.is_empty() {
        let names: Vec<String> = included
            .iter()
            .map(|c| quote_ident(Dialect::SqlServer, c))
            .collect();
        out.push_str(&format!(" INCLUDE ({})", names.join(", ")));
    }
    if let Some(filter) = &first.filter {
        out.push_str(&format!(" WHERE {filter}"));
    }
    Some(out)
}

/// Gathers the rows of [`INDEXES_SQL`] (ordered by index) into indexes of `table`
/// (`[schema].[name]`).
pub(crate) fn build_indexes(rows: Vec<IndexRow>, table: &str) -> Vec<Index> {
    let mut groups: Vec<Vec<IndexRow>> = Vec::new();
    for row in rows {
        match groups.last_mut() {
            Some(g) if g[0].index_id == row.index_id => g.push(row),
            _ => groups.push(vec![row]),
        }
    }
    groups
        .into_iter()
        .map(|g| {
            let first = &g[0];
            let columnstore = matches!(first.kind, CLUSTERED_COLUMNSTORE | NONCLUSTERED_COLUMNSTORE);
            let keys: Vec<(String, bool)> = g
                .iter()
                .filter(|r| !r.included || columnstore)
                .filter_map(|r| r.column.clone().map(|c| (c, r.descending)))
                .collect();
            let included: Vec<String> = g
                .iter()
                .filter(|r| r.included && !columnstore)
                .filter_map(|r| r.column.clone())
                .collect();
            let definition = index_definition(first, table, &keys, &included);
            let owner = if first.primary {
                Some(IndexOwnerKind::PrimaryKey)
            } else if first.unique_constraint {
                Some(IndexOwnerKind::Unique)
            } else {
                None
            }
            .map(|kind| IndexOwner {
                kind,
                name: first.name.clone(),
                table: None,
            });
            Index {
                candidate: first.unique
                    && !first.disabled
                    && !first.hypothetical
                    && first.filter.is_none()
                    && matches!(first.kind, CLUSTERED | NONCLUSTERED),
                index_id: first.index_id,
                info: IndexInfo {
                    name: first.name.clone(),
                    columns: keys.into_iter().map(|(c, _)| c).collect(),
                    unique: first.unique,
                    primary: first.primary,
                    definition,
                    owner,
                },
            }
        })
        .collect()
}

/// One row of [`FOREIGN_KEYS_SQL`].
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct FkRow {
    pub name: String,
    pub id: String,
    pub parent_id: String,
    pub parent_schema: String,
    pub parent_name: String,
    pub referenced_id: String,
    pub referenced_schema: String,
    pub referenced_name: String,
    /// The index of the referenced table the key uses.
    pub key_index_id: Option<i32>,
    pub on_update: String,
    pub on_delete: String,
    pub column: String,
    pub referenced_column: String,
}

fn fk_row(row: &tiberius::Row) -> AppResult<FkRow> {
    Ok(FkRow {
        name: text(row, 0)?,
        id: text(row, 1)?,
        parent_id: text(row, 2)?,
        parent_schema: text(row, 3)?,
        parent_name: text(row, 4)?,
        referenced_id: text(row, 5)?,
        referenced_schema: text(row, 6)?,
        referenced_name: text(row, 7)?,
        key_index_id: opt_int(row, 8)?,
        on_update: text(row, 9)?,
        on_delete: text(row, 10)?,
        column: text(row, 11)?,
        referenced_column: text(row, 12)?,
    })
}

/// `NO_ACTION` → `NO ACTION`, `SET_NULL` → `SET NULL`…
fn action(desc: &str) -> String {
    desc.replace('_', " ")
}

/// The foreign keys of the table `object_id` from the rows of [`FOREIGN_KEYS_SQL`]
/// (ordered by key), and the keys (of any table, this one included) that reference it:
/// those mark the index of this table they use (`IndexOwnerKind::ForeignKey`), which the
/// server refuses to drop while the key exists.
pub(crate) fn build_foreign_keys(
    rows: &[FkRow],
    object_id: &str,
    indexes: &mut [Index],
) -> Vec<ForeignKeyInfo> {
    let mut groups: Vec<Vec<&FkRow>> = Vec::new();
    for row in rows {
        match groups.last_mut() {
            Some(g) if g[0].id == row.id => g.push(row),
            _ => groups.push(vec![row]),
        }
    }
    let mut out = Vec::new();
    for g in groups {
        let first = g[0];
        if first.referenced_id == object_id
            && let Some(index) = indexes
                .iter_mut()
                .find(|i| Some(i.index_id) == first.key_index_id)
            && index.info.owner.as_ref().is_none_or(|o| o.kind != IndexOwnerKind::ForeignKey)
        {
            index.info.owner = Some(IndexOwner {
                kind: IndexOwnerKind::ForeignKey,
                name: first.name.clone(),
                table: (first.parent_id != object_id).then(|| ObjectRef {
                    schema: Some(first.parent_schema.clone()),
                    name: first.parent_name.clone(),
                }),
            });
        }
        if first.parent_id == object_id {
            out.push(ForeignKeyInfo {
                name: first.name.clone(),
                columns: g.iter().map(|r| r.column.clone()).collect(),
                ref_schema: Some(first.referenced_schema.clone()),
                ref_table: first.referenced_name.clone(),
                ref_columns: g.iter().map(|r| r.referenced_column.clone()).collect(),
                on_update: action(&first.on_update),
                on_delete: action(&first.on_delete),
            });
        }
    }
    out
}

/// Columns, keys, indexes and foreign keys of a table or view.
pub(crate) async fn table_info(s: &SqlServerSession, obj: &ObjectRef) -> AppResult<TableInfo> {
    // The identity first: a change between it and the reads below makes the metadata newer
    // than the identity, never older (a commit is then refused, never let through).
    let resolved = resolve(s, obj).await?;
    let id = [SqlParam::Text(resolved.object_id.clone())];
    let columns_sql = if s.server().major >= GENERATED_ALWAYS_MAJOR {
        COLUMNS_SQL
    } else {
        COLUMNS_SQL_2012
    };
    let columns = read(s, columns_sql, &id)
        .await?
        .rows
        .iter()
        .map(|r| column_row(r).map(column_info))
        .collect::<AppResult<Vec<_>>>()?;
    if columns.is_empty() {
        // Dropped since it was resolved (an object always has a column).
        return Err(not_found(obj));
    }
    let index_rows = read(s, INDEXES_SQL, &id)
        .await?
        .rows
        .iter()
        .map(index_row)
        .collect::<AppResult<Vec<_>>>()?;
    let mut indexes = build_indexes(index_rows, &resolved.qualified());
    let fk_rows = read(s, FOREIGN_KEYS_SQL, &id)
        .await?
        .rows
        .iter()
        .map(fk_row)
        .collect::<AppResult<Vec<_>>>()?;
    let foreign_keys = build_foreign_keys(&fk_rows, &resolved.object_id, &mut indexes);
    Ok(assemble(s.server_identity(), resolved, columns, indexes, foreign_keys))
}

/// The `TableInfo` of what was read.
pub(crate) fn assemble(
    server: Option<&str>,
    resolved: Resolved,
    columns: Vec<ColumnInfo>,
    indexes: Vec<Index>,
    foreign_keys: Vec<ForeignKeyInfo>,
) -> TableInfo {
    let primary_key = indexes
        .iter()
        .find(|i| i.info.primary)
        .map(|i| i.info.columns.clone())
        .unwrap_or_default();
    let row_key = derive_row_key(
        &primary_key,
        indexes.iter().filter(|i| i.candidate).map(|i| &i.info),
        &columns,
    );
    let mut indexes: Vec<IndexInfo> = indexes.into_iter().map(|i| i.info).collect();
    sort_indexes(&mut indexes);
    TableInfo {
        identity: Some(dml::bind_server(server, &resolved.identity())),
        object: ObjectRef {
            schema: Some(resolved.schema),
            name: resolved.name,
        },
        kind: resolved.kind,
        columns,
        primary_key,
        indexes,
        foreign_keys,
        row_key,
        has_rowid: false,
        order_key: Vec::new(),
    }
}

/// The identity of `obj` now (`Session::table_identity`).
pub(crate) async fn table_identity(
    s: &SqlServerSession,
    obj: &ObjectRef,
) -> AppResult<Option<String>> {
    let resolved = resolve(s, obj).await?;
    Ok(Some(dml::bind_server(
        s.server_identity(),
        &resolved.identity(),
    )))
}

/// Tables, views and columns of `schema` in one read.
pub(crate) async fn catalog(s: &SqlServerSession, schema: Option<&str>) -> AppResult<Catalog> {
    let rows = match schema {
        Some(name) => read(s, CATALOG_SQL, &[SqlParam::Text(name.to_string())]).await?,
        None => read(s, CATALOG_DEFAULT_SCHEMA_SQL, &[]).await?,
    };
    let grouped = rows
        .rows
        .iter()
        .map(|r| {
            let kind = if int(r, 1)? == 1 {
                ObjectKind::View
            } else {
                ObjectKind::Table
            };
            let column = match opt_text(r, 2)? {
                Some(name) => Some(CatalogColumn {
                    name,
                    type_name: type_name(&TypeParts {
                        name: text(r, 3)?,
                        system: opt_text(r, 4)?,
                        user_defined: int(r, 5)? == 1,
                        max_length: int(r, 6)?,
                        precision: int(r, 7)?,
                        scale: int(r, 8)?,
                    }),
                }),
                None => None,
            };
            Ok((text(r, 0)?, kind, column))
        })
        .collect::<AppResult<Vec<_>>>()?;
    Ok(group_rows(schema.map(String::from), grouped))
}

/// `P`, `PC` → procedure; the function types → function.
pub(crate) fn routine_kind(object_type: &str) -> Option<RoutineKind> {
    match object_type.trim() {
        "P" | "PC" => Some(RoutineKind::Procedure),
        "FN" | "IF" | "TF" | "FS" | "FT" => Some(RoutineKind::Function),
        _ => None,
    }
}

/// Procedures and functions of `schema`, by name.
pub(crate) async fn list_routines(
    s: &SqlServerSession,
    schema: Option<&str>,
) -> AppResult<Vec<DbRoutine>> {
    let rows = match schema {
        Some(name) => read(s, ROUTINES_SQL, &[SqlParam::Text(name.to_string())]).await?,
        None => read(s, ROUTINES_DEFAULT_SCHEMA_SQL, &[]).await?,
    };
    let mut out = Vec::new();
    for r in &rows.rows {
        let kind = routine_kind(&text(r, 1)?).ok_or_else(unexpected)?;
        out.push(DbRoutine {
            schema: Some(text(r, 2)?),
            name: text(r, 0)?,
            kind,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// The exact count of a table, or of a view up to `cap` rows (`[schema].[name]` quoted).
pub(crate) fn count_sql(table: &str, view_cap: Option<u64>) -> String {
    match view_cap {
        None => format!("SET LOCK_TIMEOUT 5000; SELECT COUNT_BIG(*) FROM {table}"),
        Some(cap) => format!(
            "SET LOCK_TIMEOUT 5000; SELECT COUNT_BIG(*) FROM \
             (SELECT TOP ({cap}) 1 AS x FROM {table}) AS t"
        ),
    }
}

fn first_count(rows: &super::conn::Rows) -> AppResult<Option<i64>> {
    match rows.rows.first() {
        Some(row) => row.try_get::<i64, _>(0).map_err(|_| unexpected()),
        None => Ok(None),
    }
}

/// Rows of a table or view. A table: `sys.partitions` above `exact_threshold`
/// (`Estimate`), else `COUNT_BIG(*)`. A view has no stored count: counted up to
/// `exact_threshold + 1` rows; past it the count is that bound, as an `Estimate` (there are
/// at least that many), so a large view is never read to its end for a number.
pub(crate) async fn count_rows(
    s: &SqlServerSession,
    obj: &ObjectRef,
    exact_threshold: u64,
) -> AppResult<RowCount> {
    let resolved = resolve(s, obj).await?;
    let table = resolved.qualified();
    if resolved.kind == ObjectKind::View {
        let cap = exact_threshold.saturating_add(1);
        let rows = read(s, &count_sql(&table, Some(cap)), &[]).await?;
        let n = first_count(&rows)?.unwrap_or(0).max(0) as u64;
        return Ok(if n > exact_threshold {
            RowCount::Estimate(n)
        } else {
            RowCount::Exact(n)
        });
    }
    let id = [SqlParam::Text(resolved.object_id.clone())];
    let estimate = first_count(&read(s, PARTITION_ROWS_SQL, &id).await?)?;
    if let Some(est) = estimate
        && est.max(0) as u64 > exact_threshold
    {
        return Ok(RowCount::Estimate(est as u64));
    }
    let rows = read(s, &count_sql(&table, None), &[]).await?;
    Ok(RowCount::Exact(first_count(&rows)?.unwrap_or(0).max(0) as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlserver::browse::{CATALOG_LOCK_TIMEOUT_MS, MAX_BROWSE_ROWS};
    use crate::driver::sqlserver::fake::{self, Script};

    fn ty(name: &str, max_length: i32, precision: i32, scale: i32) -> TypeParts {
        TypeParts {
            name: name.into(),
            system: Some(name.into()),
            user_defined: false,
            max_length,
            precision,
            scale,
        }
    }

    #[test]
    fn catalog_reads_are_fixed_bounded_and_compatible() {
        let lock = format!("SET LOCK_TIMEOUT {CATALOG_LOCK_TIMEOUT_MS}; ");
        for sql in ALL_SQL {
            assert!(sql.starts_with(&lock), "{sql}");
            assert!(sql.contains(" FROM sys."), "{sql}");
            for newer in ["STRING_AGG", "TRIM(", "IF EXISTS", "CREATE OR ALTER"] {
                assert!(!sql.contains(newer), "{sql}");
            }
            // Every catalog view schema-qualified.
            for view in [
                "objects", "columns", "types", "indexes", "index_columns", "foreign_keys",
                "foreign_key_columns", "partitions", "default_constraints",
                "extended_properties",
            ] {
                let bare = format!(" {view} AS");
                assert!(!sql.contains(&bare), "{view} unqualified in {sql}");
            }
            // User values only as parameters: no string literal but the fixed ones.
            let literals: Vec<&str> = sql.split('\'').skip(1).step_by(2).collect();
            for l in literals {
                assert!(
                    ["V", "U", "P", "PC", "FN", "IF", "TF", "FS", "FT", "MS_Description"]
                        .contains(&l)
                        // The column signature's separators and its `FOR XML` text read.
                        || (sql.contains(COLUMNS_SIGNATURE)
                            && ["", ":", "|", ";", ".", "nvarchar(max)"].contains(&l)),
                    "{l} in {sql}"
                );
            }
        }
        let top = format!("TOP ({})", MAX_BROWSE_ROWS + 1);
        for sql in [
            COLUMNS_SQL,
            INDEXES_SQL,
            FOREIGN_KEYS_SQL,
            CATALOG_SQL,
            ROUTINES_SQL,
        ] {
            assert!(sql.contains(&top), "{sql}");
        }
        assert!(COLUMNS_SQL.contains("c.generated_always_type"));
        assert!(!COLUMNS_SQL_2012.contains("generated_always_type"));
        for sql in [OBJECT_DEFAULT_SCHEMA_SQL, CATALOG_DEFAULT_SCHEMA_SQL, ROUTINES_DEFAULT_SCHEMA_SQL] {
            assert!(sql.contains("SCHEMA_ID()"), "{sql}");
        }
    }

    #[test]
    fn object_statement_binds_name_and_schema() {
        let (sql, params) = object_statement(&ObjectRef {
            schema: Some("we]ird".into()),
            name: "t'x".into(),
        });
        assert_eq!(sql, OBJECT_SQL);
        assert_eq!(
            params,
            vec![SqlParam::Text("t'x".into()), SqlParam::Text("we]ird".into())]
        );
        let (sql, params) = object_statement(&ObjectRef {
            schema: None,
            name: "t".into(),
        });
        assert_eq!(sql, OBJECT_DEFAULT_SCHEMA_SQL);
        assert_eq!(params, vec![SqlParam::Text("t".into())]);
    }

    #[test]
    fn full_type_names() {
        assert_eq!(type_name(&ty("nvarchar", 100, 0, 0)), "nvarchar(50)");
        assert_eq!(type_name(&ty("nvarchar", -1, 0, 0)), "nvarchar(max)");
        assert_eq!(type_name(&ty("nchar", 20, 0, 0)), "nchar(10)");
        assert_eq!(type_name(&ty("varchar", 30, 0, 0)), "varchar(30)");
        assert_eq!(type_name(&ty("varbinary", -1, 0, 0)), "varbinary(max)");
        assert_eq!(type_name(&ty("binary", 16, 0, 0)), "binary(16)");
        assert_eq!(type_name(&ty("decimal", 9, 12, 2)), "decimal(12,2)");
        assert_eq!(type_name(&ty("numeric", 5, 5, 0)), "numeric(5,0)");
        assert_eq!(type_name(&ty("datetime2", 8, 23, 3)), "datetime2(3)");
        assert_eq!(type_name(&ty("time", 5, 16, 7)), "time(7)");
        assert_eq!(type_name(&ty("datetimeoffset", 10, 34, 7)), "datetimeoffset(7)");
        assert_eq!(type_name(&ty("int", 4, 10, 0)), "int");
        assert_eq!(type_name(&ty("float", 8, 53, 0)), "float");
        assert_eq!(type_name(&ty("timestamp", 8, 0, 0)), "rowversion");
        assert_eq!(base_type(&ty("timestamp", 8, 0, 0)), "rowversion");
        assert_eq!(base_type(&ty("nvarchar", 100, 0, 0)), "nvarchar");
        // An alias keeps its name, its base is the system type under it.
        let alias = TypeParts {
            name: "phone".into(),
            system: Some("varchar".into()),
            user_defined: true,
            max_length: 20,
            ..TypeParts::default()
        };
        assert_eq!(type_name(&alias), "phone");
        assert_eq!(base_type(&alias), "varchar");
        // `sysname` is a system type over nvarchar.
        let sysname = TypeParts {
            name: "sysname".into(),
            system: Some("nvarchar".into()),
            max_length: 256,
            ..TypeParts::default()
        };
        assert_eq!(type_name(&sysname), "sysname");
        assert_eq!(base_type(&sysname), "nvarchar");
        // A CLR type has no system type under it.
        let geo = TypeParts {
            name: "geography".into(),
            system: None,
            max_length: -1,
            ..TypeParts::default()
        };
        assert_eq!(type_name(&geo), "geography");
        assert_eq!(base_type(&geo), "geography");
    }

    #[test]
    fn defaults_lose_the_server_parentheses() {
        assert_eq!(strip_default("((0))"), "0");
        assert_eq!(strip_default("(getdate())"), "getdate()");
        assert_eq!(strip_default("(N'abc')"), "N'abc'");
        assert_eq!(strip_default("(N'a)b')"), "N'a)b'");
        assert_eq!(strip_default("(N'it''s)')"), "N'it''s)'");
        assert_eq!(strip_default("((1)+(2))"), "(1)+(2)");
        assert_eq!(strip_default("(1)+(2)"), "(1)+(2)");
        assert_eq!(strip_default("([dbo].[f]())"), "[dbo].[f]()");
        assert_eq!(strip_default("(NULL)"), "NULL");
        assert_eq!(strip_default("0"), "0");
    }

    #[test]
    fn column_mapping() {
        let col = |name: &str, t: TypeParts| ColumnRow {
            name: name.into(),
            ty: t,
            nullable: true,
            ..ColumnRow::default()
        };
        let id = column_info(ColumnRow {
            identity: true,
            nullable: false,
            ..col("id", ty("int", 4, 10, 0))
        });
        assert!(id.auto_increment && !id.generated && !id.nullable);
        let computed = column_info(ColumnRow {
            computed: true,
            ..col("total", ty("decimal", 9, 12, 2))
        });
        assert!(computed.generated && !computed.auto_increment);
        let version = column_info(col("v", ty("timestamp", 8, 0, 0)));
        assert!(version.generated && version.binary);
        assert_eq!(version.type_name, "rowversion");
        let period = column_info(ColumnRow {
            generated_always: true,
            ..col("valid_from", ty("datetime2", 8, 27, 7))
        });
        assert!(period.generated);
        let geo = column_info(ColumnRow {
            assembly: true,
            ..col(
                "g",
                TypeParts {
                    name: "my_clr".into(),
                    user_defined: true,
                    ..TypeParts::default()
                },
            )
        });
        assert!(geo.binary);
        let d = column_info(ColumnRow {
            default: Some("((0))".into()),
            comment: Some("Note".into()),
            ..col("n", ty("int", 4, 10, 0))
        });
        assert_eq!(d.default.as_deref(), Some("0"));
        assert_eq!(d.comment.as_deref(), Some("Note"));
        let null_default = column_info(ColumnRow {
            default: Some("(NULL)".into()),
            ..col("n", ty("int", 4, 10, 0))
        });
        assert_eq!(null_default.default, None);
        let text = column_info(col("s", ty("nvarchar", 100, 0, 0)));
        assert!(!text.binary && !text.generated);
        assert_eq!(text.base_type, "nvarchar");
    }

    fn idx(name: &str, id: i32, column: &str) -> IndexRow {
        IndexRow {
            name: name.into(),
            index_id: id,
            kind: NONCLUSTERED,
            column: Some(column.into()),
            ..IndexRow::default()
        }
    }

    #[test]
    fn indexes_definitions_and_candidates() {
        let rows = vec![
            IndexRow {
                primary: true,
                unique: true,
                kind: CLUSTERED,
                ..idx("pk_t", 1, "a")
            },
            IndexRow {
                primary: true,
                unique: true,
                kind: CLUSTERED,
                descending: true,
                ..idx("pk_t", 1, "b")
            },
            IndexRow {
                unique: true,
                ..idx("ix_code", 2, "code")
            },
            IndexRow {
                included: true,
                unique: true,
                ..idx("ix_code", 2, "name")
            },
            IndexRow {
                unique: true,
                filter: Some("([code] IS NOT NULL)".into()),
                ..idx("ix_filtered", 3, "code")
            },
            IndexRow {
                unique: true,
                disabled: true,
                ..idx("ix_off", 4, "code")
            },
            IndexRow {
                unique: true,
                unique_constraint: true,
                ..idx("uq_name", 5, "name")
            },
            IndexRow {
                kind: NONCLUSTERED_COLUMNSTORE,
                ..idx("cs", 6, "a")
            },
            IndexRow {
                kind: NONCLUSTERED_COLUMNSTORE,
                included: true,
                ..idx("cs", 6, "b")
            },
            IndexRow {
                kind: 4,
                ..idx("sp", 7, "g")
            },
        ];
        let built = build_indexes(rows, "[s].[t]");
        let by = |n: &str| built.iter().find(|i| i.info.name == n).unwrap();
        let pk = by("pk_t");
        assert_eq!(pk.info.columns, ["a", "b"]);
        assert_eq!(
            pk.info.definition.as_deref(),
            Some("ALTER TABLE [s].[t] ADD CONSTRAINT [pk_t] PRIMARY KEY CLUSTERED ([a], [b] DESC)")
        );
        assert_eq!(pk.info.owner.as_ref().unwrap().kind, IndexOwnerKind::PrimaryKey);
        let code = by("ix_code");
        assert_eq!(code.info.columns, ["code"], "included columns are not key columns");
        assert_eq!(
            code.info.definition.as_deref(),
            Some("CREATE UNIQUE NONCLUSTERED INDEX [ix_code] ON [s].[t] ([code]) INCLUDE ([name])")
        );
        assert!(code.candidate);
        assert_eq!(
            by("ix_filtered").info.definition.as_deref(),
            Some(
                "CREATE UNIQUE NONCLUSTERED INDEX [ix_filtered] ON [s].[t] ([code]) \
                 WHERE ([code] IS NOT NULL)"
            )
        );
        assert!(!by("ix_filtered").candidate);
        assert!(!by("ix_off").candidate);
        let uq = by("uq_name");
        assert!(uq.candidate);
        assert_eq!(
            uq.info.definition.as_deref(),
            Some("ALTER TABLE [s].[t] ADD CONSTRAINT [uq_name] UNIQUE NONCLUSTERED ([name])")
        );
        assert!(uq.info.owner.as_ref().unwrap().drops_with_constraint());
        let cs = by("cs");
        assert_eq!(cs.info.columns, ["a", "b"]);
        assert_eq!(
            cs.info.definition.as_deref(),
            Some("CREATE NONCLUSTERED COLUMNSTORE INDEX [cs] ON [s].[t] ([a], [b])")
        );
        assert!(!cs.candidate);
        assert_eq!(by("sp").info.definition, None);
    }

    fn fk(name: &str, id: &str, parent: &str, referenced: &str, col: &str, rcol: &str) -> FkRow {
        FkRow {
            name: name.into(),
            id: id.into(),
            parent_id: parent.into(),
            parent_schema: "s".into(),
            parent_name: format!("t{parent}"),
            referenced_id: referenced.into(),
            referenced_schema: "s".into(),
            referenced_name: format!("t{referenced}"),
            key_index_id: Some(1),
            on_update: "NO_ACTION".into(),
            on_delete: "SET_NULL".into(),
            column: col.into(),
            referenced_column: rcol.into(),
        }
    }

    #[test]
    fn foreign_keys_and_the_index_they_hold() {
        let rows = vec![
            fk("fk_a", "10", "1", "2", "x", "a"),
            fk("fk_a", "10", "1", "2", "y", "b"),
            FkRow {
                on_update: "CASCADE".into(),
                on_delete: "SET_DEFAULT".into(),
                ..fk("fk_child", "11", "3", "1", "p", "id")
            },
        ];
        let mut indexes = build_indexes(
            vec![IndexRow {
                primary: true,
                unique: true,
                kind: CLUSTERED,
                ..idx("pk", 1, "id")
            }],
            "[s].[t1]",
        );
        let keys = build_foreign_keys(&rows, "1", &mut indexes);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].name, "fk_a");
        assert_eq!(keys[0].columns, ["x", "y"]);
        assert_eq!(keys[0].ref_columns, ["a", "b"]);
        assert_eq!(keys[0].ref_table, "t2");
        assert_eq!(keys[0].ref_schema.as_deref(), Some("s"));
        assert_eq!(keys[0].on_update, "NO ACTION");
        assert_eq!(keys[0].on_delete, "SET NULL");
        // The referencing key of another table holds the primary index.
        let owner = indexes[0].info.owner.as_ref().unwrap();
        assert_eq!(owner.kind, IndexOwnerKind::ForeignKey);
        assert_eq!(owner.name, "fk_child");
        assert_eq!(owner.table.as_ref().unwrap().name, "t3");
        // A self-reference: the table is the index's own.
        let mut indexes = build_indexes(vec![IndexRow { unique: true, ..idx("u", 1, "id") }], "[s].[t1]");
        let keys = build_foreign_keys(&[fk("fk_self", "12", "1", "1", "p", "id")], "1", &mut indexes);
        assert_eq!(keys.len(), 1);
        assert_eq!(indexes[0].info.owner.as_ref().unwrap().table, None);
    }

    fn resolved(kind: ObjectKind) -> Resolved {
        Resolved {
            object_id: "245575913".into(),
            schema: "s".into(),
            name: "t".into(),
            kind,
            created: "2026-12-19T10:00:00.123".into(),
            columns: "2:id|56|4|10|0|0||1|0;".into(),
        }
    }

    /// #791 / review of #944: the identity moves with the creation and with any change of
    /// the column list (a rename swap, a retype), never with the object id alone.
    #[test]
    fn identity_hashes_creation_and_columns() {
        let base = resolved(ObjectKind::Table);
        let id = base.identity();
        assert!(id.starts_with("245575913:"), "{id}");
        assert_eq!(id.len(), "245575913:".len() + 64);
        let changed = |f: &dyn Fn(&mut Resolved)| {
            let mut r = base.clone();
            f(&mut r);
            r.identity()
        };
        assert_ne!(changed(&|r| r.created = "2026-12-19T10:00:00.127".into()), id);
        assert_ne!(changed(&|r| r.columns = "2:id|56|4|10|0|1||1|0;".into()), id);
        assert_ne!(changed(&|r| r.columns.clear()), id);
        assert_eq!(changed(&|r| r.name = "other".into()), id, "the name is the guard's object");
        // Every listed property is in the signature, in column order.
        for part in [
            "DATALENGTH(c.name)", "c.user_type_id", "c.max_length", "c.precision", "c.scale",
            "c.is_nullable", "c.collation_name", "c.is_identity", "c.is_computed",
            "ORDER BY c.column_id",
        ] {
            assert!(COLUMNS_SIGNATURE.contains(part), "{part}");
        }
        assert!(!OBJECT_SQL.contains("modify_date"));
        assert!(OBJECT_SQL.contains(COLUMNS_SIGNATURE) && OBJECT_DEFAULT_SCHEMA_SQL.contains(COLUMNS_SIGNATURE));
    }

    #[test]
    fn row_key_identity_and_read_only() {
        let col = |name: &str, nullable: bool| {
            column_info(ColumnRow {
                name: name.into(),
                ty: ty("int", 4, 10, 0),
                nullable,
                ..ColumnRow::default()
            })
        };
        // No primary key: the unique index on NOT NULL columns.
        let indexes = build_indexes(
            vec![
                IndexRow { unique: true, ..idx("a_nullable", 2, "n") },
                IndexRow { unique: true, ..idx("b_code", 3, "code") },
                IndexRow { unique: true, filter: Some("([x]>(0))".into()), ..idx("a_filtered", 4, "code") },
            ],
            "[s].[t]",
        );
        let info = assemble(
            Some("srv"),
            resolved(ObjectKind::Table),
            vec![col("n", true), col("code", false)],
            indexes,
            Vec::new(),
        );
        assert_eq!(info.row_key, Some(vec!["code".to_string()]));
        assert!(info.editable());
        let own = resolved(ObjectKind::Table).identity();
        assert_eq!(info.identity, Some(format!("srv/{own}")));
        assert_eq!(info.object.schema.as_deref(), Some("s"));
        // A heap: no key.
        let heap = assemble(None, resolved(ObjectKind::Table), vec![col("n", false)], Vec::new(), Vec::new());
        assert_eq!(heap.row_key, None);
        assert!(!heap.editable());
        assert_eq!(heap.identity, Some(format!("/{own}")));
        // A view is never editable.
        let view = assemble(None, resolved(ObjectKind::View), vec![col("n", false)], Vec::new(), Vec::new());
        assert!(!view.editable());
    }

    #[test]
    fn routine_kinds() {
        for t in ["P ", "PC"] {
            assert_eq!(routine_kind(t), Some(RoutineKind::Procedure));
        }
        for t in ["FN", "IF", "TF", "FS", "FT"] {
            assert_eq!(routine_kind(t), Some(RoutineKind::Function));
        }
        assert_eq!(routine_kind("U "), None);
    }

    #[test]
    fn counts_quote_the_resolved_names() {
        let table = resolved(ObjectKind::Table);
        let table = Resolved {
            name: "we]ird".into(),
            ..table
        }
        .qualified();
        assert_eq!(table, "[s].[we]]ird]");
        assert_eq!(
            count_sql(&table, None),
            "SET LOCK_TIMEOUT 5000; SELECT COUNT_BIG(*) FROM [s].[we]]ird]"
        );
        assert_eq!(
            count_sql(&table, Some(1001)),
            "SET LOCK_TIMEOUT 5000; SELECT COUNT_BIG(*) FROM \
             (SELECT TOP (1001) 1 AS x FROM [s].[we]]ird]) AS t"
        );
    }

    /// A table the catalog does not have is `NotFound`, after one read whose name and
    /// schema are bound values.
    #[tokio::test]
    async fn a_missing_table_is_not_found() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer(), fake::done_answer()]);
        let obj = ObjectRef {
            schema: Some("dbo".into()),
            name: "nope".into(),
        };
        let e = table_info(&session, &obj).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert_eq!(e.message, "dbo.nope not found");
        let e = table_identity(&session, &obj).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let received = script.finish().await;
        assert_eq!(received.len(), 2);
        let utf16: Vec<u8> = "nope".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let statement: Vec<u8> = OBJECT_SQL.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let payload = &received[0].1;
        let find = |needle: &[u8]| payload.windows(needle.len()).position(|w| w == needle);
        assert!(find(&utf16).unwrap() > find(&statement).unwrap());
        assert!(!session.conn_is_lost());
    }

    #[tokio::test]
    async fn empty_catalog_and_routines() {
        let (session, server) = fake::session().await;
        let script = Script::run(server, vec![fake::done_answer(), fake::done_answer()]);
        let c = catalog(&session, Some("dbo")).await.unwrap();
        assert_eq!(c.schema.as_deref(), Some("dbo"));
        assert!(c.tables.is_empty());
        assert!(list_routines(&session, None).await.unwrap().is_empty());
        script.finish().await;
    }
}
