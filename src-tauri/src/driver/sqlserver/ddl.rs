//! `CREATE TABLE` rebuilt from the catalog, and stored view definitions (plan Task 12).
//!
//! A view (or any module) answers its definition as SQL Server stored it
//! (`sys.sql_modules.definition`, the text of its `CREATE VIEW`), unchanged. An encrypted
//! module (`WITH ENCRYPTION`) has no readable definition: the answer is a comment that says
//! so, never a rebuilt text; so is a definition the login may not see (no `VIEW DEFINITION`).
//!
//! A table is read from the catalog into a [`TableDefinition`], then written by
//! [`render_create_table`] (pure): identifiers in brackets (`]` doubled), one column per
//! line, every statement ended by `;` and followed by a `GO` line. It writes:
//!
//! - columns: full type (an alias or CLR type by its schema-qualified name), `COLLATE` when
//!   it differs from the database's, `SPARSE`, `IDENTITY(seed, increment)`, `ROWGUIDCOL`,
//!   `NULL` / `NOT NULL`, the `DEFAULT` with its constraint name; a computed column as
//!   `AS <definition> [PERSISTED] [NOT NULL]`;
//! - the primary key and unique constraints (named, `CLUSTERED` / `NONCLUSTERED`, key
//!   order and `DESC`), check constraints and foreign keys (named, `ON DELETE` / `ON
//!   UPDATE`), inside the `CREATE TABLE`;
//! - the other indexes after it: unique or not, clustered or not, `INCLUDE`, filter,
//!   columnstore;
//! - what is disabled stays disabled: `ALTER INDEX … DISABLE`, `ALTER TABLE … NOCHECK
//!   CONSTRAINT` for a check or foreign key.
//!
//! Definitions (defaults, checks, computed columns, filters) are the server's own text, as
//! stored. What it does not reproduce (a comment at the top of the script names the ones
//! the table uses, where the catalog shows them):
//!
//! - storage: filegroups, partition schemes (partitioning), `TEXTIMAGE_ON`, `FILESTREAM`,
//!   data compression, fill factor and the other index options (`PAD_INDEX`,
//!   `IGNORE_DUP_KEY`, `STATISTICS_NORECOMPUTE`, lock options);
//! - system-versioned (temporal) tables: `PERIOD FOR SYSTEM_TIME`, `GENERATED ALWAYS`
//!   columns (written as ordinary columns), `SYSTEM_VERSIONING` and its history table;
//!   ledger tables;
//! - memory-optimized tables and their hash indexes; XML and spatial indexes; full-text
//!   indexes; statistics;
//! - `NOT FOR REPLICATION`, constraints created `WITH NOCHECK` (untrusted ones are written
//!   as checked), typed `xml` columns (their schema collection), column-set columns,
//!   masked and encrypted columns (Always Encrypted), descriptions (`MS_Description`),
//!   triggers, permissions, the indexes of an indexed view;
//! - definitions the login may not see (no `VIEW DEFINITION`): those defaults, checks and
//!   computed columns are left out, and the comment at the top names them.
//!
//! Every read is a fixed text over schema-qualified `sys.` catalog views, compatible with
//! SQL Server 2012 and Azure SQL Database, through `browse::read` (`SET LOCK_TIMEOUT`, at
//! most `MAX_BROWSE_ROWS` rows, bounded by `BROWSE_TIMEOUT`, `sp_executesql`): the object
//! is resolved first (`meta::resolve`, `NotFound` when there is none) and its `object_id`
//! bound as text (`CONVERT(int, @P1)`) in the reads that follow; a table dropped between
//! two of them answers `NotFound`.

use super::SqlServerSession;
use super::browse::read;
use super::meta::{self, Resolved, TypeParts, int, opt_int, opt_text, text};
use crate::driver::query::SqlParam;
use crate::driver::sql::quote_ident;
use crate::driver::{Dialect, ObjectKind, ObjectRef};
use crate::error::{AppError, AppResult};

/// The stored definition of the module `@P1`, and whether it is encrypted.
pub(crate) const MODULE_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (1) m.definition, CONVERT(int, OBJECTPROPERTY(o.object_id, 'IsEncrypted')) \
     FROM sys.objects AS o \
     LEFT JOIN sys.sql_modules AS m ON m.object_id = o.object_id \
     WHERE o.object_id = CONVERT(int, @P1)";

macro_rules! table_sql {
    ($temporal:literal, $memory:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT TOP (1) (SELECT d.collation_name FROM sys.databases AS d \
             WHERE d.database_id = DB_ID()), \
             CONVERT(int, CASE WHEN ds.type = 'PS' THEN 1 ELSE 0 END), \
             CONVERT(int, ",
            $temporal,
            "), CONVERT(int, ",
            $memory,
            ") FROM sys.tables AS t \
             LEFT JOIN sys.indexes AS i ON i.object_id = t.object_id AND i.index_id IN (0, 1) \
             LEFT JOIN sys.data_spaces AS ds ON ds.data_space_id = i.data_space_id \
             WHERE t.object_id = CONVERT(int, @P1)"
        )
    };
}

/// The database's collation, and whether the table `@P1` is partitioned, temporal
/// (`temporal_type`, SQL Server 2016 and later) or memory-optimized (2014 and later).
pub(crate) const TABLE_SQL: &str = table_sql!("t.temporal_type", "t.is_memory_optimized");

/// [`TABLE_SQL`] on SQL Server 2014 (no `temporal_type`).
pub(crate) const TABLE_SQL_2014: &str = table_sql!("0", "t.is_memory_optimized");

/// [`TABLE_SQL`] on SQL Server 2012 (neither column).
pub(crate) const TABLE_SQL_2012: &str = table_sql!("0", "0");

macro_rules! columns_sql {
    ($generated:literal) => {
        concat!(
            "SET LOCK_TIMEOUT 5000; \
             SELECT TOP (100001) c.name, t.name, SCHEMA_NAME(t.schema_id), \
             CONVERT(int, t.is_user_defined), CONVERT(int, c.max_length), \
             CONVERT(int, c.precision), CONVERT(int, c.scale), CONVERT(int, c.is_nullable), \
             c.collation_name, CONVERT(int, c.is_sparse), CONVERT(int, c.is_rowguidcol), \
             CONVERT(int, c.is_identity), CONVERT(nvarchar(40), ic.seed_value), \
             CONVERT(nvarchar(40), ic.increment_value), CONVERT(int, c.is_computed), \
             cc.definition, CONVERT(int, cc.is_persisted), dc.name, dc.definition, \
             CONVERT(int, ",
            $generated,
            ") FROM sys.columns AS c \
             JOIN sys.types AS t ON t.user_type_id = c.user_type_id \
             LEFT JOIN sys.identity_columns AS ic ON ic.object_id = c.object_id \
             AND ic.column_id = c.column_id \
             LEFT JOIN sys.computed_columns AS cc ON cc.object_id = c.object_id \
             AND cc.column_id = c.column_id \
             LEFT JOIN sys.default_constraints AS dc ON dc.object_id = c.default_object_id \
             WHERE c.object_id = CONVERT(int, @P1) \
             ORDER BY c.column_id"
        )
    };
}

/// The columns of the table `@P1`, in order, with what their definition needs.
pub(crate) const COLUMNS_SQL: &str = columns_sql!("c.generated_always_type");

/// [`COLUMNS_SQL`] before SQL Server 2016 (no `generated_always_type`).
pub(crate) const COLUMNS_SQL_2012: &str = columns_sql!("0");

/// The indexes of the table `@P1` (not the heap), one row per column: key columns in key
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

/// The check constraints of the table `@P1`, by name.
pub(crate) const CHECKS_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) k.name, k.definition, CONVERT(int, k.is_disabled) \
     FROM sys.check_constraints AS k \
     WHERE k.parent_object_id = CONVERT(int, @P1) \
     ORDER BY k.name";

/// The foreign keys of the table `@P1`, one row per column pair, by name and key order.
pub(crate) const FOREIGN_KEYS_SQL: &str = "SET LOCK_TIMEOUT 5000; \
     SELECT TOP (100001) fk.name, SCHEMA_NAME(rt.schema_id), rt.name, \
     fk.delete_referential_action_desc, fk.update_referential_action_desc, \
     CONVERT(int, fk.is_disabled), pc.name, rc.name \
     FROM sys.foreign_keys AS fk \
     JOIN sys.objects AS rt ON rt.object_id = fk.referenced_object_id \
     JOIN sys.foreign_key_columns AS fkc ON fkc.constraint_object_id = fk.object_id \
     JOIN sys.columns AS pc ON pc.object_id = fkc.parent_object_id \
     AND pc.column_id = fkc.parent_column_id \
     JOIN sys.columns AS rc ON rc.object_id = fkc.referenced_object_id \
     AND rc.column_id = fkc.referenced_column_id \
     WHERE fk.parent_object_id = CONVERT(int, @P1) \
     ORDER BY fk.name, fkc.constraint_column_id";

/// Every fixed statement of this file, for the tests.
#[cfg(test)]
pub(crate) const ALL_SQL: &[&str] = &[
    MODULE_SQL,
    TABLE_SQL,
    TABLE_SQL_2014,
    TABLE_SQL_2012,
    COLUMNS_SQL,
    COLUMNS_SQL_2012,
    INDEXES_SQL,
    CHECKS_SQL,
    FOREIGN_KEYS_SQL,
];

/// The first major versions with `is_memory_optimized` (2014) and `temporal_type` /
/// `generated_always_type` (2016).
const MEMORY_OPTIMIZED_MAJOR: u32 = 12;
const TEMPORAL_MAJOR: u32 = 13;

/// `sys.indexes.type` values.
const CLUSTERED: i32 = 1;
const NONCLUSTERED: i32 = 2;
const CLUSTERED_COLUMNSTORE: i32 = 5;
const NONCLUSTERED_COLUMNSTORE: i32 = 6;

fn q(name: &str) -> String {
    quote_ident(Dialect::SqlServer, name)
}

/// What a column computes, when it is computed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Computed {
    /// As stored, with its parentheses: `([a]*(2))`.
    pub definition: String,
    pub persisted: bool,
}

/// A named `DEFAULT` constraint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DefaultDef {
    pub name: String,
    /// As stored, with its parentheses: `((0))`.
    pub definition: String,
}

/// One column of a [`TableDefinition`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ColumnDef {
    pub name: String,
    /// In full: `nvarchar(50)`, `decimal(12,2)`, `[dbo].[phone]`.
    pub type_name: String,
    pub nullable: bool,
    /// Only when it differs from the database's.
    pub collation: Option<String>,
    pub sparse: bool,
    pub rowguidcol: bool,
    /// `(seed, increment)`, as the server writes them.
    pub identity: Option<(String, String)>,
    pub computed: Option<Computed>,
    pub default: Option<DefaultDef>,
}

/// A primary key or unique constraint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeyDef {
    pub name: String,
    pub primary: bool,
    pub clustered: bool,
    /// Key columns in order, `true` when descending.
    pub columns: Vec<(String, bool)>,
    pub disabled: bool,
}

/// A check constraint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckDef {
    pub name: String,
    /// As stored, with its parentheses: `([qty]>(0))`.
    pub definition: String,
    pub disabled: bool,
}

/// A foreign key.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ForeignKeyDef {
    pub name: String,
    pub columns: Vec<String>,
    pub ref_schema: String,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    /// `NO ACTION`, `CASCADE`, `SET NULL`, `SET DEFAULT`.
    pub on_delete: String,
    pub on_update: String,
    pub disabled: bool,
}

/// What kind of index, for those written after the table.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum IndexKind {
    Clustered,
    Nonclustered,
    ClusteredColumnstore,
    NonclusteredColumnstore,
}

/// An index that is not a constraint.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct IndexDef {
    pub name: String,
    pub kind: IndexKind,
    pub unique: bool,
    pub columns: Vec<(String, bool)>,
    pub included: Vec<String>,
    /// As stored: `([qty]>(0))`.
    pub filter: Option<String>,
    pub disabled: bool,
}

/// A table as the catalog describes it, for [`render_create_table`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TableDefinition {
    pub schema: String,
    pub name: String,
    pub columns: Vec<ColumnDef>,
    /// The primary key first, then the unique constraints.
    pub keys: Vec<KeyDef>,
    pub checks: Vec<CheckDef>,
    pub foreign_keys: Vec<ForeignKeyDef>,
    pub indexes: Vec<IndexDef>,
    /// What the table uses that the script does not reproduce, one line each.
    pub not_reproduced: Vec<String>,
}

/// `[a], [b] DESC`.
fn key_list(columns: &[(String, bool)]) -> String {
    columns
        .iter()
        .map(|(name, desc)| {
            if *desc {
                format!("{} DESC", q(name))
            } else {
                q(name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn name_list(columns: &[String]) -> String {
    columns.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ")
}

fn clustering(clustered: bool) -> &'static str {
    if clustered { "CLUSTERED" } else { "NONCLUSTERED" }
}

fn column_line(c: &ColumnDef) -> String {
    let mut out = q(&c.name);
    if let Some(computed) = &c.computed {
        out.push_str(&format!(" AS {}", computed.definition));
        if computed.persisted {
            out.push_str(" PERSISTED");
            if !c.nullable {
                out.push_str(" NOT NULL");
            }
        }
        return out;
    }
    out.push(' ');
    out.push_str(&c.type_name);
    if let Some(collation) = &c.collation {
        out.push_str(&format!(" COLLATE {collation}"));
    }
    if c.sparse {
        out.push_str(" SPARSE");
    }
    if let Some((seed, increment)) = &c.identity {
        out.push_str(&format!(" IDENTITY({seed}, {increment})"));
    }
    if c.rowguidcol {
        out.push_str(" ROWGUIDCOL");
    }
    out.push_str(if c.nullable { " NULL" } else { " NOT NULL" });
    if let Some(d) = &c.default {
        out.push_str(&format!(" CONSTRAINT {} DEFAULT {}", q(&d.name), d.definition));
    }
    out
}

/// The `CREATE TABLE` script of `t`: comments on what it does not reproduce, the table with
/// its columns and constraints, then the other indexes, then what is disabled; each
/// statement followed by a `GO` line.
pub(crate) fn render_create_table(t: &TableDefinition) -> String {
    let table = format!("{}.{}", q(&t.schema), q(&t.name));
    let mut out = String::new();
    if !t.not_reproduced.is_empty() {
        out.push_str("-- Not reproduced by this script:\n");
        for line in &t.not_reproduced {
            out.push_str(&format!("-- - {line}\n"));
        }
    }
    let mut items: Vec<String> = t.columns.iter().map(column_line).collect();
    for k in &t.keys {
        items.push(format!(
            "CONSTRAINT {} {} {} ({})",
            q(&k.name),
            if k.primary { "PRIMARY KEY" } else { "UNIQUE" },
            clustering(k.clustered),
            key_list(&k.columns)
        ));
    }
    for c in &t.checks {
        items.push(format!("CONSTRAINT {} CHECK {}", q(&c.name), c.definition));
    }
    for fk in &t.foreign_keys {
        items.push(format!(
            "CONSTRAINT {} FOREIGN KEY ({}) REFERENCES {}.{} ({}) ON DELETE {} ON UPDATE {}",
            q(&fk.name),
            name_list(&fk.columns),
            q(&fk.ref_schema),
            q(&fk.ref_table),
            name_list(&fk.ref_columns),
            fk.on_delete,
            fk.on_update
        ));
    }
    out.push_str(&format!("CREATE TABLE {table} (\n    "));
    out.push_str(&items.join(",\n    "));
    out.push_str("\n);\nGO\n");
    for i in &t.indexes {
        let name = q(&i.name);
        let mut s = match i.kind {
            IndexKind::ClusteredColumnstore => {
                format!("CREATE CLUSTERED COLUMNSTORE INDEX {name} ON {table}")
            }
            IndexKind::NonclusteredColumnstore => format!(
                "CREATE NONCLUSTERED COLUMNSTORE INDEX {name} ON {table} ({})",
                key_list(&i.columns)
            ),
            IndexKind::Clustered | IndexKind::Nonclustered => format!(
                "CREATE {}{} INDEX {name} ON {table} ({})",
                if i.unique { "UNIQUE " } else { "" },
                clustering(i.kind == IndexKind::Clustered),
                key_list(&i.columns)
            ),
        };
        if !i.included.is_empty() {
            s.push_str(&format!(" INCLUDE ({})", name_list(&i.included)));
        }
        if let Some(filter) = &i.filter {
            s.push_str(&format!(" WHERE {filter}"));
        }
        out.push_str(&format!("{s};\nGO\n"));
    }
    let disabled_indexes = t
        .keys
        .iter()
        .filter(|k| k.disabled)
        .map(|k| &k.name)
        .chain(t.indexes.iter().filter(|i| i.disabled).map(|i| &i.name));
    for name in disabled_indexes {
        out.push_str(&format!("ALTER INDEX {} ON {table} DISABLE;\nGO\n", q(name)));
    }
    let disabled_constraints = t
        .checks
        .iter()
        .filter(|c| c.disabled)
        .map(|c| &c.name)
        .chain(t.foreign_keys.iter().filter(|f| f.disabled).map(|f| &f.name));
    for name in disabled_constraints {
        out.push_str(&format!(
            "ALTER TABLE {table} NOCHECK CONSTRAINT {};\nGO\n",
            q(name)
        ));
    }
    out
}

/// The answer for a module (a view) from its stored definition: the text as stored, or a
/// comment that says why there is none.
pub(crate) fn module_ddl(
    qualified: &str,
    definition: Option<String>,
    encrypted: bool,
) -> String {
    match definition {
        Some(d) if !encrypted => d,
        _ if encrypted => format!(
            "-- {qualified} is encrypted (WITH ENCRYPTION): SQL Server does not give its \
             definition.\n"
        ),
        _ => format!(
            "-- The definition of {qualified} is not visible to this login (it needs the \
             VIEW DEFINITION permission).\n"
        ),
    }
}

/// A collation name the script may write bare (`COLLATE` takes no brackets): letters,
/// digits and `_`, as every SQL Server collation is named.
fn plain_collation(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// One row of [`COLUMNS_SQL`], with the database collation: the column, or the note that
/// says why it is left out.
pub(crate) struct ColumnRow {
    pub name: String,
    pub ty: TypeParts,
    pub type_schema: Option<String>,
    pub nullable: bool,
    pub collation: Option<String>,
    pub sparse: bool,
    pub rowguidcol: bool,
    pub identity: bool,
    pub seed: Option<String>,
    pub increment: Option<String>,
    pub computed: bool,
    pub computed_definition: Option<String>,
    pub persisted: bool,
    pub default_name: Option<String>,
    pub default_definition: Option<String>,
    pub generated_always: bool,
}

fn column_row(row: &tiberius::Row) -> AppResult<ColumnRow> {
    let name = text(row, 1)?;
    Ok(ColumnRow {
        name: text(row, 0)?,
        ty: TypeParts {
            system: Some(name.clone()),
            name,
            user_defined: int(row, 3)? == 1,
            max_length: int(row, 4)?,
            precision: int(row, 5)?,
            scale: int(row, 6)?,
        },
        type_schema: opt_text(row, 2)?,
        nullable: int(row, 7)? == 1,
        collation: opt_text(row, 8)?,
        sparse: int(row, 9)? == 1,
        rowguidcol: int(row, 10)? == 1,
        identity: int(row, 11)? == 1,
        seed: opt_text(row, 12)?,
        increment: opt_text(row, 13)?,
        computed: int(row, 14)? == 1,
        computed_definition: opt_text(row, 15)?,
        persisted: opt_int(row, 16)? == Some(1),
        default_name: opt_text(row, 17)?,
        default_definition: opt_text(row, 18)?,
        generated_always: int(row, 19)? != 0,
    })
}

/// The column of a [`ColumnRow`]; `None` (with a note) for a computed column whose
/// definition the login may not see.
pub(crate) fn column_def(
    c: ColumnRow,
    database_collation: Option<&str>,
    notes: &mut Vec<String>,
) -> Option<ColumnDef> {
    let computed = if c.computed {
        match c.computed_definition {
            Some(definition) => Some(Computed {
                definition,
                persisted: c.persisted,
            }),
            None => {
                notes.push(format!(
                    "computed column {}: its definition is not visible to this login",
                    q(&c.name)
                ));
                return None;
            }
        }
    } else {
        None
    };
    let default = match (c.default_name, c.default_definition) {
        (Some(name), Some(definition)) => Some(DefaultDef { name, definition }),
        (Some(name), None) => {
            notes.push(format!(
                "default {} of {}: its definition is not visible to this login",
                q(&name),
                q(&c.name)
            ));
            None
        }
        _ => None,
    };
    if c.generated_always {
        notes.push(format!(
            "{}: GENERATED ALWAYS (system-versioning or ledger), written as an ordinary column",
            q(&c.name)
        ));
    }
    let type_name = if c.ty.user_defined {
        match &c.type_schema {
            Some(schema) => format!("{}.{}", q(schema), q(&c.ty.name)),
            None => q(&c.ty.name),
        }
    } else {
        meta::type_name(&c.ty)
    };
    let collation = c
        .collation
        .filter(|col| Some(col.as_str()) != database_collation && plain_collation(col));
    Some(ColumnDef {
        name: c.name,
        type_name,
        nullable: c.nullable,
        collation,
        sparse: c.sparse,
        rowguidcol: c.rowguidcol,
        identity: if c.identity {
            Some((
                c.seed.unwrap_or_else(|| "1".into()),
                c.increment.unwrap_or_else(|| "1".into()),
            ))
        } else {
            None
        },
        computed,
        default,
    })
}

/// Gathers the rows of [`INDEXES_SQL`] (ordered by index) into the key constraints and the
/// other indexes; the kinds it does not write become notes.
pub(crate) fn split_indexes(
    rows: Vec<meta::IndexRow>,
    notes: &mut Vec<String>,
) -> (Vec<KeyDef>, Vec<IndexDef>) {
    let mut groups: Vec<Vec<meta::IndexRow>> = Vec::new();
    for row in rows {
        match groups.last_mut() {
            Some(g) if g[0].index_id == row.index_id => g.push(row),
            _ => groups.push(vec![row]),
        }
    }
    let mut keys = Vec::new();
    let mut indexes = Vec::new();
    for g in groups {
        let first = &g[0];
        if first.hypothetical {
            continue;
        }
        let columnstore = matches!(first.kind, CLUSTERED_COLUMNSTORE | NONCLUSTERED_COLUMNSTORE);
        let columns: Vec<(String, bool)> = g
            .iter()
            .filter(|r| !r.included || columnstore)
            .filter_map(|r| r.column.clone().map(|c| (c, r.descending)))
            .collect();
        let included: Vec<String> = g
            .iter()
            .filter(|r| r.included && !columnstore)
            .filter_map(|r| r.column.clone())
            .collect();
        let kind = match first.kind {
            CLUSTERED => IndexKind::Clustered,
            NONCLUSTERED => IndexKind::Nonclustered,
            CLUSTERED_COLUMNSTORE => IndexKind::ClusteredColumnstore,
            NONCLUSTERED_COLUMNSTORE => IndexKind::NonclusteredColumnstore,
            _ => {
                notes.push(format!(
                    "index {}: XML, spatial or hash indexes are not written",
                    q(&first.name)
                ));
                continue;
            }
        };
        if first.primary || first.unique_constraint {
            keys.push(KeyDef {
                name: first.name.clone(),
                primary: first.primary,
                clustered: kind == IndexKind::Clustered,
                columns,
                disabled: first.disabled,
            });
        } else {
            indexes.push(IndexDef {
                name: first.name.clone(),
                kind,
                unique: first.unique,
                columns,
                included,
                filter: first.filter.clone(),
                disabled: first.disabled,
            });
        }
    }
    // The primary key first.
    keys.sort_by_key(|k| !k.primary);
    (keys, indexes)
}

/// One row of [`FOREIGN_KEYS_SQL`].
pub(crate) struct FkRow {
    pub name: String,
    pub ref_schema: String,
    pub ref_table: String,
    pub on_delete: String,
    pub on_update: String,
    pub disabled: bool,
    pub column: String,
    pub ref_column: String,
}

fn fk_row(row: &tiberius::Row) -> AppResult<FkRow> {
    Ok(FkRow {
        name: text(row, 0)?,
        ref_schema: text(row, 1)?,
        ref_table: text(row, 2)?,
        on_delete: text(row, 3)?,
        on_update: text(row, 4)?,
        disabled: int(row, 5)? == 1,
        column: text(row, 6)?,
        ref_column: text(row, 7)?,
    })
}

/// `NO_ACTION` → `NO ACTION`, `SET_NULL` → `SET NULL`…
fn action(desc: &str) -> String {
    desc.replace('_', " ")
}

/// Gathers the rows of [`FOREIGN_KEYS_SQL`] (ordered by key) into foreign keys.
pub(crate) fn build_foreign_keys(rows: Vec<FkRow>) -> Vec<ForeignKeyDef> {
    let mut out: Vec<ForeignKeyDef> = Vec::new();
    for r in rows {
        match out.last_mut() {
            Some(fk) if fk.name == r.name => {
                fk.columns.push(r.column);
                fk.ref_columns.push(r.ref_column);
            }
            _ => out.push(ForeignKeyDef {
                name: r.name,
                columns: vec![r.column],
                ref_schema: r.ref_schema,
                ref_table: r.ref_table,
                ref_columns: vec![r.ref_column],
                on_delete: action(&r.on_delete),
                on_update: action(&r.on_update),
                disabled: r.disabled,
            }),
        }
    }
    out
}

/// The notes for what the table itself uses and the script does not write.
pub(crate) fn table_notes(partitioned: bool, temporal: i32, memory_optimized: bool) -> Vec<String> {
    let mut notes = Vec::new();
    if partitioned {
        notes.push("partitioning (the table is on a partition scheme)".to_string());
    }
    match temporal {
        1 => notes.push("this is the history table of a system-versioned table".to_string()),
        2 => notes.push(
            "system versioning (temporal table): PERIOD FOR SYSTEM_TIME and its history table"
                .to_string(),
        ),
        _ => {}
    }
    if memory_optimized {
        notes.push("MEMORY_OPTIMIZED and DURABILITY".to_string());
    }
    notes
}

/// The `CREATE` statement(s) of a table or view.
pub(crate) async fn table_ddl(s: &SqlServerSession, obj: &ObjectRef) -> AppResult<String> {
    let resolved = meta::resolve(s, obj).await?;
    let id = [SqlParam::Text(resolved.object_id.clone())];
    if resolved.kind == ObjectKind::View {
        let rows = read(s, MODULE_SQL, &id).await?;
        let row = rows.rows.first().ok_or_else(|| gone(&resolved))?;
        return Ok(module_ddl(
            &resolved.qualified(),
            opt_text(row, 0)?,
            opt_int(row, 1)? == Some(1),
        ));
    }
    let major = s.server().major;
    let table_sql = if major >= TEMPORAL_MAJOR {
        TABLE_SQL
    } else if major >= MEMORY_OPTIMIZED_MAJOR {
        TABLE_SQL_2014
    } else {
        TABLE_SQL_2012
    };
    let rows = read(s, table_sql, &id).await?;
    let row = rows.rows.first().ok_or_else(|| gone(&resolved))?;
    let database_collation = opt_text(row, 0)?;
    let mut notes = table_notes(int(row, 1)? == 1, int(row, 2)?, int(row, 3)? == 1);

    let columns_sql = if major >= TEMPORAL_MAJOR {
        COLUMNS_SQL
    } else {
        COLUMNS_SQL_2012
    };
    let column_rows = read(s, columns_sql, &id)
        .await?
        .rows
        .iter()
        .map(column_row)
        .collect::<AppResult<Vec<_>>>()?;
    if column_rows.is_empty() {
        return Err(gone(&resolved));
    }
    let columns: Vec<ColumnDef> = column_rows
        .into_iter()
        .filter_map(|c| column_def(c, database_collation.as_deref(), &mut notes))
        .collect();

    let index_rows = read(s, INDEXES_SQL, &id)
        .await?
        .rows
        .iter()
        .map(meta::index_row)
        .collect::<AppResult<Vec<_>>>()?;
    let (keys, indexes) = split_indexes(index_rows, &mut notes);

    let mut checks = Vec::new();
    for r in &read(s, CHECKS_SQL, &id).await?.rows {
        let name = text(r, 0)?;
        match opt_text(r, 1)? {
            Some(definition) => checks.push(CheckDef {
                name,
                definition,
                disabled: int(r, 2)? == 1,
            }),
            None => notes.push(format!(
                "check {}: its definition is not visible to this login",
                q(&name)
            )),
        }
    }

    let fk_rows = read(s, FOREIGN_KEYS_SQL, &id)
        .await?
        .rows
        .iter()
        .map(fk_row)
        .collect::<AppResult<Vec<_>>>()?;

    Ok(render_create_table(&TableDefinition {
        schema: resolved.schema,
        name: resolved.name,
        columns,
        keys,
        checks,
        foreign_keys: build_foreign_keys(fk_rows),
        indexes,
        not_reproduced: notes,
    }))
}

/// `NotFound`: the object was dropped after it was resolved.
fn gone(r: &Resolved) -> AppError {
    crate::driver::meta::object_not_found(&r.schema, &r.name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlserver::browse::{CATALOG_LOCK_TIMEOUT_MS, MAX_BROWSE_ROWS};

    fn col(name: &str, ty: &str, nullable: bool) -> ColumnDef {
        ColumnDef {
            name: name.into(),
            type_name: ty.into(),
            nullable,
            collation: None,
            sparse: false,
            rowguidcol: false,
            identity: None,
            computed: None,
            default: None,
        }
    }

    fn table(columns: Vec<ColumnDef>) -> TableDefinition {
        TableDefinition {
            schema: "sales".into(),
            name: "order lines".into(),
            columns,
            keys: Vec::new(),
            checks: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            not_reproduced: Vec::new(),
        }
    }

    #[test]
    fn render_create_table_examples() {
        let mut t = table(vec![
            ColumnDef {
                identity: Some(("1".into(), "1".into())),
                ..col("id", "int", false)
            },
            col("order_id", "int", false),
            col("line", "smallint", false),
            ColumnDef {
                default: Some(DefaultDef {
                    name: "DF_qty".into(),
                    definition: "((1))".into(),
                }),
                ..col("qty", "int", false)
            },
            ColumnDef {
                collation: Some("Latin1_General_CS_AS".into()),
                default: Some(DefaultDef {
                    name: "DF_note".into(),
                    definition: "(N'a)b')".into(),
                }),
                ..col("note", "nvarchar(50)", true)
            },
            ColumnDef {
                computed: Some(Computed {
                    definition: "([qty]*(2))".into(),
                    persisted: true,
                }),
                ..col("double", "int", false)
            },
            ColumnDef {
                computed: Some(Computed {
                    definition: "([qty]+(1))".into(),
                    persisted: false,
                }),
                ..col("next", "int", true)
            },
            col("we]ird", "[sales].[phone]", true),
        ]);
        t.keys = vec![
            KeyDef {
                name: "PK_lines".into(),
                primary: true,
                clustered: true,
                columns: vec![("order_id".into(), false), ("line".into(), true)],
                disabled: false,
            },
            KeyDef {
                name: "UQ_id".into(),
                primary: false,
                clustered: false,
                columns: vec![("id".into(), false)],
                disabled: false,
            },
        ];
        t.checks = vec![CheckDef {
            name: "CK_qty".into(),
            definition: "([qty]>(0))".into(),
            disabled: true,
        }];
        t.foreign_keys = vec![ForeignKeyDef {
            name: "FK_order".into(),
            columns: vec!["order_id".into()],
            ref_schema: "sales".into(),
            ref_table: "orders".into(),
            ref_columns: vec!["id".into()],
            on_delete: "CASCADE".into(),
            on_update: "NO ACTION".into(),
            disabled: false,
        }];
        t.indexes = vec![
            IndexDef {
                name: "ix_qty".into(),
                kind: IndexKind::Nonclustered,
                unique: false,
                columns: vec![("qty".into(), false)],
                included: vec!["note".into(), "we]ird".into()],
                filter: Some("([qty]>(10))".into()),
                disabled: false,
            },
            IndexDef {
                name: "ux_note".into(),
                kind: IndexKind::Nonclustered,
                unique: true,
                columns: vec![("note".into(), true)],
                included: Vec::new(),
                filter: None,
                disabled: true,
            },
        ];
        t.not_reproduced = vec!["partitioning (the table is on a partition scheme)".into()];
        assert_eq!(
            render_create_table(&t),
            "-- Not reproduced by this script:\n\
             -- - partitioning (the table is on a partition scheme)\n\
             CREATE TABLE [sales].[order lines] (\n    \
             [id] int IDENTITY(1, 1) NOT NULL,\n    \
             [order_id] int NOT NULL,\n    \
             [line] smallint NOT NULL,\n    \
             [qty] int NOT NULL CONSTRAINT [DF_qty] DEFAULT ((1)),\n    \
             [note] nvarchar(50) COLLATE Latin1_General_CS_AS NULL CONSTRAINT [DF_note] DEFAULT (N'a)b'),\n    \
             [double] AS ([qty]*(2)) PERSISTED NOT NULL,\n    \
             [next] AS ([qty]+(1)),\n    \
             [we]]ird] [sales].[phone] NULL,\n    \
             CONSTRAINT [PK_lines] PRIMARY KEY CLUSTERED ([order_id], [line] DESC),\n    \
             CONSTRAINT [UQ_id] UNIQUE NONCLUSTERED ([id]),\n    \
             CONSTRAINT [CK_qty] CHECK ([qty]>(0)),\n    \
             CONSTRAINT [FK_order] FOREIGN KEY ([order_id]) REFERENCES [sales].[orders] ([id]) \
             ON DELETE CASCADE ON UPDATE NO ACTION\n\
             );\nGO\n\
             CREATE NONCLUSTERED INDEX [ix_qty] ON [sales].[order lines] ([qty]) \
             INCLUDE ([note], [we]]ird]) WHERE ([qty]>(10));\nGO\n\
             CREATE UNIQUE NONCLUSTERED INDEX [ux_note] ON [sales].[order lines] ([note] DESC);\nGO\n\
             ALTER INDEX [ux_note] ON [sales].[order lines] DISABLE;\nGO\n\
             ALTER TABLE [sales].[order lines] NOCHECK CONSTRAINT [CK_qty];\nGO\n"
        );
    }

    #[test]
    fn render_columnstore_sparse_rowguid_and_disabled_key() {
        let mut t = table(vec![
            ColumnDef {
                rowguidcol: true,
                default: Some(DefaultDef {
                    name: "DF_g".into(),
                    definition: "(newid())".into(),
                }),
                ..col("g", "uniqueidentifier", false)
            },
            ColumnDef {
                sparse: true,
                ..col("s", "int", true)
            },
            ColumnDef {
                identity: Some(("100".into(), "-5".into())),
                ..col("n", "bigint", false)
            },
        ]);
        t.keys = vec![KeyDef {
            name: "PK".into(),
            primary: true,
            clustered: false,
            columns: vec![("g".into(), false)],
            disabled: true,
        }];
        t.indexes = vec![
            IndexDef {
                name: "cci".into(),
                kind: IndexKind::ClusteredColumnstore,
                unique: false,
                columns: Vec::new(),
                included: Vec::new(),
                filter: None,
                disabled: false,
            },
            IndexDef {
                name: "ncci".into(),
                kind: IndexKind::NonclusteredColumnstore,
                unique: false,
                columns: vec![("s".into(), false), ("n".into(), false)],
                included: Vec::new(),
                filter: Some("([s]>(0))".into()),
                disabled: false,
            },
        ];
        let out = render_create_table(&t);
        assert!(out.starts_with("CREATE TABLE [sales].[order lines] (\n"), "{out}");
        assert!(out.contains(
            "[g] uniqueidentifier ROWGUIDCOL NOT NULL CONSTRAINT [DF_g] DEFAULT (newid()),\n"
        ));
        assert!(out.contains("[s] int SPARSE NULL,\n"));
        assert!(out.contains("[n] bigint IDENTITY(100, -5) NOT NULL,\n"));
        assert!(out.contains("CONSTRAINT [PK] PRIMARY KEY NONCLUSTERED ([g])\n);\nGO\n"));
        assert!(out.contains(
            "CREATE CLUSTERED COLUMNSTORE INDEX [cci] ON [sales].[order lines];\nGO\n"
        ));
        assert!(out.contains(
            "CREATE NONCLUSTERED COLUMNSTORE INDEX [ncci] ON [sales].[order lines] ([s], [n]) \
             WHERE ([s]>(0));\nGO\n"
        ));
        assert!(out.ends_with("ALTER INDEX [PK] ON [sales].[order lines] DISABLE;\nGO\n"));
        // Every statement is a batch of its own.
        let batches: Vec<&str> = out.split("\nGO\n").filter(|b| !b.is_empty()).collect();
        assert_eq!(batches.len(), 4);
    }

    fn column_row_of(name: &str, ty: &str) -> ColumnRow {
        ColumnRow {
            name: name.into(),
            ty: TypeParts {
                name: ty.into(),
                system: Some(ty.into()),
                user_defined: false,
                max_length: 100,
                precision: 0,
                scale: 0,
            },
            type_schema: Some("sys".into()),
            nullable: true,
            collation: None,
            sparse: false,
            rowguidcol: false,
            identity: false,
            seed: None,
            increment: None,
            computed: false,
            computed_definition: None,
            persisted: false,
            default_name: None,
            default_definition: None,
            generated_always: false,
        }
    }

    #[test]
    fn columns_from_catalog_rows() {
        let mut notes = Vec::new();
        let db = Some("SQL_Latin1_General_CP1_CI_AS");
        // Same collation as the database: not written; another one is.
        let same = ColumnRow {
            collation: Some("SQL_Latin1_General_CP1_CI_AS".into()),
            ..column_row_of("a", "nvarchar")
        };
        let c = column_def(same, db, &mut notes).unwrap();
        assert_eq!((c.type_name.as_str(), c.collation), ("nvarchar(50)", None));
        let other = ColumnRow {
            collation: Some("French_CS_AS".into()),
            ..column_row_of("b", "varchar")
        };
        let c = column_def(other, db, &mut notes).unwrap();
        assert_eq!((c.type_name.as_str(), c.collation.as_deref()), ("varchar(100)", Some("French_CS_AS")));
        // A collation that is not a plain name is never written into the script.
        let odd = ColumnRow {
            collation: Some("x; DROP".into()),
            ..column_row_of("c", "varchar")
        };
        assert_eq!(column_def(odd, db, &mut notes).unwrap().collation, None);
        // An alias type by its schema-qualified, quoted name.
        let alias = ColumnRow {
            ty: TypeParts {
                user_defined: true,
                ..column_row_of("p", "ph]one").ty
            },
            type_schema: Some("dbo".into()),
            ..column_row_of("p", "ph]one")
        };
        assert_eq!(column_def(alias, db, &mut notes).unwrap().type_name, "[dbo].[ph]]one]");
        // Identity and default.
        let ident = ColumnRow {
            identity: true,
            seed: Some("10".into()),
            increment: Some("2".into()),
            default_name: Some("DF".into()),
            default_definition: Some("((0))".into()),
            ..column_row_of("i", "int")
        };
        let c = column_def(ident, db, &mut notes).unwrap();
        assert_eq!(c.identity, Some(("10".into(), "2".into())));
        assert_eq!(c.default.unwrap().definition, "((0))");
        assert!(notes.is_empty(), "{notes:?}");
        // Hidden definitions: left out and said.
        let hidden = ColumnRow {
            computed: true,
            ..column_row_of("h", "int")
        };
        assert!(column_def(hidden, db, &mut notes).is_none());
        let hidden_default = ColumnRow {
            default_name: Some("DF_x".into()),
            ..column_row_of("d", "int")
        };
        assert!(column_def(hidden_default, db, &mut notes).unwrap().default.is_none());
        let generated = ColumnRow {
            generated_always: true,
            ..column_row_of("valid_from", "datetime2")
        };
        assert!(column_def(generated, db, &mut notes).is_some());
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert!(notes[0].contains("[h]") && notes[1].contains("[DF_x]"));
        assert!(notes[2].contains("GENERATED ALWAYS"));
    }

    fn index_row(name: &str, id: i32, kind: i32, column: &str) -> meta::IndexRow {
        meta::IndexRow {
            name: name.into(),
            index_id: id,
            kind,
            column: Some(column.into()),
            ..Default::default()
        }
    }

    #[test]
    fn indexes_split_into_keys_and_indexes() {
        let mut notes = Vec::new();
        let rows = vec![
            meta::IndexRow {
                unique: true,
                unique_constraint: true,
                ..index_row("uq", 1, CLUSTERED, "a")
            },
            meta::IndexRow {
                unique: true,
                primary: true,
                ..index_row("pk", 2, NONCLUSTERED, "b")
            },
            meta::IndexRow {
                descending: true,
                filter: Some("([c]>(0))".into()),
                ..index_row("ix", 3, NONCLUSTERED, "c")
            },
            meta::IndexRow {
                included: true,
                filter: Some("([c]>(0))".into()),
                ..index_row("ix", 3, NONCLUSTERED, "d")
            },
            index_row("xml", 4, 3, "x"),
            meta::IndexRow {
                hypothetical: true,
                ..index_row("hypo", 5, NONCLUSTERED, "a")
            },
        ];
        let (keys, indexes) = split_indexes(rows, &mut notes);
        assert_eq!(keys.iter().map(|k| k.name.as_str()).collect::<Vec<_>>(), ["pk", "uq"]);
        assert!(keys[1].clustered && !keys[0].clustered);
        assert_eq!(indexes.len(), 1);
        assert_eq!(indexes[0].columns, [("c".to_string(), true)]);
        assert_eq!(indexes[0].included, ["d"]);
        assert_eq!(indexes[0].filter.as_deref(), Some("([c]>(0))"));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("[xml]"));
    }

    #[test]
    fn foreign_keys_gather_their_columns() {
        let row = |name: &str, c: &str, rc: &str| FkRow {
            name: name.into(),
            ref_schema: "s".into(),
            ref_table: "p".into(),
            on_delete: "SET_NULL".into(),
            on_update: "NO_ACTION".into(),
            disabled: false,
            column: c.into(),
            ref_column: rc.into(),
        };
        let fks = build_foreign_keys(vec![row("a", "x", "1"), row("a", "y", "2"), row("b", "z", "3")]);
        assert_eq!(fks.len(), 2);
        assert_eq!((fks[0].columns.clone(), fks[0].ref_columns.clone()), (
            vec!["x".to_string(), "y".to_string()],
            vec!["1".to_string(), "2".to_string()]
        ));
        assert_eq!((fks[0].on_delete.as_str(), fks[0].on_update.as_str()), ("SET NULL", "NO ACTION"));
    }

    #[test]
    fn module_definitions_are_given_as_stored_or_explained() {
        let def = "CREATE VIEW [s].[v] AS SELECT 1 AS x -- kept\n";
        assert_eq!(module_ddl("[s].[v]", Some(def.into()), false), def);
        let enc = module_ddl("[s].[v]", None, true);
        assert!(enc.starts_with("-- ") && enc.contains("encrypted"), "{enc}");
        let hidden = module_ddl("[s].[v]", None, false);
        assert!(hidden.starts_with("-- ") && hidden.contains("VIEW DEFINITION"), "{hidden}");
    }

    #[test]
    fn table_notes_name_what_is_not_reproduced() {
        assert!(table_notes(false, 0, false).is_empty());
        let notes = table_notes(true, 2, true);
        assert_eq!(notes.len(), 3);
        assert!(notes[0].contains("partition") && notes[1].contains("system versioning"));
        assert!(table_notes(false, 1, false)[0].contains("history table"));
    }

    #[test]
    fn ddl_reads_are_fixed_bounded_and_compatible() {
        let lock = format!("SET LOCK_TIMEOUT {CATALOG_LOCK_TIMEOUT_MS}; ");
        for sql in ALL_SQL {
            assert!(sql.starts_with(&lock), "{sql}");
            assert!(sql.contains(" FROM sys."), "{sql}");
            for newer in ["STRING_AGG", "TRIM(", "IF EXISTS", "CREATE OR ALTER"] {
                assert!(!sql.contains(newer), "{sql}");
            }
            for view in [
                "objects", "columns", "types", "indexes", "index_columns", "foreign_keys",
                "foreign_key_columns", "default_constraints", "check_constraints",
                "computed_columns", "identity_columns", "sql_modules", "tables", "data_spaces",
                "databases",
            ] {
                let bare = format!(" {view} AS");
                assert!(!sql.contains(&bare), "{view} unqualified in {sql}");
            }
            // User values only as parameters: no string literal but the fixed ones.
            let literals: Vec<&str> = sql.split('\'').skip(1).step_by(2).collect();
            for l in literals {
                assert!(["IsEncrypted", "PS"].contains(&l), "{l} in {sql}");
            }
            assert!(sql.contains("CONVERT(int, @P1)"), "{sql}");
        }
        let top = format!("TOP ({})", MAX_BROWSE_ROWS + 1);
        for sql in [COLUMNS_SQL, INDEXES_SQL, CHECKS_SQL, FOREIGN_KEYS_SQL] {
            assert!(sql.contains(&top), "{sql}");
        }
        assert!(COLUMNS_SQL.contains("c.generated_always_type"));
        assert!(!COLUMNS_SQL_2012.contains("generated_always_type"));
        assert!(TABLE_SQL.contains("t.temporal_type") && TABLE_SQL.contains("is_memory_optimized"));
        assert!(!TABLE_SQL_2014.contains("temporal_type"));
        assert!(!TABLE_SQL_2012.contains("temporal_type") && !TABLE_SQL_2012.contains("memory"));
    }
}
