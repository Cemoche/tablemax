//! Structure editing: the changes the interface sends (`AlterOp`, `TableAction`), the
//! structure each engine's generator reads (`DdlContext`), and the plan it produces
//! (`DdlPlan`), shown by `StructurePreview` and reported by `StructureOutcome`.
//!
//! The SQL is written only here, from those structured changes: identifiers through
//! `sql::quote_ident`, texts through `sql::quote_literal`, typed types and defaults checked
//! as single expressions. The preview and the commit call the same [`plan`] on the
//! structure read from the database at that moment (`Session::ddl_context`, never a
//! cache), so the SQL shown is the SQL run, and a preview never runs anything.
//! Plan: `docs/superpowers/plans/2026-12-08-tablemax-structure-editing-01.md`; SQL per
//! engine: spec `2026-12-08-tablemax-structure-editing-design.md` §4.

pub mod fragment;
pub mod mysql;
pub mod postgres;
pub mod sqlite;
pub mod sqlite_create;
pub mod table_action;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::meta::{ColumnInfo, IndexOwner, IndexOwnerKind, TableInfo};
use super::{Dialect, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};

/// How long a structure commit waits for the table's lock (PostgreSQL `lock_timeout`,
/// MySQL / MariaDB `lock_wait_timeout`), shorter than the grid's commits: an exclusive lock
/// waiting in the queue blocks every other client of the table (spec D10).
pub const DDL_LOCK_TIMEOUT_SECS: u64 = 5;

static LOCK_TIMEOUT_SECS: AtomicU64 = AtomicU64::new(DDL_LOCK_TIMEOUT_SECS);

/// The lock wait bound of a structure commit, in seconds ([`DDL_LOCK_TIMEOUT_SECS`]).
pub fn ddl_lock_timeout_secs() -> u64 {
    LOCK_TIMEOUT_SECS.load(Ordering::Relaxed)
}

/// Tests only: shortens the process-wide lock wait bound.
#[doc(hidden)]
pub fn set_ddl_lock_timeout_secs(secs: u64) {
    LOCK_TIMEOUT_SECS.store(secs.max(1), Ordering::Relaxed);
}

/// How long one statement of a PostgreSQL structure commit may run (`SET LOCAL
/// statement_timeout`, or the session's own limit when it is shorter): 10 minutes. A type
/// change rewrites the table and an index build reads all of it, under a lock that keeps
/// writers (and for a rewrite readers) waiting the whole time; past this bound the commit
/// is rolled back rather than keep the table out of reach for an unbounded time. A change
/// that needs longer belongs to a maintenance window (or `CREATE INDEX CONCURRENTLY`, which
/// the editor never writes). The interface's Cancel stops it sooner.
pub const DDL_STATEMENT_TIMEOUT_SECS: u64 = 600;

static STATEMENT_TIMEOUT_MS: AtomicU64 = AtomicU64::new(DDL_STATEMENT_TIMEOUT_SECS * 1000);

/// The statement time bound of a structure commit, in milliseconds
/// ([`DDL_STATEMENT_TIMEOUT_SECS`]).
pub fn ddl_statement_timeout_ms() -> u64 {
    STATEMENT_TIMEOUT_MS.load(Ordering::Relaxed)
}

/// Tests only (never in a release build): shortens the statement time bound.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn set_ddl_statement_timeout_ms(ms: u64) {
    STATEMENT_TIMEOUT_MS.store(ms.max(1), Ordering::Relaxed);
}

/// Who waits while a commit holds its table ([`DdlNote::TableLocked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LockWaits {
    /// Readers and writers (PostgreSQL `ACCESS EXCLUSIVE`).
    ReadsAndWrites,
    /// Writers only: reads go on (PostgreSQL `SHARE` / `SHARE ROW EXCLUSIVE`, MySQL /
    /// MariaDB `LOCK=SHARED`).
    Writes,
}

/// Why a commit may read or rewrite the whole table ([`DdlNote::TableRewrite`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RewriteReason {
    /// A column changes type: PostgreSQL rewrites the table and its indexes (unless the old
    /// type is binary coercible to the new one), MySQL / MariaDB copy it.
    TypeChange,
    /// PostgreSQL `SET NOT NULL` reads every row to check it; MySQL / MariaDB rebuild the
    /// table when a column's nullability changes either way.
    Nullability,
    /// PostgreSQL: an added column whose default is not a constant (a volatile function such
    /// as `clock_timestamp()`, or a serial type) is computed for every row: a rewrite.
    AddedDefault,
    /// A new index reads the whole table to build it.
    IndexBuild,
    /// MySQL / MariaDB: dropping a column rebuilds the table on servers without an instant
    /// drop.
    DropColumn,
}

/// The default of a column, as the interface edits it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum ColumnDefault {
    /// No default.
    None,
    /// `DEFAULT NULL`.
    Null,
    /// A SQL expression as typed (`0`, `'it''s'`, `now()`): one expression, checked before
    /// it is written into a statement.
    Expression(String),
}

/// A column to add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewColumn {
    pub name: String,
    /// The SQL type as typed (`numeric(12, 2)`): one expression, checked like a default.
    pub type_name: String,
    pub nullable: bool,
    pub default: ColumnDefault,
    /// `None` or `""`: no comment. A comment containing a NUL character is refused
    /// (validation, before any SQL is written).
    #[serde(default)]
    pub comment: Option<String>,
}

/// What changes on an existing column; `None` leaves that attribute as it is.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnPatch {
    /// The new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ColumnDefault>,
    /// `Some("")` clears the comment. A comment containing a NUL character is refused
    /// (validation, before any SQL is written).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// An index to create on columns of the table (by their names after the commit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewIndex {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
}

/// One structure change of a table. A commit sends them all; the generator orders the
/// statements itself (spec §4), whatever the order of the list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AlterOp {
    AddColumn {
        column: NewColumn,
    },
    /// `name`: the column's current name.
    AlterColumn {
        name: String,
        patch: ColumnPatch,
    },
    DropColumn {
        name: String,
    },
    AddIndex {
        index: NewIndex,
    },
    DropIndex {
        name: String,
    },
    /// `name`: the new name, in the same schema / database.
    RenameTable {
        name: String,
    },
}

/// Empty or remove a whole table, from the sidebar (always confirmed in its dialog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TableAction {
    Truncate {
        /// Also empty the tables that reference it (PostgreSQL `CASCADE`).
        #[serde(default)]
        cascade: bool,
        /// Restart its identity / auto-increment counters.
        #[serde(default)]
        restart_identity: bool,
    },
    Drop {
        /// Also drop what depends on it (PostgreSQL `CASCADE`).
        #[serde(default)]
        cascade: bool,
    },
}

/// What the preview of a commit warns about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DdlNote {
    /// SQLite: the table is rebuilt (new table, copy of the rows, swap).
    TableRebuild,
    /// The statements do not run in one transaction (MySQL / MariaDB).
    NonTransactional,
    /// MySQL / MariaDB without a strict sql_mode: a type or nullability change may
    /// truncate or replace values silently.
    NotStrictSqlMode,
    /// Indexes the commit drops along with a dropped column.
    IndexesAffected { names: Vec<String> },
    /// SQLite: the copy of the rebuild stores the values of these retyped columns as their
    /// new type converts them (type affinity: `'007'` becomes `7` under INTEGER, a REAL
    /// becomes text with 15 significant digits under TEXT, a large integer loses precision
    /// under REAL), and a value a STRICT type cannot store fails the commit. Listed for an
    /// affinity change, and for any type change of a key column.
    ValuesConverted { columns: Vec<String> },
    /// Foreign keys and CHECK constraints of the table that the commit drops along with a
    /// dropped column (PostgreSQL drops them without `CASCADE` and without a word).
    ConstraintsAffected { names: Vec<String> },
    /// The index of a UNIQUE (or EXCLUDE) constraint of the table is dropped with its
    /// constraint (PostgreSQL `ALTER TABLE … DROP CONSTRAINT`): the constraint goes too,
    /// and on a partitioned table its copy and index on each of the `partitions` partitions
    /// (every level; 0: the table is not partitioned or has none).
    ConstraintDropped {
        index: String,
        constraint: String,
        exclusion: bool,
        partitions: u32,
    },
    /// A serial column changes type and the sequence it owns keeps its own (PostgreSQL:
    /// `ALTER COLUMN … TYPE` changes an identity's sequence, never a serial's): new values
    /// still stop at the maximum of `type_name`.
    SequenceTypeKept {
        column: String,
        sequence: String,
        type_name: String,
    },
    /// PostgreSQL: the table has inheritance children or partitions, and the commit changes
    /// columns (drops, adds, renames, type, nullability or default changes). `ALTER TABLE`
    /// without `ONLY` makes the same change on every descendant table, at every level: a
    /// dropped column goes from each child that only inherited it, a type change rewrites
    /// each child. `tables` names the first [`postgres::CHILDREN_NAMED`] of them
    /// (`schema.name`, ordered by schema then name), `count` is how many there are in all.
    /// MySQL, MariaDB and SQLite have no table inheritance (a MySQL / MariaDB partition is
    /// part of its table, not a table of its own), so only PostgreSQL emits it.
    ChildrenAffected { tables: Vec<String>, count: u32 },
    /// Table actions (`table_action`), PostgreSQL: the user chose `CASCADE`. A drop also
    /// drops every object that depends on the table, recursively: views, foreign keys of
    /// other tables, inheritance children (the whole child table, not only its link to the
    /// parent), columns of other tables typed with its row type, and so on. A truncate
    /// also empties every table that references this one, transitively. The preview names
    /// none of them (naming them is issue #729).
    Cascade,
    /// Table actions, MySQL / MariaDB: `TRUNCATE TABLE` puts the `AUTO_INCREMENT` counter
    /// back to its start value (there is no option to keep it).
    AutoIncrementReset,
    /// Table actions, PostgreSQL and MySQL / MariaDB: `TRUNCATE` removes the rows without
    /// running the table's `ON DELETE` triggers (audit or cleanup triggers do not run).
    DeleteTriggersSkipped,
    /// Table actions, SQLite: foreign keys of these tables reference this one. When the
    /// connection enforces foreign keys, the rows deleted (by `DELETE FROM`, or by the
    /// implicit delete of `DROP TABLE`) apply those keys' `ON DELETE` actions (`CASCADE`
    /// deletes the referencing rows) or fail the statement; when it does not, the
    /// referencing rows are left pointing at nothing.
    ReferencedBy { tables: Vec<String> },
    /// Table actions, SQLite drop: these views name the table and fail once it is gone
    /// (SQLite drops the table anyway).
    ViewsBroken { names: Vec<String> },
    /// Table actions, SQLite truncate: the statement is `DELETE FROM`, which (unlike
    /// `TRUNCATE` elsewhere) fires the table's `DELETE` triggers, and applies the `ON DELETE`
    /// actions of the foreign keys that reference it when foreign keys are enforced. SQLite
    /// erases the table without visiting rows (the "truncate optimization") only when the
    /// table has no triggers (`lang_delete`, section 4; `foreignkeys`, section 4.3); with
    /// triggers every row is deleted one by one and they run. The context does not say
    /// whether the table has a `DELETE` trigger, so the note is emitted for every SQLite
    /// truncate.
    DeleteTriggersFire,
    /// The commit keeps the table out of reach of other sessions (`waits`) while a long step
    /// runs (with a [`DdlNote::TableRewrite`]): PostgreSQL takes the weakest lock its
    /// statements need, before the first one; MySQL / MariaDB a shared lock for a copy.
    TableLocked { waits: LockWaits },
    /// The commit may read or rewrite the whole table (`reason`), which takes a while on a
    /// large one: `names` are the columns (or indexes, for an index build) concerned.
    TableRewrite {
        reason: RewriteReason,
        names: Vec<String>,
    },
}

/// The SQL of a commit, as the interface shows it before running it, and as it sends it
/// back with the commit: what the user approved (`SessionManager::structure_apply` runs
/// nothing when the preview of the table as it is then differs in any field).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructurePreview {
    pub statements: Vec<String>,
    /// All statements run in one transaction (all or nothing).
    pub transactional: bool,
    pub notes: Vec<DdlNote>,
}

/// The result of a structure commit. Not applied: `error` says why and `failed_index` is
/// the statement of the plan that failed (`None` when the commit itself failed);
/// `committed` counts the statements that stayed applied (0 when all or nothing).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureOutcome {
    pub applied: bool,
    pub failed_index: Option<usize>,
    pub error: Option<AppError>,
    pub committed: usize,
}

/// The statements of a commit, as one engine's generator writes them.
#[derive(Debug, Clone, PartialEq)]
pub struct DdlPlan {
    pub statements: Vec<String>,
    /// All statements run in one transaction (PostgreSQL, SQLite); MySQL / MariaDB plans
    /// hold one statement and are not transactional.
    pub transactional: bool,
    pub notes: Vec<DdlNote>,
    /// SQLite: the plan rebuilds the table, so `apply_ddl` turns `foreign_keys` off around
    /// it and checks the foreign keys before COMMIT. `statements` never hold what must run
    /// outside the transaction: every SQLite plan follows the "Execution protocol" of
    /// `ddl::sqlite` (pragmas read and set before `BEGIN`, `legacy_alter_table` off, restored
    /// on every exit path).
    pub rebuild: bool,
}

impl DdlPlan {
    /// What the interface shows: the statements, whether they are all or nothing, the notes.
    pub fn preview(&self) -> StructurePreview {
        StructurePreview {
            statements: self.statements.clone(),
            transactional: self.transactional,
            notes: self.notes.clone(),
        }
    }
}

/// The structure a plan is written from, read from the database for each preview and each
/// commit (`Session::ddl_context`, never the manager's `table_info` cache).
#[derive(Debug, Clone, PartialEq)]
pub struct DdlContext {
    /// The table (or view, refused) as it is now.
    pub info: TableInfo,
    /// What the engine's generator needs beyond `info`.
    pub dialect: DialectContext,
}

/// The engine-specific part of a [`DdlContext`].
#[derive(Debug, Clone, PartialEq)]
pub enum DialectContext {
    Postgres(postgres::PgContext),
    /// MySQL and MariaDB.
    MySql(mysql::MyContext),
    Sqlite(sqlite::SqliteContext),
}

impl DialectContext {
    /// The SQL dialect of the engine (MariaDB reads as MySQL).
    pub fn dialect(&self) -> Dialect {
        match self {
            DialectContext::Postgres(_) => Dialect::Postgres,
            DialectContext::MySql(_) => Dialect::MySql,
            DialectContext::Sqlite(_) => Dialect::Sqlite,
        }
    }
}

/// PostgreSQL keeps the first 63 bytes of a longer name (`NAMEDATALEN - 1`), with a notice
/// only: refused here instead (spec D16).
const PG_MAX_NAME_BYTES: usize = 63;
/// MySQL / MariaDB refuse a name longer than 64 characters.
const MYSQL_MAX_NAME_CHARS: usize = 64;
/// SQLite has no limit of its own: this one keeps a name readable.
const SQLITE_MAX_NAME_CHARS: usize = 255;
/// How much of a name an error message shows ([`shown`]).
const SHOWN_NAME_CHARS: usize = 64;
/// MySQL / MariaDB refuse a longer column comment in strict mode and cut it, with a warning
/// only, otherwise: refused here in both modes.
const MYSQL_MAX_COMMENT_CHARS: usize = 1024;

/// Checks `ops` against the table as it is now (`info`, read from the database for this
/// preview or commit) before any SQL is written; [`plan`] calls it first, so a generator
/// only sees changes that apply. `Invalid` "nothing to change" or `"<name>" is a view` for
/// the whole list (never starting with "change ", whatever the name), else "change <i>:
/// <reason>" for the first refused change (0-based, in list order; the index always comes
/// from here). Names in messages are quoted, cut and escaped ([`shown`]). Rules (spec §4
/// "Règles communes"):
/// - a table, and at least one change;
/// - names (column, index, table) not empty, without leading / trailing whitespace, NUL,
///   control or format characters, at most 63 bytes on PostgreSQL, 64 characters on MySQL /
///   MariaDB, 255 on SQLite;
/// - a column or index a change names exists (exact name), and an existing column has one
///   change at most; a patch changes something, and a rename gives another name;
/// - column names after the commit are unique (case-insensitive on MySQL and SQLite, exact
///   on PostgreSQL), and an added or renamed column does not take a name another change of
///   the commit drops or renames away (commit that first);
/// - a primary key column and the last column of the table are not dropped; a generated
///   column keeps its type and default; SQLite columns have no comment; a comment has no
///   NUL (and at most 1024 characters on MySQL / MariaDB); types and defaults are one
///   expression ([`fragment`]);
/// - an added index has a valid name no index of the table has (dropped in the commit or
///   not) and no other added index takes, at least one column, and only columns of the
///   table after the commit's renames, additions and drops, each once;
/// - a dropped index exists, is not the primary key's, nor on SQLite a
///   `sqlite_autoindex_…` (it belongs to a constraint), nor one a primary key, a foreign
///   key or a parent index needs (`IndexInfo::owner`; the index of a UNIQUE or EXCLUDE
///   constraint of the table is dropped with its constraint), and is dropped once;
/// - one table rename at most, to another name.
pub fn validate(info: &TableInfo, d: Dialect, ops: &[AlterOp]) -> AppResult<()> {
    let invalid = |message: String| AppError::new(ErrorKind::Invalid, message);
    match d {
        Dialect::Postgres | Dialect::MySql | Dialect::Sqlite => {}
        // No structure editing (nor fragment reading) for SQL Server or ClickHouse yet:
        // fail closed.
        Dialect::SqlServer | Dialect::ClickHouse => return Err(not_available()),
    }
    if info.kind != ObjectKind::Table {
        let what = if info.kind == ObjectKind::View {
            "a view"
        } else {
            "not a table"
        };
        return Err(invalid(format!("{} is {what}", shown(&info.object.name))));
    }
    if ops.is_empty() {
        return Err(invalid("nothing to change".into()));
    }
    let commit = Commit::read(info, d, ops);
    for (i, op) in ops.iter().enumerate() {
        commit
            .check(i, op)
            .map_err(|reason| invalid(format!("change {i}: {reason}")))?;
    }
    Ok(())
}

/// What a list of changes does to the table's names, read once so that each change is
/// checked against the whole commit (a name dropped by a later change is given up too).
struct Commit<'a> {
    info: &'a TableInfo,
    d: Dialect,
    ops: &'a [AlterOp],
    /// Existing column → the first change naming it (`AlterColumn`, `DropColumn`).
    column_change: HashMap<&'a str, usize>,
    /// Existing index → the first `DropIndex` naming it.
    index_drop: HashMap<&'a str, usize>,
    /// The first `RenameTable`.
    table_rename: Option<usize>,
    /// The column names after the commit, each with the change that gives it (`None`: an
    /// existing column keeping its name).
    final_columns: Vec<(&'a str, Option<usize>)>,
    /// Existing column names the commit gives up (dropped, renamed away), with the change.
    given_up: Vec<(&'a str, usize)>,
    /// The drop that leaves the table without any of its columns.
    last_column_drop: Option<usize>,
}

impl<'a> Commit<'a> {
    fn read(info: &'a TableInfo, d: Dialect, ops: &'a [AlterOp]) -> Self {
        let mut column_change = HashMap::new();
        let mut index_drop = HashMap::new();
        let mut table_rename = None;
        for (i, op) in ops.iter().enumerate() {
            match op {
                AlterOp::AlterColumn { name, .. } | AlterOp::DropColumn { name }
                    if info.column(name).is_some() =>
                {
                    column_change.entry(name.as_str()).or_insert(i);
                }
                AlterOp::DropIndex { name } if info.indexes.iter().any(|x| x.name == *name) => {
                    index_drop.entry(name.as_str()).or_insert(i);
                }
                AlterOp::RenameTable { .. } => {
                    table_rename.get_or_insert(i);
                }
                _ => {}
            }
        }
        let mut final_columns = Vec::new();
        let mut given_up = Vec::new();
        let mut drops = Vec::new();
        for col in &info.columns {
            let name = col.name.as_str();
            match column_change.get(name).map(|&i| (i, &ops[i])) {
                Some((i, AlterOp::DropColumn { .. })) => {
                    given_up.push((name, i));
                    drops.push(i);
                }
                Some((
                    i,
                    AlterOp::AlterColumn {
                        patch:
                            ColumnPatch {
                                name: Some(new), ..
                            },
                        ..
                    },
                )) if new.as_str() != name => {
                    given_up.push((name, i));
                    final_columns.push((new.as_str(), Some(i)));
                }
                _ => final_columns.push((name, None)),
            }
        }
        for (i, op) in ops.iter().enumerate() {
            if let AlterOp::AddColumn { column } = op {
                final_columns.push((column.name.as_str(), Some(i)));
            }
        }
        let last_column_drop = if !drops.is_empty() && drops.len() == info.columns.len() {
            drops.iter().max().copied()
        } else {
            None
        };
        Self {
            info,
            d,
            ops,
            column_change,
            index_drop,
            table_rename,
            final_columns,
            given_up,
            last_column_drop,
        }
    }

    /// Why change `i` cannot be made, if it cannot.
    fn check(&self, i: usize, op: &AlterOp) -> Result<(), String> {
        let d = self.d;
        match op {
            AlterOp::AddColumn { column } => {
                check_name(d, "column", &column.name)?;
                self.check_column_name(i, &column.name)?;
                fragment::check_type(d, &column.type_name).map_err(|e| e.message)?;
                check_column_default(d, &column.default)?;
                match column.comment.as_deref() {
                    Some(comment) if !comment.is_empty() => check_comment(d, comment),
                    _ => Ok(()),
                }
            }
            AlterOp::AlterColumn { name, patch } => {
                let col = self.existing_column(i, name)?;
                let n = shown(name);
                if *patch == ColumnPatch::default() {
                    return Err(format!("nothing to change on column {n}"));
                }
                if let Some(new) = &patch.name {
                    check_name(d, "column", new)?;
                    if new == name {
                        return Err(format!("column {n} already has that name"));
                    }
                    self.check_column_name(i, new)?;
                }
                if col.generated && (patch.type_name.is_some() || patch.default.is_some()) {
                    return Err(format!(
                        "column {n} is generated: its type and default cannot change"
                    ));
                }
                if let Some(type_name) = &patch.type_name {
                    fragment::check_type(d, type_name).map_err(|e| e.message)?;
                }
                if let Some(default) = &patch.default {
                    check_column_default(d, default)?;
                }
                match &patch.comment {
                    // `Some("")` clears a comment: still a comment change.
                    Some(comment) => check_comment(d, comment),
                    None => Ok(()),
                }
            }
            AlterOp::DropColumn { name } => {
                self.existing_column(i, name)?;
                if self.info.primary_key.contains(name) {
                    return Err(format!("column {} is part of the primary key", shown(name)));
                }
                if self.last_column_drop == Some(i) {
                    return Err("cannot drop every column of the table".into());
                }
                Ok(())
            }
            AlterOp::AddIndex { index } => {
                check_name(d, "index", &index.name)?;
                self.check_index_name(i, &index.name)?;
                if index.columns.is_empty() {
                    return Err("an index needs at least one column".into());
                }
                for (k, column) in index.columns.iter().enumerate() {
                    if index.columns[..k].iter().any(|c| same_name(d, c, column)) {
                        return Err(format!("column {} is twice in the index", shown(column)));
                    }
                    if !self
                        .final_columns
                        .iter()
                        .any(|(c, _)| same_name(d, c, column))
                    {
                        return Err(format!(
                            "column {} of the index is not in the table after this commit",
                            shown(column)
                        ));
                    }
                }
                Ok(())
            }
            AlterOp::DropIndex { name } => {
                let n = shown(name);
                let Some(index) = self.info.indexes.iter().find(|x| x.name == *name) else {
                    return Err(format!("index {n} does not exist"));
                };
                if let Some(&j) = self.index_drop.get(name.as_str())
                    && j != i
                {
                    return Err(format!("index {n} is already dropped by change {j}"));
                }
                if index.primary {
                    return Err("the primary key index cannot be dropped".into());
                }
                if d == Dialect::Sqlite
                    && name.to_ascii_lowercase().starts_with("sqlite_autoindex_")
                {
                    return Err(format!(
                        "index {n} belongs to a UNIQUE or PRIMARY KEY constraint of the table"
                    ));
                }
                if let Some(owner) = index.owner.as_ref().filter(|o| !o.drops_with_constraint()) {
                    return Err(owner_refusal(&n, owner, self.info.object.schema.as_deref()));
                }
                Ok(())
            }
            AlterOp::RenameTable { name } => {
                check_name(d, "table", name)?;
                if let Some(j) = self.table_rename
                    && j != i
                {
                    return Err(format!("the table is already renamed by change {j}"));
                }
                if *name == self.info.object.name {
                    return Err(format!("the table is already named {}", shown(name)));
                }
                Ok(())
            }
        }
    }

    /// The existing column `name` that change `i` alters or drops, its only change.
    fn existing_column(&self, i: usize, name: &str) -> Result<&'a ColumnInfo, String> {
        let info: &'a TableInfo = self.info;
        let col = info
            .column(name)
            .ok_or_else(|| format!("column {} does not exist", shown(name)))?;
        match self.column_change.get(name) {
            Some(&j) if j != i => Err(format!(
                "column {} is already changed by change {j}",
                shown(name)
            )),
            _ => Ok(col),
        }
    }

    /// The name change `i` gives a column (added or renamed): no other change of the commit
    /// gives it up, and no other column keeps or receives it (the later change is refused).
    fn check_column_name(&self, i: usize, name: &str) -> Result<(), String> {
        let d = self.d;
        if let Some((old, j)) = self
            .given_up
            .iter()
            .find(|(old, j)| *j != i && same_name(d, old, name))
        {
            return Err(format!(
                "column {} is dropped or renamed by change {j}: commit that first, then reuse \
                 its name",
                shown(old)
            ));
        }
        let taken = self
            .final_columns
            .iter()
            .find(|(other, by)| by.is_none_or(|j| j < i) && same_name(d, other, name));
        match taken {
            Some((_, None)) => Err(format!("a column named {} already exists", shown(name))),
            Some((_, Some(j))) => Err(format!("change {j} already names a column {}", shown(name))),
            None => Ok(()),
        }
    }

    /// The name of the index change `i` adds: no index of the table has it (even one the
    /// commit drops: commit that first), and no earlier change adds it.
    fn check_index_name(&self, i: usize, name: &str) -> Result<(), String> {
        let d = self.d;
        if let Some(index) = self
            .info
            .indexes
            .iter()
            .find(|x| same_name(d, &x.name, name))
        {
            return Err(match self.index_drop.get(index.name.as_str()) {
                Some(j) => format!(
                    "index {} is dropped by change {j}: commit that first, then reuse its name",
                    shown(&index.name)
                ),
                None => format!("an index named {} already exists", shown(name)),
            });
        }
        let earlier = self.ops[..i].iter().position(
            |op| matches!(op, AlterOp::AddIndex { index } if same_name(d, &index.name, name)),
        );
        match earlier {
            Some(j) => Err(format!(
                "change {j} already adds an index named {}",
                shown(name)
            )),
            None => Ok(()),
        }
    }
}

/// Two column or index names are the same for the engine: exact on PostgreSQL (the
/// generators quote every name), case-insensitive on MySQL / MariaDB, ASCII
/// case-insensitive on SQLite. A collision missed here (MySQL also folds accents) is still
/// refused by the server.
fn same_name(d: Dialect, a: &str, b: &str) -> bool {
    match d {
        // ClickHouse (never validated here yet): names are case-sensitive.
        Dialect::Postgres | Dialect::ClickHouse => a == b,
        // SQL Server (never validated here yet): case-insensitive like its default collations.
        Dialect::MySql | Dialect::SqlServer => a == b || a.to_lowercase() == b.to_lowercase(),
        Dialect::Sqlite => a.eq_ignore_ascii_case(b),
    }
}

/// Why index `n` (already [`shown`]) cannot be dropped here: what needs it (issue #639).
/// `own_schema`: the schema of the index's table; another table is shown with its schema
/// when that differs.
fn owner_refusal(n: &str, owner: &IndexOwner, own_schema: Option<&str>) -> String {
    let c = shown(&owner.name);
    let table = |t: &Option<super::ObjectRef>| match t {
        Some(t) if t.schema.is_some() && t.schema.as_deref() != own_schema => format!(
            "table {}.{}",
            shown(t.schema.as_deref().unwrap_or_default()),
            shown(&t.name)
        ),
        Some(t) => format!("table {}", shown(&t.name)),
        None => "this table".to_string(),
    };
    match owner.kind {
        IndexOwnerKind::PrimaryKey => {
            format!("index {n} belongs to the PRIMARY KEY constraint {c} of the table")
        }
        IndexOwnerKind::Unique => {
            format!("index {n} belongs to the UNIQUE constraint {c} of the table")
        }
        IndexOwnerKind::Exclusion => {
            format!("index {n} belongs to the EXCLUDE constraint {c} of the table")
        }
        IndexOwnerKind::ForeignKey => format!(
            "index {n} is needed by the foreign key {c} of {}",
            table(&owner.table)
        ),
        IndexOwnerKind::ParentIndex => format!(
            "index {n} is part of index {c} of the partitioned {}",
            table(&owner.table)
        ),
    }
}

/// How a name appears in a message: quoted, at most [`SHOWN_NAME_CHARS`] characters (`…`
/// after a longer one), control and format characters escaped (`\u{202e}`). A name that is
/// only looked up is never length-checked, so a message stays short whatever it holds.
/// Drivers use it too for the names in their structure messages.
pub(crate) fn shown(name: &str) -> String {
    let mut out = String::from("\"");
    for (k, c) in name.chars().enumerate() {
        if k == SHOWN_NAME_CHARS {
            out.push('…');
            break;
        }
        if fragment::is_control_or_format(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out.push('"');
    out
}

/// A column, index or table name the commit gives (`what` names it in the reason; the name
/// itself is never echoed).
pub(crate) fn check_name(d: Dialect, what: &str, name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err(format!("{what} name is empty"));
    }
    if name.contains('\0') {
        return Err(format!("{what} name contains a NUL character"));
    }
    if name.trim() != name {
        return Err(format!("{what} name starts or ends with whitespace"));
    }
    if let Some(c) = name.chars().find(|&c| fragment::is_control_or_format(c)) {
        return Err(format!("{what} name {}", fragment::control_or_format(c)));
    }
    match d {
        Dialect::Postgres if name.len() > PG_MAX_NAME_BYTES => Err(format!(
            "{what} name is longer than {PG_MAX_NAME_BYTES} bytes"
        )),
        Dialect::MySql if name.chars().count() > MYSQL_MAX_NAME_CHARS => Err(format!(
            "{what} name is longer than {MYSQL_MAX_NAME_CHARS} characters"
        )),
        Dialect::Sqlite if name.chars().count() > SQLITE_MAX_NAME_CHARS => Err(format!(
            "{what} name is longer than {SQLITE_MAX_NAME_CHARS} characters"
        )),
        _ => Ok(()),
    }
}

fn check_column_default(d: Dialect, default: &ColumnDefault) -> Result<(), String> {
    match default {
        ColumnDefault::Expression(text) => fragment::check_default(d, text).map_err(|e| e.message),
        ColumnDefault::None | ColumnDefault::Null => Ok(()),
    }
}

/// A comment to write (`""` clears one); it becomes a quoted literal, so only what the
/// engine cannot store is refused.
fn check_comment(d: Dialect, comment: &str) -> Result<(), String> {
    if d == Dialect::Sqlite {
        return Err("SQLite columns have no comments".into());
    }
    if comment.contains('\0') {
        return Err("comment contains a NUL character".into());
    }
    if d == Dialect::MySql && comment.chars().count() > MYSQL_MAX_COMMENT_CHARS {
        return Err(format!(
            "comment is longer than {MYSQL_MAX_COMMENT_CHARS} characters"
        ));
    }
    Ok(())
}

/// The statements that apply `ops` to the table of `ctx`, from the engine's generator,
/// once [`validate`] accepts them. The same function serves the preview and the commit.
pub fn plan(ctx: &DdlContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    validate(&ctx.info, ctx.dialect.dialect(), ops)?;
    match &ctx.dialect {
        DialectContext::Postgres(pg) => postgres::plan(&ctx.info, pg, ops),
        DialectContext::MySql(my) => mysql::plan(&ctx.info, my, ops),
        DialectContext::Sqlite(lite) => sqlite::plan(&ctx.info, lite, ops),
    }
}

/// The refusal of a structure commit whose table (or session) is no longer the one its plan
/// was written for: nothing ran. `SessionManager::structure_apply` returns it when the
/// preview it plans differs from the approved one, and `Session::apply_ddl` when the
/// structure it reads again under the table's lock differs from the context it was given.
pub const STRUCTURE_CHANGED: &str =
    "the table changed since this commit was reviewed: review the changes again";

/// MySQL / MariaDB: a `KILL QUERY` (the app's Cancel) interrupted a `TRUNCATE`. The rows may
/// already be gone and reading the table back cannot tell; the connection itself is still
/// good (`KILL QUERY` ends the statement, not the link).
pub const TRUNCATE_INTERRUPTED: &str = "the statement was interrupted: the table may or may not \
     have been emptied, reload it to check";

/// The refusal of a connection (or engine) that cannot edit structure yet.
pub fn not_available() -> AppError {
    AppError::new(
        ErrorKind::Invalid,
        "structure editing is not available for this connection",
    )
}

/// The refusal of a structure commit on a session with an open transaction: the DDL would
/// commit it (MySQL / MariaDB) or run inside it. Nothing ran.
pub const DDL_TX_OPEN: &str =
    "a transaction is open on this connection: commit or roll it back first";

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn alter_ops_wire_shape() {
        // Same JSON as the fixtures of src/lib/types.shape.test.ts.
        let wire = json!([
            {"kind": "addColumn", "column": {"name": "a", "typeName": "numeric(12, 2)",
                "nullable": false, "default": {"t": "expression", "v": "0"}, "comment": "it's"}},
            {"kind": "addColumn", "column": {"name": "b", "typeName": "text",
                "nullable": true, "default": {"t": "none"}, "comment": null}},
            {"kind": "alterColumn", "name": "c", "patch": {"typeName": "bigint", "default": {"t": "null"}}},
            {"kind": "alterColumn", "name": "d", "patch": {"name": "e", "nullable": true, "comment": ""}},
            {"kind": "dropColumn", "name": "f"},
            {"kind": "addIndex", "index": {"name": "i", "columns": ["a", "b"], "unique": true}},
            {"kind": "dropIndex", "name": "j"},
            {"kind": "renameTable", "name": "t2"}
        ]);
        let ops = vec![
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "a".into(),
                    type_name: "numeric(12, 2)".into(),
                    nullable: false,
                    default: ColumnDefault::Expression("0".into()),
                    comment: Some("it's".into()),
                },
            },
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "b".into(),
                    type_name: "text".into(),
                    nullable: true,
                    default: ColumnDefault::None,
                    comment: None,
                },
            },
            AlterOp::AlterColumn {
                name: "c".into(),
                patch: ColumnPatch {
                    type_name: Some("bigint".into()),
                    default: Some(ColumnDefault::Null),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::AlterColumn {
                name: "d".into(),
                patch: ColumnPatch {
                    name: Some("e".into()),
                    nullable: Some(true),
                    comment: Some(String::new()),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::DropColumn { name: "f".into() },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "i".into(),
                    columns: vec!["a".into(), "b".into()],
                    unique: true,
                },
            },
            AlterOp::DropIndex { name: "j".into() },
            AlterOp::RenameTable { name: "t2".into() },
        ];
        assert_eq!(
            serde_json::from_value::<Vec<AlterOp>>(wire.clone()).unwrap(),
            ops
        );
        assert_eq!(serde_json::to_value(&ops).unwrap(), wire);

        // A new column may leave its comment out; a patch carries only what changes.
        let col: NewColumn = serde_json::from_value(json!(
            {"name": "x", "typeName": "int", "nullable": true, "default": {"t": "none"}}
        ))
        .unwrap();
        assert_eq!(col.comment, None);
        let patch: ColumnPatch = serde_json::from_value(json!({"nullable": false})).unwrap();
        assert_eq!(
            patch,
            ColumnPatch {
                nullable: Some(false),
                ..ColumnPatch::default()
            }
        );
        assert_eq!(patch.name, None);
        assert_eq!(patch.type_name, None);
        assert_eq!(patch.default, None);
        assert_eq!(patch.comment, None);
        assert_eq!(
            serde_json::to_value(ColumnPatch::default()).unwrap(),
            json!({})
        );

        // Table actions: options left out are off.
        let actions: Vec<TableAction> = serde_json::from_value(json!([
            {"kind": "truncate"},
            {"kind": "truncate", "cascade": true, "restartIdentity": true},
            {"kind": "drop"},
            {"kind": "drop", "cascade": true}
        ]))
        .unwrap();
        assert_eq!(
            actions,
            vec![
                TableAction::Truncate {
                    cascade: false,
                    restart_identity: false
                },
                TableAction::Truncate {
                    cascade: true,
                    restart_identity: true
                },
                TableAction::Drop { cascade: false },
                TableAction::Drop { cascade: true },
            ]
        );
        assert_eq!(
            serde_json::to_value(&actions[0]).unwrap(),
            json!({"kind": "truncate", "cascade": false, "restartIdentity": false})
        );

        // What the backend sends back.
        let notes = vec![
            DdlNote::TableRebuild,
            DdlNote::NonTransactional,
            DdlNote::NotStrictSqlMode,
            DdlNote::IndexesAffected {
                names: vec!["i".into()],
            },
            DdlNote::ValuesConverted {
                columns: vec!["c".into()],
            },
            DdlNote::ConstraintsAffected {
                names: vec!["t_f_fkey".into(), "t_f_check".into()],
            },
            DdlNote::SequenceTypeKept {
                column: "id".into(),
                sequence: "t_id_seq".into(),
                type_name: "integer".into(),
            },
            DdlNote::ConstraintDropped {
                index: "t_a_key".into(),
                constraint: "t_a_key".into(),
                exclusion: false,
                partitions: 3,
            },
            DdlNote::ChildrenAffected {
                tables: vec!["public.t_2026".into()],
                count: 2,
            },
            DdlNote::Cascade,
            DdlNote::AutoIncrementReset,
            DdlNote::DeleteTriggersSkipped,
            DdlNote::ReferencedBy {
                tables: vec!["child".into()],
            },
            DdlNote::ViewsBroken {
                names: vec!["v".into()],
            },
            DdlNote::DeleteTriggersFire,
            DdlNote::TableLocked {
                waits: LockWaits::ReadsAndWrites,
            },
            DdlNote::TableLocked {
                waits: LockWaits::Writes,
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::TypeChange,
                names: vec!["c".into()],
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::Nullability,
                names: vec!["c".into()],
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::AddedDefault,
                names: vec!["c".into()],
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::IndexBuild,
                names: vec!["i".into()],
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::DropColumn,
                names: vec!["f".into()],
            },
        ];
        let plan = DdlPlan {
            statements: vec!["ALTER TABLE \"t\" DROP COLUMN \"f\"".into()],
            transactional: true,
            notes,
            rebuild: true,
        };
        let preview_wire = json!({
            "statements": ["ALTER TABLE \"t\" DROP COLUMN \"f\""],
            "transactional": true,
            "notes": [
                {"kind": "tableRebuild"},
                {"kind": "nonTransactional"},
                {"kind": "notStrictSqlMode"},
                {"kind": "indexesAffected", "names": ["i"]},
                {"kind": "valuesConverted", "columns": ["c"]},
                {"kind": "constraintsAffected", "names": ["t_f_fkey", "t_f_check"]},
                {"kind": "sequenceTypeKept", "column": "id", "sequence": "t_id_seq",
                    "typeName": "integer"},
                {"kind": "constraintDropped", "index": "t_a_key", "constraint": "t_a_key",
                    "exclusion": false, "partitions": 3},
                {"kind": "childrenAffected", "tables": ["public.t_2026"], "count": 2},
                {"kind": "cascade"},
                {"kind": "autoIncrementReset"},
                {"kind": "deleteTriggersSkipped"},
                {"kind": "referencedBy", "tables": ["child"]},
                {"kind": "viewsBroken", "names": ["v"]},
                {"kind": "deleteTriggersFire"},
                {"kind": "tableLocked", "waits": "readsAndWrites"},
                {"kind": "tableLocked", "waits": "writes"},
                {"kind": "tableRewrite", "reason": "typeChange", "names": ["c"]},
                {"kind": "tableRewrite", "reason": "nullability", "names": ["c"]},
                {"kind": "tableRewrite", "reason": "addedDefault", "names": ["c"]},
                {"kind": "tableRewrite", "reason": "indexBuild", "names": ["i"]},
                {"kind": "tableRewrite", "reason": "dropColumn", "names": ["f"]}
            ]
        });
        assert_eq!(serde_json::to_value(plan.preview()).unwrap(), preview_wire);
        // And what the interface sends back with the commit, as what was approved.
        let approved: StructurePreview = serde_json::from_value(preview_wire).unwrap();
        assert_eq!(approved, plan.preview());
        let failed = StructureOutcome {
            applied: false,
            failed_index: Some(1),
            error: Some(AppError::new(ErrorKind::Query, "boom")),
            committed: 0,
        };
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({"applied": false, "failedIndex": 1,
                "error": {"kind": "query", "message": "boom"}, "committed": 0})
        );
        let done = StructureOutcome {
            applied: true,
            failed_index: None,
            error: None,
            committed: 0,
        };
        assert_eq!(
            serde_json::to_value(&done).unwrap(),
            json!({"applied": true, "failedIndex": null, "error": null, "committed": 0})
        );
    }

    /// One note of every kind, as `tests/fixtures/structure/ddl-notes.json` writes them: the
    /// changes panel's test (`src/features/structure/notes.test.ts`) checks that each has
    /// its own words (#560 gate 7). A new kind fails to compile here until it is added to the
    /// list, then fails the comparison until it is in the fixture.
    #[test]
    fn every_note_kind_is_in_the_shared_fixture() {
        let notes = vec![
            DdlNote::TableRebuild,
            DdlNote::NonTransactional,
            DdlNote::NotStrictSqlMode,
            DdlNote::IndexesAffected {
                names: vec!["t_a_idx".into()],
            },
            DdlNote::ValuesConverted {
                columns: vec!["a".into()],
            },
            DdlNote::ConstraintsAffected {
                names: vec!["t_a_fkey".into()],
            },
            DdlNote::ConstraintDropped {
                index: "t_a_key".into(),
                constraint: "t_a_key".into(),
                exclusion: false,
                partitions: 0,
            },
            DdlNote::SequenceTypeKept {
                column: "id".into(),
                sequence: "t_id_seq".into(),
                type_name: "integer".into(),
            },
            DdlNote::Cascade,
            DdlNote::AutoIncrementReset,
            DdlNote::DeleteTriggersSkipped,
            DdlNote::ReferencedBy {
                tables: vec!["child".into()],
            },
            DdlNote::ViewsBroken {
                names: vec!["v".into()],
            },
            DdlNote::DeleteTriggersFire,
            DdlNote::TableLocked {
                waits: LockWaits::ReadsAndWrites,
            },
            DdlNote::TableRewrite {
                reason: RewriteReason::TypeChange,
                names: vec!["a".into()],
            },
            DdlNote::ChildrenAffected {
                tables: vec!["public.t_2026".into()],
                count: 2,
            },
        ];
        let mut covered = std::collections::BTreeSet::new();
        for note in &notes {
            // Exhaustive on purpose: no `_` arm.
            let kind = match note {
                DdlNote::TableRebuild => 0,
                DdlNote::NonTransactional => 1,
                DdlNote::NotStrictSqlMode => 2,
                DdlNote::IndexesAffected { .. } => 3,
                DdlNote::ValuesConverted { .. } => 4,
                DdlNote::ConstraintsAffected { .. } => 5,
                DdlNote::ConstraintDropped { .. } => 6,
                DdlNote::SequenceTypeKept { .. } => 7,
                DdlNote::Cascade => 8,
                DdlNote::AutoIncrementReset => 9,
                DdlNote::DeleteTriggersSkipped => 10,
                DdlNote::ReferencedBy { .. } => 11,
                DdlNote::ViewsBroken { .. } => 12,
                DdlNote::DeleteTriggersFire => 13,
                DdlNote::TableLocked { .. } => 14,
                DdlNote::TableRewrite { .. } => 15,
                DdlNote::ChildrenAffected { .. } => 16,
            };
            covered.insert(kind);
        }
        assert_eq!(covered.len(), 17, "one note of each kind");
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/structure/ddl-notes.json"
        ))
        .unwrap();
        assert_eq!(serde_json::to_value(&notes).unwrap(), fixture);
    }

    /// Each engine (and `table_action`) tests its own refusal until its task writes it.
    #[test]
    fn not_available_is_invalid() {
        let err = not_available();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "structure editing is not available for this connection"
        );
    }

    // ---- validate ----

    use crate::driver::ObjectRef;
    use crate::driver::meta::IndexInfo;
    use Dialect::{MySql, Postgres, Sqlite};

    const ALL: [Dialect; 3] = [Postgres, MySql, Sqlite];

    fn column(name: &str) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: "int".into(),
            base_type: "int".into(),
            nullable: true,
            default: None,
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        }
    }

    fn index(name: &str, columns: &[&str], primary: bool) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique: primary,
            primary,
            definition: None,
            owner: None,
        }
    }

    /// `s.t (id primary key, a, b, g generated)`, indexes `t_pkey` (primary) and `t_a_idx`.
    fn table() -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some("s".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![
                column("id"),
                column("a"),
                column("b"),
                ColumnInfo {
                    generated: true,
                    ..column("g")
                },
            ],
            primary_key: vec!["id".into()],
            indexes: vec![
                index("t_pkey", &["id"], true),
                index("t_a_idx", &["a"], false),
            ],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn new_column(name: &str) -> NewColumn {
        NewColumn {
            name: name.into(),
            type_name: "int".into(),
            nullable: true,
            default: ColumnDefault::None,
            comment: None,
        }
    }

    fn add(name: &str) -> AlterOp {
        AlterOp::AddColumn {
            column: new_column(name),
        }
    }

    fn add_commented(name: &str, comment: Option<&str>) -> AlterOp {
        AlterOp::AddColumn {
            column: NewColumn {
                comment: comment.map(Into::into),
                ..new_column(name)
            },
        }
    }

    fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
        AlterOp::AlterColumn {
            name: name.into(),
            patch,
        }
    }

    fn rename(from: &str, to: &str) -> AlterOp {
        alter(
            from,
            ColumnPatch {
                name: Some(to.into()),
                ..ColumnPatch::default()
            },
        )
    }

    fn not_null(name: &str) -> AlterOp {
        alter(
            name,
            ColumnPatch {
                nullable: Some(false),
                ..ColumnPatch::default()
            },
        )
    }

    fn comment(name: &str, text: &str) -> AlterOp {
        alter(
            name,
            ColumnPatch {
                comment: Some(text.into()),
                ..ColumnPatch::default()
            },
        )
    }

    fn drop_column(name: &str) -> AlterOp {
        AlterOp::DropColumn { name: name.into() }
    }

    fn add_index(name: &str, columns: &[&str]) -> AlterOp {
        AlterOp::AddIndex {
            index: NewIndex {
                name: name.into(),
                columns: columns.iter().map(|c| c.to_string()).collect(),
                unique: false,
            },
        }
    }

    fn drop_index(name: &str) -> AlterOp {
        AlterOp::DropIndex { name: name.into() }
    }

    fn rename_table(name: &str) -> AlterOp {
        AlterOp::RenameTable { name: name.into() }
    }

    /// `validate`'s verdict: `Err(message)` for an `Invalid` refusal.
    fn check(d: Dialect, info: &TableInfo, ops: &[AlterOp]) -> Result<(), String> {
        validate(info, d, ops).map_err(|e| {
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
            e.message
        })
    }

    #[track_caller]
    fn ok(d: Dialect, info: &TableInfo, ops: &[AlterOp]) {
        assert_eq!(check(d, info, ops), Ok(()), "{d:?}: {ops:?}");
    }

    #[track_caller]
    fn refused(d: Dialect, info: &TableInfo, ops: &[AlterOp], why: &str) {
        assert_eq!(check(d, info, ops), Err(why.to_string()), "{d:?}: {ops:?}");
    }

    #[test]
    fn valid_commit_passes() {
        let t = table();
        for d in ALL {
            ok(
                d,
                &t,
                &[
                    AlterOp::AddColumn {
                        column: NewColumn {
                            name: "x".into(),
                            type_name: "numeric(12, 2)".into(),
                            nullable: false,
                            default: ColumnDefault::Expression("0".into()),
                            comment: Some(String::new()),
                        },
                    },
                    alter(
                        "a",
                        ColumnPatch {
                            type_name: Some("bigint".into()),
                            nullable: Some(false),
                            default: Some(ColumnDefault::Null),
                            ..ColumnPatch::default()
                        },
                    ),
                    rename("b", "b2"),
                    add_index("t_b2_x_idx", &["b2", "x"]),
                    drop_index("t_a_idx"),
                    rename_table("t2"),
                ],
            );
        }
    }

    #[test]
    fn unknown_and_duplicate_names() {
        let t = table();
        for d in ALL {
            let no = |ops: &[AlterOp], why: &str| refused(d, &t, ops, why);
            no(&[not_null("zz")], "change 0: column \"zz\" does not exist");
            no(
                &[drop_column("zz")],
                "change 0: column \"zz\" does not exist",
            );
            no(&[drop_index("zz")], "change 0: index \"zz\" does not exist");
            // Existing names are looked up as the table has them.
            no(&[not_null("A")], "change 0: column \"A\" does not exist");
            no(&[add("a")], "change 0: a column named \"a\" already exists");
            no(
                &[rename("a", "b")],
                "change 0: a column named \"b\" already exists",
            );
            no(
                &[add("x"), add("x")],
                "change 1: change 0 already names a column \"x\"",
            );
            no(
                &[rename("a", "x"), add("x")],
                "change 1: change 0 already names a column \"x\"",
            );
            no(
                &[add("x"), rename("a", "x")],
                "change 1: change 0 already names a column \"x\"",
            );
            // One change per existing column.
            no(
                &[not_null("a"), drop_column("a")],
                "change 1: column \"a\" is already changed by change 0",
            );
            no(
                &[rename("a", "x"), not_null("a")],
                "change 1: column \"a\" is already changed by change 0",
            );
            no(
                &[drop_column("a"), drop_column("a")],
                "change 1: column \"a\" is already changed by change 0",
            );
            no(
                &[add_index("t_a_idx", &["b"])],
                "change 0: an index named \"t_a_idx\" already exists",
            );
            no(
                &[add_index("i", &["a"]), add_index("i", &["b"])],
                "change 1: change 0 already adds an index named \"i\"",
            );
            no(
                &[drop_index("t_a_idx"), drop_index("t_a_idx")],
                "change 1: index \"t_a_idx\" is already dropped by change 0",
            );
            no(
                &[add_index("i", &["a", "b", "a"])],
                "change 0: column \"a\" is twice in the index",
            );
        }
        // Names that differ only by case are one name on MySQL and SQLite, two on PostgreSQL.
        for d in [MySql, Sqlite] {
            refused(
                d,
                &t,
                &[add("A")],
                "change 0: a column named \"A\" already exists",
            );
            refused(
                d,
                &t,
                &[add_index("T_A_IDX", &["b"])],
                "change 0: an index named \"T_A_IDX\" already exists",
            );
            refused(
                d,
                &t,
                &[add_index("i", &["a", "A"])],
                "change 0: column \"A\" is twice in the index",
            );
        }
        ok(Postgres, &t, &[add("A"), add_index("T_A_IDX", &["b"])]);
    }

    #[test]
    fn dropped_or_renamed_name_cannot_be_reused() {
        let t = table();
        let reuse = |i: usize, name: &str, j: usize| {
            format!(
                "change {i}: column \"{name}\" is dropped or renamed by change {j}: commit \
                 that first, then reuse its name"
            )
        };
        for d in ALL {
            let no = |ops: &[AlterOp], why: String| refused(d, &t, ops, &why);
            no(&[drop_column("a"), add("a")], reuse(1, "a", 0));
            no(&[add("a"), drop_column("a")], reuse(0, "a", 1));
            no(&[rename("a", "x"), add("a")], reuse(1, "a", 0));
            no(&[rename("a", "x"), rename("b", "a")], reuse(1, "a", 0));
            // A swap reuses a name too.
            no(&[rename("a", "b"), rename("b", "a")], reuse(0, "b", 1));
            refused(
                d,
                &t,
                &[drop_index("t_a_idx"), add_index("t_a_idx", &["b"])],
                "change 1: index \"t_a_idx\" is dropped by change 0: commit that first, then \
                 reuse its name",
            );
            ok(d, &t, &[rename("a", "x"), add("y"), rename("b", "z")]);
            // A column may change the case of its own name.
            ok(d, &t, &[rename("a", "A")]);
        }
        for d in [MySql, Sqlite] {
            refused(
                d,
                &t,
                &[drop_column("a"), add("A")],
                reuse(1, "a", 0).as_str(),
            );
        }
        ok(Postgres, &t, &[drop_column("a"), add("A")]);
    }

    #[test]
    fn primary_key_and_last_column_cannot_be_dropped() {
        let t = table();
        let pair = TableInfo {
            columns: vec![column("x"), column("y")],
            primary_key: vec![],
            indexes: vec![],
            row_key: None,
            ..table()
        };
        let last = "cannot drop every column of the table";
        for d in ALL {
            refused(
                d,
                &t,
                &[drop_column("id")],
                "change 0: column \"id\" is part of the primary key",
            );
            refused(
                d,
                &t,
                &[drop_index("t_pkey")],
                "change 0: the primary key index cannot be dropped",
            );
            // A primary key column may still be renamed or changed.
            ok(d, &t, &[rename("id", "key")]);
            ok(
                d,
                &t,
                &[alter(
                    "id",
                    ColumnPatch {
                        type_name: Some("bigint".into()),
                        ..ColumnPatch::default()
                    },
                )],
            );
            ok(d, &pair, &[drop_column("x")]);
            refused(
                d,
                &pair,
                &[drop_column("x"), drop_column("y")],
                &format!("change 1: {last}"),
            );
            // Even with a column added in the same commit.
            refused(
                d,
                &pair,
                &[drop_column("y"), add("z"), drop_column("x")],
                &format!("change 2: {last}"),
            );
        }
        // SQLite: the index of a UNIQUE or PRIMARY KEY constraint goes with the constraint.
        let lite = TableInfo {
            indexes: vec![index("sqlite_autoindex_t_1", &["b"], false)],
            ..table()
        };
        refused(
            Sqlite,
            &lite,
            &[drop_index("sqlite_autoindex_t_1")],
            "change 0: index \"sqlite_autoindex_t_1\" belongs to a UNIQUE or PRIMARY KEY \
             constraint of the table",
        );
        ok(Postgres, &lite, &[drop_index("sqlite_autoindex_t_1")]);
    }

    /// An index a primary key, a foreign key or a parent index needs (issue #639) is not
    /// dropped, on any engine, even with a valid change before it: the commit is refused
    /// before any SQL is written. The index of a UNIQUE or EXCLUDE constraint of the table
    /// passes (the generator drops the constraint).
    #[test]
    fn index_a_key_or_parent_needs_is_not_dropped() {
        use crate::driver::meta::{IndexOwner, IndexOwnerKind as K};
        let owned = |name: &str, kind: K, owner: &str, table: Option<(&str, &str)>| IndexInfo {
            owner: Some(IndexOwner {
                kind,
                name: owner.into(),
                table: table.map(|(s, t)| ObjectRef {
                    schema: Some(s.into()),
                    name: t.into(),
                }),
            }),
            ..index(name, &["b"], false)
        };
        let t = TableInfo {
            indexes: vec![
                owned("t_b_key", K::Unique, "t_b_key", None),
                owned("t_b_excl", K::Exclusion, "t_b_excl", None),
                owned("t_b_pk", K::PrimaryKey, "t_b_pk", None),
                owned("t_b_uidx", K::ForeignKey, "child_b_fkey", Some(("other", "child"))),
                owned("t_b_here", K::ForeignKey, "line_b_fkey", Some(("s", "line"))),
                owned("t1_b_idx", K::ParentIndex, "t_b_idx", Some(("s", "t"))),
                owned("t_b_self", K::ForeignKey, "t_b_fkey", None),
                index("t_a_idx", &["a"], false),
            ],
            ..table()
        };
        assert_eq!(t.object.schema.as_deref(), Some("s"));
        for d in ALL {
            for (name, why) in [
                (
                    "t_b_pk",
                    "index \"t_b_pk\" belongs to the PRIMARY KEY constraint \"t_b_pk\" of the table",
                ),
                (
                    "t_b_uidx",
                    "index \"t_b_uidx\" is needed by the foreign key \"child_b_fkey\" of table \
                     \"other\".\"child\"",
                ),
                (
                    "t_b_here",
                    "index \"t_b_here\" is needed by the foreign key \"line_b_fkey\" of table \
                     \"line\"",
                ),
                (
                    "t1_b_idx",
                    "index \"t1_b_idx\" is part of index \"t_b_idx\" of the partitioned table \
                     \"t\"",
                ),
                (
                    "t_b_self",
                    "index \"t_b_self\" is needed by the foreign key \"t_b_fkey\" of this table",
                ),
            ] {
                refused(
                    d,
                    &t,
                    &[drop_index("t_a_idx"), drop_index(name)],
                    &format!("change 1: {why}"),
                );
            }
            ok(
                d,
                &t,
                &[drop_index("t_a_idx"), drop_index("t_b_key"), drop_index("t_b_excl")],
            );
        }
    }

    #[test]
    fn generated_column_type_and_default_are_frozen() {
        let t = table();
        let frozen = "change 0: column \"g\" is generated: its type and default cannot change";
        for d in ALL {
            for patch in [
                ColumnPatch {
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
                ColumnPatch {
                    default: Some(ColumnDefault::Expression("1".into())),
                    ..ColumnPatch::default()
                },
                ColumnPatch {
                    default: Some(ColumnDefault::Null),
                    ..ColumnPatch::default()
                },
                ColumnPatch {
                    default: Some(ColumnDefault::None),
                    ..ColumnPatch::default()
                },
            ] {
                refused(d, &t, &[alter("g", patch)], frozen);
            }
            ok(d, &t, &[rename("g", "g2")]);
            ok(d, &t, &[not_null("g")]);
        }
        ok(Postgres, &t, &[comment("g", "computed")]);
    }

    #[test]
    fn sqlite_has_no_comments() {
        let t = table();
        let none = "change 0: SQLite columns have no comments";
        refused(Sqlite, &t, &[add_commented("x", Some("c"))], none);
        refused(Sqlite, &t, &[comment("a", "c")], none);
        refused(Sqlite, &t, &[comment("a", "")], none);
        ok(
            Sqlite,
            &t,
            &[add_commented("x", Some("")), add_commented("y", None)],
        );
        for d in [Postgres, MySql] {
            ok(
                d,
                &t,
                &[
                    add_commented("x", Some("c")),
                    comment("a", "c"),
                    comment("b", ""),
                ],
            );
        }
    }

    #[test]
    fn comments_with_nul_or_too_long_are_refused() {
        let t = table();
        for d in [Postgres, MySql] {
            let nul = "change 0: comment contains a NUL character";
            refused(d, &t, &[add_commented("x", Some("a\0b"))], nul);
            refused(d, &t, &[comment("a", "\0")], nul);
        }
        // MySQL / MariaDB cut a longer comment, with only a warning outside strict mode.
        refused(
            MySql,
            &t,
            &[comment("a", &"é".repeat(1025))],
            "change 0: comment is longer than 1024 characters",
        );
        ok(MySql, &t, &[comment("a", &"é".repeat(1024))]);
        ok(Postgres, &t, &[comment("a", &"é".repeat(5000))]);
    }

    #[test]
    fn index_columns_follow_pending_renames_adds_and_drops() {
        let t = table();
        let unknown = |i: usize, c: &str| {
            format!("change {i}: column \"{c}\" of the index is not in the table after this commit")
        };
        for d in ALL {
            ok(d, &t, &[rename("a", "x"), add_index("i", &["x"])]);
            ok(d, &t, &[add_index("i", &["x"]), rename("a", "x")]);
            ok(d, &t, &[add("c"), add_index("i", &["c", "b"])]);
            ok(d, &t, &[add_index("i", &["c"]), add("c")]);
            refused(
                d,
                &t,
                &[rename("a", "x"), add_index("i", &["a"])],
                &unknown(1, "a"),
            );
            refused(
                d,
                &t,
                &[drop_column("b"), add_index("i", &["b"])],
                &unknown(1, "b"),
            );
            refused(d, &t, &[add_index("i", &["zz"])], &unknown(0, "zz"));
            refused(
                d,
                &t,
                &[add_index("i", &[])],
                "change 0: an index needs at least one column",
            );
        }
        // Column names match like the engine matches them.
        ok(MySql, &t, &[add_index("i", &["A"])]);
        ok(Sqlite, &t, &[add_index("i", &["A"])]);
        refused(Postgres, &t, &[add_index("i", &["A"])], &unknown(0, "A"));
    }

    #[test]
    fn identifier_length_limits() {
        let t = table();
        let ops = |name: &str| {
            [
                ("column", add(name)),
                ("column", rename("a", name)),
                ("index", add_index(name, &["b"])),
                ("table", rename_table(name)),
            ]
        };
        // PostgreSQL keeps 63 bytes of a name: 61 + a two-byte character fits, 62 + one does not.
        let pg_fits = format!("{}é", "a".repeat(61));
        let pg_long = format!("{}é", "a".repeat(62));
        assert_eq!(
            (pg_fits.len(), pg_long.len(), pg_long.chars().count()),
            (63, 64, 63)
        );
        for (_, op) in ops(&pg_fits) {
            ok(Postgres, &t, &[op]);
        }
        for (what, op) in ops(&pg_long) {
            let op = std::slice::from_ref(&op);
            refused(
                Postgres,
                &t,
                op,
                &format!("change 0: {what} name is longer than 63 bytes"),
            );
            // 63 characters: fine on MySQL and SQLite.
            ok(MySql, &t, op);
            ok(Sqlite, &t, op);
        }
        // MySQL / MariaDB count characters, up to 64.
        for (_, op) in ops(&"é".repeat(64)) {
            ok(MySql, &t, &[op]);
        }
        for (what, op) in ops(&"é".repeat(65)) {
            refused(
                MySql,
                &t,
                &[op],
                &format!("change 0: {what} name is longer than 64 characters"),
            );
        }
        // SQLite has no limit of its own: 255 characters keep a name readable.
        for (_, op) in ops(&"é".repeat(255)) {
            ok(Sqlite, &t, &[op]);
        }
        for (what, op) in ops(&"é".repeat(256)) {
            refused(
                Sqlite,
                &t,
                &[op],
                &format!("change 0: {what} name is longer than 255 characters"),
            );
        }
    }

    #[test]
    fn names_are_not_empty_padded_or_nul() {
        let t = table();
        for d in ALL {
            for (name, why) in [
                ("", "is empty"),
                ("  ", "is empty"),
                (" x", "starts or ends with whitespace"),
                ("x ", "starts or ends with whitespace"),
                ("x\n", "starts or ends with whitespace"),
                ("x\0y", "contains a NUL character"),
                // Control and format characters could make the preview misread.
                (
                    "x\u{202E}y",
                    "contains the control or format character U+202E",
                ),
                (
                    "\u{FEFF}x",
                    "contains the control or format character U+FEFF",
                ),
                (
                    "x\u{200B}y",
                    "contains the control or format character U+200B",
                ),
                (
                    "x\u{0B}y",
                    "contains the control or format character U+000B",
                ),
                ("x\ry", "contains the control or format character U+000D"),
                ("x\ny", "contains the control or format character U+000A"),
                (
                    "x\u{2029}y",
                    "contains the control or format character U+2029",
                ),
            ] {
                for (what, op) in [
                    ("column", add(name)),
                    ("column", rename("a", name)),
                    ("index", add_index(name, &["b"])),
                    ("table", rename_table(name)),
                ] {
                    refused(d, &t, &[op], &format!("change 0: {what} name {why}"));
                }
            }
            // Inner spaces are fine (the name is quoted).
            ok(d, &t, &[add("my column"), rename_table("my table")]);
        }
    }

    #[test]
    fn views_and_empty_lists_refused() {
        let t = table();
        let view = TableInfo {
            kind: ObjectKind::View,
            ..table()
        };
        for d in ALL {
            // The whole list: no change index.
            refused(d, &view, &[not_null("a")], "\"t\" is a view");
            refused(d, &view, &[], "\"t\" is a view");
            refused(d, &t, &[], "nothing to change");
            refused(
                d,
                &t,
                &[alter("a", ColumnPatch::default())],
                "change 0: nothing to change on column \"a\"",
            );
            refused(
                d,
                &t,
                &[rename("a", "a")],
                "change 0: column \"a\" already has that name",
            );
            refused(
                d,
                &t,
                &[rename_table("t")],
                "change 0: the table is already named \"t\"",
            );
            refused(
                d,
                &t,
                &[rename_table("u"), rename_table("v")],
                "change 1: the table is already renamed by change 0",
            );
            ok(d, &t, &[rename_table("u")]);
        }
    }

    #[test]
    fn error_names_the_change_index() {
        let t = table();
        for d in ALL {
            // The first refused change in list order, 0-based, as `refusedChange` reads it.
            refused(
                d,
                &t,
                &[
                    add("x"),
                    not_null("b"),
                    alter(
                        "a",
                        ColumnPatch {
                            type_name: Some("int; drop table t".into()),
                            ..ColumnPatch::default()
                        },
                    ),
                    drop_column("zz"),
                ],
                "change 2: type: a ';' would end the statement",
            );
            refused(
                d,
                &t,
                &[
                    add("x"),
                    AlterOp::AddColumn {
                        column: NewColumn {
                            default: ColumnDefault::Expression("0 -- x".into()),
                            ..new_column("y")
                        },
                    },
                ],
                "change 1: default: comments are not allowed",
            );
            refused(
                d,
                &t,
                &[AlterOp::AddColumn {
                    column: NewColumn {
                        type_name: "'abc".into(),
                        ..new_column("y")
                    },
                }],
                "change 0: type: unterminated quote",
            );
            refused(
                d,
                &t,
                &[alter(
                    "b",
                    ColumnPatch {
                        default: Some(ColumnDefault::Expression("1, 2".into())),
                        ..ColumnPatch::default()
                    },
                )],
                "change 0: default: more than one expression (a ',' outside parentheses)",
            );
        }
    }

    #[test]
    fn plan_validates_before_the_engine() {
        for dialect in [
            DialectContext::Postgres(postgres::PgContext::default()),
            DialectContext::MySql(mysql::MyContext::default()),
            DialectContext::Sqlite(sqlite::SqliteContext::default()),
        ] {
            let ctx = DdlContext {
                info: table(),
                dialect: dialect.clone(),
            };
            let message =
                |ctx: &DdlContext, ops: &[AlterOp]| plan(ctx, ops).err().map(|e| e.message);
            assert_eq!(message(&ctx, &[]), Some("nothing to change".into()));
            assert_eq!(
                message(&ctx, &[drop_column("zz")]),
                Some("change 0: column \"zz\" does not exist".into())
            );
            // The engine's dialect: SQLite refuses a comment the others take.
            let sqlite_comment: Option<String> =
                Some("change 0: SQLite columns have no comments".into());
            assert_eq!(
                message(&ctx, &[comment("a", "c")]) == sqlite_comment,
                ctx.dialect.dialect() == Sqlite,
                "{dialect:?}"
            );
            let view = DdlContext {
                info: TableInfo {
                    kind: ObjectKind::View,
                    ..table()
                },
                dialect,
            };
            assert_eq!(
                message(&view, &[not_null("a")]),
                Some("\"t\" is a view".into())
            );
        }
        assert_eq!(
            DialectContext::Postgres(postgres::PgContext::default()).dialect(),
            Postgres
        );
        assert_eq!(
            DialectContext::MySql(mysql::MyContext::default()).dialect(),
            MySql
        );
        assert_eq!(
            DialectContext::Sqlite(sqlite::SqliteContext::default()).dialect(),
            Sqlite
        );
    }

    #[test]
    fn sql_server_is_not_available() {
        let err = validate(&table(), Dialect::SqlServer, &[add("x")]).expect_err("fail closed");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, not_available().message);
    }

    #[test]
    fn clickhouse_is_not_available() {
        let err = validate(&table(), Dialect::ClickHouse, &[add("x")]).expect_err("fail closed");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, not_available().message);
    }

    /// The frontend's `refusedChange` (`/^change (\d+): /`): the change a refusal names.
    fn refused_change(message: &str) -> Option<usize> {
        let rest = message.strip_prefix("change ")?;
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits == 0 || !rest[digits..].starts_with(": ") {
            return None;
        }
        rest[..digits].parse().ok()
    }

    /// The change index always comes from the code, never from a name.
    #[test]
    fn a_name_cannot_pass_for_a_change_index() {
        let tricky = "change 0: x";
        let view = TableInfo {
            kind: ObjectKind::View,
            object: ObjectRef {
                schema: Some("s".into()),
                name: tricky.into(),
            },
            ..table()
        };
        for d in ALL {
            let err = check(d, &view, &[not_null("a")]).expect_err("a view");
            assert_eq!(err, "\"change 0: x\" is a view");
            assert_eq!(refused_change(&err), None, "{err}");
            let err = check(d, &table(), &[add("x"), drop_column("change 7: y")])
                .expect_err("unknown column");
            assert_eq!(refused_change(&err), Some(1), "{err}");
            let err = check(d, &table(), &[]).expect_err("nothing");
            assert_eq!(refused_change(&err), None, "{err}");
        }
        assert_eq!(refused_change("change 12: why"), Some(12));
    }

    /// A name that is only looked up is never length-checked: messages show at most a
    /// short, escaped prefix of it.
    #[test]
    fn messages_stay_short_with_huge_names() {
        let t = table();
        for huge in ["a".repeat(1 << 20), "\u{202E}".repeat(1 << 18)] {
            let view = TableInfo {
                kind: ObjectKind::View,
                object: ObjectRef {
                    schema: None,
                    name: huge.clone(),
                },
                ..table()
            };
            for d in ALL {
                let mut messages = vec![check(d, &view, &[]).expect_err("a view")];
                for op in [
                    not_null(&huge),
                    drop_column(&huge),
                    drop_index(&huge),
                    add_index("i", &[huge.as_str()]),
                    add(&huge),
                    rename("a", &huge),
                    add_index(&huge, &["b"]),
                    rename_table(&huge),
                ] {
                    messages.push(check(d, &t, &[op]).expect_err("refused"));
                }
                for m in messages {
                    let head: String = m.chars().take(80).collect();
                    assert!(m.len() < 1024, "{d:?}: {} bytes: {head}", m.len());
                    assert!(!m.contains('\u{202E}'), "{d:?}: not escaped: {head}");
                }
            }
        }
        // Escaped and cut, but recognisable.
        let err = check(
            Postgres,
            &t,
            &[drop_column(&format!("{}\u{202E}z", "x".repeat(70)))],
        )
        .expect_err("unknown");
        assert_eq!(
            err,
            format!("change 0: column \"{}…\" does not exist", "x".repeat(64))
        );
        let err = check(Postgres, &t, &[drop_column("x\u{202E}y")]).expect_err("unknown");
        assert_eq!(err, "change 0: column \"x\\u{202e}y\" does not exist");
    }
}
