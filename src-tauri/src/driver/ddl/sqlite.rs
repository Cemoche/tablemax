//! SQLite ALTER generation (spec §4): direct `ALTER TABLE` statements when SQLite has one for
//! every change of the commit, else a table rebuild in one transaction, following the
//! procedure of SQLite's documentation ("Making Other Kinds Of Table Schema Changes",
//! <https://www.sqlite.org/lang_altertable.html>), in its order.
//!
//! **Direct** (`rebuild: false`), in this order whatever the order of the changes:
//! 1. `DROP INDEX "s"."i"` (indexes of the table, in table-info order);
//! 2. `ALTER TABLE "s"."t" DROP COLUMN "c"` (table order), only for a column SQLite's own
//!    DROP COLUMN takes: not in the primary key, without its own `UNIQUE`, `PRIMARY KEY` or
//!    `REFERENCES`, in no index left after the commit, named by nothing else of the
//!    definition (`CreateTable::mentions`);
//! 3. `ALTER TABLE "s"."t" RENAME COLUMN "a" TO "b"` (table order);
//! 4. `ALTER TABLE "s"."t" ADD COLUMN …` (order of the changes), only for a column nullable
//!    or with a non-null literal default (number, string, blob, `TRUE` / `FALSE`): SQLite
//!    refuses `NOT NULL` without one, `CURRENT_*` and parenthesized defaults;
//! 5. `CREATE [UNIQUE] INDEX "s"."i" ON "t" (…)` (the schema qualifies the index, never the
//!    table: in an attached database the table is the index's);
//! 6. `ALTER TABLE "s"."t" RENAME TO "t2"` (the new name is never qualified).
//!
//! **Rebuild** (`rebuild: true`, note `TableRebuild`) for everything else: a type,
//! nullability or default change, an added or dropped column SQLite's ALTER refuses. Steps 1,
//! 2, 10, 11 and 12 of SQLite's procedure are the executor's (see "Execution protocol"); the
//! plan holds steps 3 to 9, in this order:
//! 1. `DROP TRIGGER` then `DROP VIEW` of the dependents: every trigger and view of the schema
//!    that names the table, or a view that does, transitively (step 3 keeps their SQL in the
//!    plan; dropped first because SQLite's RENAME fails while one of them names a missing
//!    table, and so that none is left pointing at the old table);
//! 2. `CREATE TABLE "s"."<t>__tablemax_new" …`: the stored `CREATE TABLE` rewritten by
//!    `sqlite_create` (only the changed columns are written again: constraints, `COLLATE`,
//!    `CHECK`, `AUTOINCREMENT`, `WITHOUT ROWID`, `STRICT` stay as they are), under a free
//!    name (`_2`, `_3`… when taken; step 4);
//! 3. `INSERT OR ABORT INTO "s"."<tmp>" (<kept columns>, rowid) SELECT … FROM "s"."t"`: the
//!    columns kept, without the generated ones; the rowid of a rowid table, under the first
//!    of `rowid`, `_rowid_`, `oid` that no column takes (refused when all three are); `OR
//!    ABORT` overrides the table's own `ON CONFLICT REPLACE / IGNORE`, so a row is copied or
//!    the commit fails, never dropped or replaced (step 5);
//! 4. AUTOINCREMENT: the `sqlite_sequence` row of the table copied to the new table's name
//!    in SQL (`DELETE` then `INSERT … SELECT`), so that the counter, the absence of a row
//!    included, survives the drop and moves with the rename;
//! 5. `DROP TABLE "s"."t"` then `ALTER TABLE "s"."<tmp>" RENAME TO "t"` (steps 6 and 7; never
//!    the other way round: renaming the old table first corrupts its references);
//! 6. the explicit indexes of the table from their stored SQL, except those the commit
//!    drops and those on a dropped column (note `IndexesAffected`); then the views, then the
//!    triggers dropped in 1, from their stored SQL (steps 8 and 9; views first, for the
//!    `INSTEAD OF` triggers on them). The only edit to a stored text is the schema qualifier
//!    put on the object's own name, so that it is created in the table's schema;
//! 7. the added indexes, then the table rename (SQLite's RENAME carries it into the
//!    recreated triggers and views, and into the foreign keys of other tables).
//!
//! **Execution protocol** (Task 10's `apply_ddl`; `DdlPlan` has no field for what runs
//! outside the transaction, so it is fixed here for every SQLite plan, keyed on `rebuild`):
//! on ONE connection, under one lock, nothing else running on it:
//! 1. read `PRAGMA foreign_keys` and `PRAGMA legacy_alter_table` (outside any transaction),
//!    and refuse when `PRAGMA writable_schema` is on (SQLite's RENAME then keeps going past
//!    schema errors instead of failing);
//! 2. when `plan.rebuild` and foreign keys are on: `PRAGMA foreign_keys = OFF`, then read it
//!    back and stop before `BEGIN` unless it reads 0 (inside a transaction this pragma is a
//!    silent no-op, and then the plan's `DROP TABLE` cascades into child tables);
//! 3. when `legacy_alter_table` is on: `PRAGMA legacy_alter_table = OFF` (with it on, a
//!    table rename leaves the triggers, views and other tables' foreign keys on the old
//!    name);
//! 4. `BEGIN IMMEDIATE`;
//! 5. each statement on its own (`prepare` one statement, never `execute_batch`), in order;
//!    a statement that fails, or returns a row, fails the commit;
//! 6. when `plan.rebuild`: `PRAGMA "<schema>".foreign_key_check`; any row fails the commit
//!    (name up to 5 rows in the message: table, rowid, parent);
//! 7. `COMMIT`;
//! 8. on every exit path (a failed statement, a failed check, a failed `COMMIT`, a cancel or
//!    interrupt, an error reading anything): `ROLLBACK` while the connection is in a
//!    transaction (`!is_autocommit()`), THEN restore `legacy_alter_table` and `foreign_keys`
//!    to the values read in 1 (never a hard-coded `ON`; `foreign_keys` only after the
//!    transaction ended, or the restore is a no-op).
//!
//! Before anything is planned, everything the rebuild could break is refused with a
//! "change <i>: …" message (see [`plan`]); what SQLite can only find in the data (a NULL in a
//! column made NOT NULL, a value a STRICT type refuses, a duplicate under a new type, a
//! foreign key no longer met) fails the commit, rolled back whole.
//!
//! Text written into a statement: identifiers through `sql::quote_ident` (a NUL refused),
//! literals through `sql::quote_literal`, typed types and defaults only through the
//! `sqlite_create` setters (checked as one type name / one expression, written verbatim),
//! stored SQL of dependents as stored (one schema qualifier added to its name).

use std::collections::{HashMap, HashSet};

use super::sqlite_create::{self, ColumnDef, ConstraintKind, CreateTable, Item, Kind, Tok};
use super::{AlterOp, ColumnDefault, ColumnPatch, DdlNote, DdlPlan, NewColumn, NewIndex, shown};
use crate::driver::meta::TableInfo;
use crate::driver::sql::{quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};

const LITE: Dialect = Dialect::Sqlite;

/// The rebuild's temporary table is `<table>` followed by this (then `_2`, `_3`… when the
/// name is taken).
pub const TEMP_SUFFIX: &str = "__tablemax_new";

/// The names of the rowid; a column of that name hides it.
const ROWID_NAMES: [&str; 3] = ["rowid", "_rowid_", "oid"];

/// The only types a STRICT table accepts.
const STRICT_TYPES: [&str; 6] = ["INT", "INTEGER", "REAL", "TEXT", "BLOB", "ANY"];

/// How long a message quoting SQLite's reader may get.
const MAX_MESSAGE_CHARS: usize = 400;

/// What the SQLite generator needs beyond `TableInfo`, read by `Session::ddl_context` from
/// `"<schema>".sqlite_schema` and pragmas, under the same lock as the commit.
/// `SqliteContext::default()` is refused by [`plan`] (`table_type` empty).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqliteContext {
    /// The schema of the table (`main`, `temp` or an attached database): every statement
    /// and index name is qualified by it.
    pub schema: String,
    /// The table's `CREATE TABLE` text (`sqlite_schema.sql`): what a rebuild rewrites
    /// (`sqlite_create`), copying everything it does not change. A text the reader refuses
    /// refuses every change that needs it.
    pub create_sql: String,
    /// In `sqlite_schema` order (rowid): every index of the table (`type = 'index' AND
    /// tbl_name = <table>`, `sql` NULL for an automatic one), and EVERY view and trigger of
    /// the schema, whatever they name: the generator finds the ones that depend on the table
    /// (transitively, through views) itself.
    pub dependents: Vec<SqliteDependent>,
    /// The table's `sqlite_sequence.seq`. Informative only: a rebuild copies the
    /// `sqlite_sequence` row in SQL, so the plan does not depend on this read.
    pub autoincrement_seq: Option<i64>,
    /// Every name of `sqlite_schema` in the schema (tables, indexes, views, triggers): the
    /// rebuild's temporary table, an added index and a new table name avoid them, ignoring
    /// ASCII case as SQLite does.
    pub names: Vec<String>,
    /// A virtual table (`CREATE VIRTUAL TABLE`): its structure cannot be edited.
    pub virtual_table: bool,
    /// `pragma_table_list.type` of the table: only `table` is edited (`virtual` and
    /// `shadow` — the tables a virtual table keeps its data in — are refused, and so is an
    /// unknown or missing value).
    pub table_type: String,
    /// The foreign keys of the schema's tables (this one included) that reference this
    /// table: `PRAGMA foreign_key_list` of each table, rows whose `table` names this one
    /// (ASCII case ignored), one entry per key.
    pub referenced_by: Vec<SqliteReference>,
}

/// What a [`SqliteDependent`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependentKind {
    Index,
    Trigger,
    View,
}

/// An object that a table rebuild must drop and recreate, or keep in mind.
#[derive(Debug, Clone, PartialEq)]
pub struct SqliteDependent {
    pub kind: DependentKind,
    pub name: String,
    /// Its `sqlite_schema.sql`; `None` for an automatic index (`sqlite_autoindex_…`, from a
    /// `UNIQUE` or `PRIMARY KEY` constraint), which the `CREATE TABLE` recreates itself.
    pub sql: Option<String>,
}

/// A foreign key of another table (or of the table itself) that references the table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqliteReference {
    /// The table that holds the key.
    pub table: String,
    /// The referenced columns of this table (`to` of `PRAGMA foreign_key_list`); empty when
    /// the key references the primary key without naming columns (`to` NULL).
    pub columns: Vec<String>,
}

/// The statements that apply `ops` (validated by `ddl::validate`) to `info`, `transactional`
/// always: direct `ALTER`s or a rebuild, as the module documentation describes. Refused
/// (`Invalid`, nothing planned):
/// - for the table: a virtual or shadow table, a table of unknown type or schema, a
///   `sqlite_…` table (SQLite's own); "nothing to change";
/// - "change <i>: …" for the first change that needs the stored definition when the reader
///   cannot read it (or it disagrees with the table's columns), and for what the rewriter
///   refuses (dropping a key column, a column named elsewhere in the definition…);
/// - a column rename in a commit that rebuilds the table ("commit the column rename first");
/// - a dropped or renamed column that a foreign key of another table names; a dropped
///   column that a view or trigger names; a dropped or retyped column used in the WHERE or an
///   expression of an index; an added or dropped column while a view or trigger reads the
///   table's columns by position (`SELECT *` other than a plain view's, `INSERT` without a
///   column list); a type change to or from `INTEGER` on the key of a rowid table (it
///   changes what the rowid is); on a STRICT table, a type other than the six it takes; a
///   change that leaves the column as it is; an index or table name taken in the schema or
///   reserved (`sqlite_…`); on a table with a rowid, a column added or renamed to `rowid`,
///   `_rowid_` or `oid`, or such a column dropped or renamed (it hides the rowid; SQLite's
///   ALTER refuses it too); a table of columns named `rowid`, `_rowid_` and `oid` that needs
///   its rowids copied; a dependent whose stored SQL cannot be read.
///
/// Notes: `TableRebuild`; `IndexesAffected` (explicit indexes dropped with a dropped column);
/// `ValuesConverted` (retyped columns whose values SQLite converts: a type affinity change,
/// or a key column).
pub fn plan(info: &TableInfo, ctx: &SqliteContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    if ops.is_empty() {
        return Err(invalid("nothing to change".into()));
    }
    let table = Table::read(info, ctx)?;
    let mut work = Work::new(info, ctx, &table, ops);
    for (i, op) in ops.iter().enumerate() {
        work.take(i, op)?;
    }
    work.finish()
}

fn invalid(message: String) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn change(i: usize, reason: String) -> AppError {
    invalid(format!("change {i}: {reason}"))
}

/// A message of the reader or rewriter (which quote names whole) for change `i`: control
/// and format characters escaped, at most [`MAX_MESSAGE_CHARS`] characters.
fn change_from(i: usize, e: AppError) -> AppError {
    let mut out = String::new();
    for (k, c) in e.message.chars().enumerate() {
        if k == MAX_MESSAGE_CHARS {
            out.push('…');
            break;
        }
        if super::fragment::is_control_or_format(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    change(i, out)
}

/// `name` quoted for a statement; a NUL would end the statement's text early in SQLite.
fn q(name: &str) -> AppResult<String> {
    if name.contains('\0') {
        return Err(invalid(format!(
            "the name {} contains a NUL character",
            shown(name)
        )));
    }
    Ok(quote_ident(LITE, name))
}

fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// SQLite keeps names starting with `sqlite_` for itself.
fn reserved(name: &str) -> bool {
    name.len() >= 7 && name.as_bytes()[..7].eq_ignore_ascii_case(b"sqlite_")
}

/// The significant tokens of `sql` (no spaces, no comments).
fn significant(sql: &str) -> Result<Vec<Tok>, String> {
    Ok(sqlite_create::lex(sql)?
        .into_iter()
        .filter(|t| !t.kind.trivia())
        .collect())
}

/// Every name `sql` may use, ASCII lower case, as `sqlite_create::mentions_identifier`
/// counts them (bare words, quoted names, strings); `None` when it cannot be read (then it
/// names everything).
fn identifiers(sql: &str) -> Option<HashSet<String>> {
    let toks = sqlite_create::lex(sql).ok()?;
    Some(
        toks.iter()
            .filter(|t| matches!(t.kind, Kind::Word | Kind::Quoted | Kind::Str))
            .map(|t| sqlite_create::unquote(sql, *t).to_ascii_lowercase())
            .collect(),
    )
}

fn is_word(sql: &str, t: &Tok, word: &str) -> bool {
    t.kind == Kind::Word && sql[t.start..t.end].eq_ignore_ascii_case(word)
}

/// The table as the generator writes it: its quoted names, and what its stored definition
/// says (when the reader reads it and it agrees with `info`).
struct Table<'a> {
    name: &'a str,
    schema: String,
    /// `"s"."t"`.
    qualified: String,
    /// The reader's definition, or why it cannot be used.
    ct: Result<CreateTable, AppError>,
    strict: bool,
    autoincrement: bool,
}

impl<'a> Table<'a> {
    fn read(info: &'a TableInfo, ctx: &SqliteContext) -> AppResult<Self> {
        let name = info.object.name.as_str();
        let n = shown(name);
        if info.kind != ObjectKind::Table {
            return Err(invalid(format!("{n} is not a table")));
        }
        if ctx.virtual_table || same(&ctx.table_type, "virtual") {
            return Err(invalid(format!(
                "{n} is a virtual table: its structure cannot be edited"
            )));
        }
        if same(&ctx.table_type, "shadow") {
            return Err(invalid(format!(
                "{n} holds the data of a virtual table: its structure cannot be edited"
            )));
        }
        if ctx.table_type != "table" {
            return Err(invalid(format!(
                "the type of {n} is unknown: reload the table"
            )));
        }
        if reserved(name) {
            return Err(invalid(format!(
                "{n} is an internal table of SQLite: its structure cannot be edited"
            )));
        }
        let schema_known = !ctx.schema.is_empty()
            && info
                .object
                .schema
                .as_deref()
                .is_none_or(|s| s == ctx.schema);
        if !schema_known {
            return Err(invalid(format!(
                "the schema of {n} is unknown: reload the table"
            )));
        }
        let qualified = format!("{}.{}", q(&ctx.schema)?, q(name)?);
        let ct = sqlite_create::parse(&ctx.create_sql).and_then(|ct| agrees(info, ct));
        let (strict, autoincrement) = match &ct {
            Ok(ct) => (has_word(ct.options(), "STRICT"), has_autoincrement(ct)),
            Err(_) => (false, false),
        };
        Ok(Table {
            name,
            schema: ctx.schema.clone(),
            qualified,
            ct,
            strict,
            autoincrement,
        })
    }

    /// The definition, for change `i` that needs it.
    fn definition(&self, i: usize) -> AppResult<&CreateTable> {
        self.ct.as_ref().map_err(|e| change_from(i, e.clone()))
    }

    /// `"s"."name"` for an object of the table's schema.
    fn object(&self, name: &str) -> AppResult<String> {
        Ok(format!("{}.{}", q(&self.schema)?, q(name)?))
    }
}

/// `ct` when its columns are the table's (same names in the same order, the same ones
/// generated) and its `WITHOUT ROWID` is the table's: a rebuild from a definition that
/// disagrees with SQLite's reading would change the table.
fn agrees(info: &TableInfo, ct: CreateTable) -> AppResult<CreateTable> {
    let columns: Vec<&ColumnDef> = columns_of(&ct).collect();
    let same_columns = columns.len() == info.columns.len()
        && columns
            .iter()
            .zip(&info.columns)
            .all(|(c, i)| same(c.name(), &i.name) && is_generated(c) == i.generated);
    let without_rowid = has_word(ct.options(), "WITHOUT");
    if !same_columns || without_rowid == info.has_rowid {
        return Err(invalid(
            "cannot read this CREATE TABLE: it disagrees with the table's columns; reload the \
             table"
                .into(),
        ));
    }
    Ok(ct)
}

fn columns_of(ct: &CreateTable) -> impl Iterator<Item = &ColumnDef> {
    ct.items().iter().filter_map(|item| match item {
        Item::Column(c) => Some(c),
        Item::Constraint(_) => None,
    })
}

fn is_generated(c: &ColumnDef) -> bool {
    c.constraints()
        .iter()
        .any(|k| k.kind == ConstraintKind::Generated)
}

/// Whether `sql` holds the keyword `word` (a bare word, not a quoted name or a string).
fn has_word(sql: &str, word: &str) -> bool {
    significant(sql).is_ok_and(|toks| toks.iter().any(|t| is_word(sql, t, word)))
}

/// Whether a `PRIMARY KEY` of the definition says `AUTOINCREMENT` (then `sqlite_sequence`
/// exists in the schema). A false positive only copies a row that does not exist.
fn has_autoincrement(ct: &CreateTable) -> bool {
    ct.items().iter().any(|item| match item {
        Item::Column(c) => c
            .constraints()
            .iter()
            .any(|k| k.kind == ConstraintKind::PrimaryKey && has_word(&k.sql, "AUTOINCREMENT")),
        Item::Constraint(tc) => has_word(tc.sql(), "AUTOINCREMENT"),
    })
}

/// A column definition as `ADD COLUMN` takes it: name, type, constraints, as the rewriter
/// writes an edited column.
fn column_sql(c: &ColumnDef) -> String {
    let mut out = c.name_sql().to_string();
    if !c.type_sql().is_empty() {
        out.push(' ');
        out.push_str(c.type_sql());
    }
    for k in c.constraints() {
        out.push(' ');
        out.push_str(&k.sql);
    }
    out
}

/// A column's type affinity (SQLite's "Determination Of Column Affinity"; INTEGER and
/// NUMERIC store values alike). A STRICT table's `ANY` converts nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Numeric,
    Real,
    Text,
    Blob,
    Any,
}

fn affinity(type_sql: &str, strict: bool) -> Affinity {
    let t = type_sql.to_ascii_uppercase();
    if strict && t == "ANY" {
        Affinity::Any
    } else if t.contains("INT") {
        Affinity::Numeric
    } else if t.contains("CHAR") || t.contains("CLOB") || t.contains("TEXT") {
        Affinity::Text
    } else if t.contains("BLOB") || t.trim().is_empty() {
        Affinity::Blob
    } else if t.contains("REAL") || t.contains("FLOA") || t.contains("DOUB") {
        Affinity::Real
    } else {
        Affinity::Numeric
    }
}

/// Whether SQLite may read `type_sql` as `INTEGER`, the type that makes a single-column
/// primary key of a rowid table an alias of the rowid (quotes ignored: wider than SQLite).
fn integer_type(type_sql: &str) -> bool {
    let bare: String = type_sql
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '`' | '[' | ']'))
        .collect();
    same(bare.trim(), "INTEGER")
}

/// What a dependent index of the table is, from `TableInfo` and its stored SQL.
struct IndexDep<'a> {
    name: &'a str,
    sql: &'a str,
    /// Its key columns as SQLite lists them (`pragma_index_info`).
    columns: Vec<&'a str>,
    /// Only plain columns of the table and no `WHERE`: dropping one of its columns drops it;
    /// otherwise a dropped or retyped column it names refuses the change.
    plain: bool,
}

/// A view or trigger that the rebuild drops and recreates.
struct Dependent<'a> {
    kind: DependentKind,
    name: &'a str,
    sql: &'a str,
}

/// The changes read one by one, then planned.
struct Work<'a> {
    info: &'a TableInfo,
    ctx: &'a SqliteContext,
    table: &'a Table<'a>,
    ops: &'a [AlterOp],
    /// The definition with every column change applied (when one needs it).
    target: Option<CreateTable>,
    drop_indexes: Vec<&'a str>,
    /// (change, column).
    drop_columns: Vec<(usize, &'a str)>,
    /// (change, column, new name).
    renames: Vec<(usize, &'a str, &'a str)>,
    /// (change, column, its definition, ALTER ADD COLUMN takes it).
    adds: Vec<(usize, &'a NewColumn, String, bool)>,
    /// (change, column, patch).
    alters: Vec<(usize, &'a str, &'a ColumnPatch)>,
    add_indexes: Vec<(usize, &'a NewIndex)>,
    rename_table: Option<(usize, &'a str)>,
    /// Retyped columns whose values may be converted (note `ValuesConverted`).
    converted: Vec<&'a str>,
}

impl<'a> Work<'a> {
    fn new(
        info: &'a TableInfo,
        ctx: &'a SqliteContext,
        table: &'a Table<'a>,
        ops: &'a [AlterOp],
    ) -> Self {
        Work {
            info,
            ctx,
            table,
            ops,
            target: None,
            drop_indexes: Vec::new(),
            drop_columns: Vec::new(),
            renames: Vec::new(),
            adds: Vec::new(),
            alters: Vec::new(),
            add_indexes: Vec::new(),
            rename_table: None,
            converted: Vec::new(),
        }
    }

    /// The definition being edited, for change `i`.
    fn target(&mut self, i: usize) -> AppResult<&mut CreateTable> {
        if self.target.is_none() {
            self.target = Some(self.table.definition(i)?.clone());
        }
        Ok(self.target.as_mut().expect("set above"))
    }

    /// A name the schema already has (ASCII case ignored).
    fn taken(&self, name: &str) -> bool {
        self.ctx.names.iter().any(|n| same(n, name))
    }

    /// Reads change `i`: what it needs, and the refusals that depend on it alone.
    fn take(&mut self, i: usize, op: &'a AlterOp) -> AppResult<()> {
        match op {
            AlterOp::AddColumn { column } => {
                self.rowid_name(i, &column.name, false)?;
                self.add_column(i, column)
            }
            AlterOp::AlterColumn { name, patch } => {
                if let Some(new) = &patch.name {
                    if patch.type_name.is_some()
                        || patch.nullable.is_some()
                        || patch.default.is_some()
                    {
                        return Err(rename_first(i));
                    }
                    self.rowid_name(i, name, true)?;
                    self.rowid_name(i, new, false)?;
                    self.referenced(i, name, "renamed")?;
                    self.renames.push((i, name.as_str(), new.as_str()));
                    Ok(())
                } else {
                    self.alter_column(i, name, patch)
                }
            }
            AlterOp::DropColumn { name } => {
                self.rowid_name(i, name, true)?;
                self.referenced(i, name, "dropped")?;
                self.target(i)?
                    .remove_column(name)
                    .map_err(|e| change_from(i, e))?;
                self.drop_columns.push((i, name.as_str()));
                Ok(())
            }
            AlterOp::AddIndex { index } => {
                self.new_name(i, &index.name)?;
                self.add_indexes.push((i, index));
                Ok(())
            }
            AlterOp::DropIndex { name } => {
                self.drop_indexes.push(name.as_str());
                Ok(())
            }
            AlterOp::RenameTable { name } => {
                if same(name, self.table.name) {
                    return Err(change(
                        i,
                        "SQLite does not rename a table to a name that differs only in letter \
                         case"
                            .into(),
                    ));
                }
                self.new_name(i, name)?;
                self.rename_table = Some((i, name.as_str()));
                Ok(())
            }
        }
    }

    /// A name change `i` gives to an object of the schema: free, not reserved, not the
    /// other new name of the commit.
    fn new_name(&self, i: usize, name: &str) -> AppResult<()> {
        if reserved(name) {
            return Err(change(
                i,
                format!("{} is reserved for SQLite's own objects", shown(name)),
            ));
        }
        if self.taken(name) {
            return Err(change(
                i,
                format!("the schema already has an object named {}", shown(name)),
            ));
        }
        let clash = self.ops.iter().enumerate().any(|(j, op)| {
            j != i
                && match op {
                    AlterOp::AddIndex { index } => same(&index.name, name),
                    AlterOp::RenameTable { name: other } => same(other, name),
                    _ => false,
                }
        });
        if clash {
            return Err(change(
                i,
                format!(
                    "another change of this commit uses the name {}",
                    shown(name)
                ),
            ));
        }
        Ok(())
    }

    /// On a table with a rowid, a column named `rowid`, `_rowid_` or `oid` (ASCII case
    /// ignored) hides the rowid from every statement, view and trigger that reads it: SQLite
    /// (3.54) refuses to add, drop or rename such a column (`existing`: the column the change
    /// drops or renames; else the name it gives), and so does this generator, rebuild or not.
    fn rowid_name(&self, i: usize, name: &str, existing: bool) -> AppResult<()> {
        if !self.info.has_rowid || !ROWID_NAMES.iter().any(|r| same(r, name)) {
            return Ok(());
        }
        let n = shown(name);
        Err(change(
            i,
            if existing {
                format!("column {n} hides the table's rowid: SQLite does not drop or rename it")
            } else {
                format!(
                    "a column cannot be named {n}: the name would hide the table's rowid \
                     (SQLite keeps rowid, _rowid_ and oid for it)"
                )
            },
        ))
    }

    /// Refuses change `i` when a foreign key of another table names the column `name`.
    fn referenced(&self, i: usize, name: &str, what: &str) -> AppResult<()> {
        let by = self
            .ctx
            .referenced_by
            .iter()
            .find(|r| r.columns.iter().any(|c| same(c, name)));
        match by {
            Some(r) => Err(change(
                i,
                format!(
                    "column {} cannot be {what}: a foreign key of table {} references it",
                    shown(name),
                    shown(&r.table)
                ),
            )),
            None => Ok(()),
        }
    }

    fn add_column(&mut self, i: usize, column: &'a NewColumn) -> AppResult<()> {
        let strict = self.table.strict;
        if strict && !STRICT_TYPES.iter().any(|t| same(t, &column.type_name)) {
            return Err(strict_type(i));
        }
        let name = q(&column.name)?;
        let target = self.target(i)?;
        target.push_column(name).map_err(|e| change_from(i, e))?;
        let def = target
            .column_mut(&column.name)
            .ok_or_else(|| change(i, "the new column cannot be read".into()))?;
        def.set_type(&column.type_name)
            .map_err(|e| change_from(i, e))?;
        def.set_not_null(!column.nullable);
        set_default(def, &column.default).map_err(|e| change_from(i, e))?;
        let direct = add_column_direct(column, def, strict);
        let sql = column_sql(def);
        self.adds.push((i, column, sql, direct));
        Ok(())
    }

    fn alter_column(&mut self, i: usize, name: &'a str, patch: &'a ColumnPatch) -> AppResult<()> {
        let n = shown(name);
        let strict = self.table.strict;
        let info = self.info;
        let key = info.primary_key.iter().any(|k| k == name);
        let alias_key = info.has_rowid && key && info.primary_key.len() == 1;
        let target = self.target(i)?;
        let def = target
            .column_mut(name)
            .ok_or_else(|| change(i, format!("column {n} is not in the table's definition")))?;
        let before = column_sql(def);
        let mut converted = false;
        if let Some(type_name) = &patch.type_name {
            if strict && !STRICT_TYPES.iter().any(|t| same(t, type_name)) {
                return Err(strict_type(i));
            }
            if alias_key && integer_type(def.type_sql()) != integer_type(type_name) {
                return Err(change(
                    i,
                    format!(
                        "column {n} is the primary key of a rowid table: a type change to or \
                         from INTEGER changes whether it is the rowid"
                    ),
                ));
            }
            converted = key || affinity(def.type_sql(), strict) != affinity(type_name, strict);
            def.set_type(type_name).map_err(|e| change_from(i, e))?;
        }
        if let Some(nullable) = patch.nullable {
            def.set_not_null(!nullable);
        }
        if let Some(default) = &patch.default {
            set_default(def, default).map_err(|e| change_from(i, e))?;
        }
        if column_sql(def) == before {
            return Err(change(
                i,
                format!("column {n} already is as this change sets it"),
            ));
        }
        if converted {
            self.converted.push(name);
        }
        self.alters.push((i, name, patch));
        Ok(())
    }

    /// The explicit indexes of the table (from `ctx`, checked against `info`).
    fn indexes(&self) -> AppResult<Vec<IndexDep<'a>>> {
        let ctx: &'a SqliteContext = self.ctx;
        let info: &'a TableInfo = self.info;
        let stale = || {
            invalid(
                "the indexes of the table changed while they were read: reload the table".into(),
            )
        };
        let mut out = Vec::new();
        for d in ctx
            .dependents
            .iter()
            .filter(|d| d.kind == DependentKind::Index)
        {
            let Some(sql) = d.sql.as_deref() else {
                continue;
            };
            let index = info
                .indexes
                .iter()
                .find(|x| x.name == d.name)
                .ok_or_else(stale)?;
            let columns: Vec<&str> = index.columns.iter().map(String::as_str).collect();
            let plain = !has_word(sql, "WHERE")
                && columns
                    .iter()
                    .all(|c| info.columns.iter().any(|col| col.name == *c));
            out.push(IndexDep {
                name: &d.name,
                sql,
                columns,
                plain,
            });
        }
        let listed = info
            .indexes
            .iter()
            .filter(|x| x.definition.is_some())
            .count();
        if listed != out.len() {
            return Err(stale());
        }
        Ok(out)
    }

    /// The views and triggers that name the table, or a view that does (transitively), in
    /// the order of `ctx`. "Name" as `sqlite_create::mentions_identifier` reads it (a bare
    /// word, a quoted name or a string; ASCII case ignored; a text it cannot read names
    /// everything), each text read once: a long chain of views stays linear.
    fn dependents(&self) -> AppResult<Vec<Dependent<'a>>> {
        let ctx: &'a SqliteContext = self.ctx;
        let mut words: Vec<Option<HashSet<String>>> = Vec::with_capacity(ctx.dependents.len());
        for d in &ctx.dependents {
            if d.kind == DependentKind::Index {
                words.push(Some(HashSet::new()));
                continue;
            }
            let Some(sql) = d.sql.as_deref() else {
                return Err(invalid(format!(
                    "the definition of {} cannot be read",
                    shown(&d.name)
                )));
            };
            words.push(identifiers(sql));
        }
        // Name → the dependents that use it; a text that cannot be read uses every name.
        let mut users: HashMap<String, Vec<usize>> = HashMap::new();
        let mut picked = vec![false; ctx.dependents.len()];
        let mut queue: Vec<String> = vec![self.table.name.to_ascii_lowercase()];
        for (k, (d, set)) in ctx.dependents.iter().zip(words).enumerate() {
            if d.kind == DependentKind::Index {
                continue;
            }
            match set {
                Some(set) => {
                    for name in set {
                        users.entry(name).or_default().push(k);
                    }
                }
                None => {
                    picked[k] = true;
                    if d.kind == DependentKind::View {
                        queue.push(d.name.to_ascii_lowercase());
                    }
                }
            }
        }
        while let Some(name) = queue.pop() {
            for &k in users.get(&name).map(Vec::as_slice).unwrap_or_default() {
                if !picked[k] {
                    picked[k] = true;
                    let d = &ctx.dependents[k];
                    if d.kind == DependentKind::View {
                        queue.push(d.name.to_ascii_lowercase());
                    }
                }
            }
        }
        Ok(ctx
            .dependents
            .iter()
            .zip(picked)
            .filter(|(_, p)| *p)
            .map(|(d, _)| Dependent {
                kind: d.kind,
                name: &d.name,
                sql: d.sql.as_deref().unwrap_or_default(),
            })
            .collect())
    }

    fn finish(self) -> AppResult<DdlPlan> {
        let indexes = self.indexes()?;
        let dependents = self.dependents()?;
        let kept = |ix: &IndexDep| !self.drop_indexes.contains(&ix.name);

        // Dropped columns: views and triggers naming them would not compile again, nor
        // would an index naming one outside its plain columns.
        for &(i, column) in &self.drop_columns {
            if let Some(d) = dependents
                .iter()
                .find(|d| sqlite_create::mentions_identifier(d.sql, column))
            {
                return Err(change(
                    i,
                    format!(
                        "column {} is used by {} {}: drop or change it first",
                        shown(column),
                        kind_name(d.kind),
                        shown(d.name)
                    ),
                ));
            }
            for ix in indexes.iter().filter(|ix| kept(ix) && !ix.plain) {
                if sqlite_create::mentions_identifier(ix.sql, column) {
                    return Err(complex_index(i, ix.name, column));
                }
            }
        }
        for &(i, column, patch) in &self.alters {
            if patch.type_name.is_none() {
                continue;
            }
            for ix in indexes.iter().filter(|ix| kept(ix) && !ix.plain) {
                if sqlite_create::mentions_identifier(ix.sql, column) {
                    return Err(complex_index(i, ix.name, column));
                }
            }
        }

        // A view or trigger that reads the table's columns by position breaks when the
        // column set changes.
        let set_change = self
            .adds
            .iter()
            .map(|a| a.0)
            .chain(self.drop_columns.iter().map(|d| d.0))
            .min();
        if let Some(i) = set_change {
            let targets: Vec<&str> = std::iter::once(self.table.name)
                .chain(
                    dependents
                        .iter()
                        .filter(|d| d.kind == DependentKind::View)
                        .map(|d| d.name),
                )
                .collect();
            for d in &dependents {
                if let Some(why) = positional(d, &targets) {
                    return Err(change(
                        i,
                        format!(
                            "{} {} {why}: adding or dropping a column would break it; drop or \
                             rewrite it first",
                            kind_name(d.kind),
                            shown(d.name)
                        ),
                    ));
                }
            }
        }

        // Direct when SQLite's ALTER takes every change.
        let ct = self.table.ct.as_ref().ok();
        let drop_direct = |column: &str| {
            let Some(ct) = ct else { return false };
            let Some(def) = ct.column(column) else {
                return false;
            };
            let own_key = def.constraints().iter().any(|k| {
                matches!(
                    k.kind,
                    ConstraintKind::PrimaryKey
                        | ConstraintKind::Unique
                        | ConstraintKind::References
                )
            });
            let indexed = self.info.indexes.iter().any(|x| {
                !self.drop_indexes.contains(&x.name.as_str())
                    && x.columns.iter().any(|c| same(c, column))
            }) || indexes
                .iter()
                .any(|ix| kept(ix) && sqlite_create::mentions_identifier(ix.sql, column));
            !own_key
                && !indexed
                && !ct.mentions(column)
                && !self.info.primary_key.iter().any(|k| same(k, column))
        };
        let rebuild = !self.alters.is_empty()
            || self.adds.iter().any(|a| !a.3)
            || self.drop_columns.iter().any(|&(_, c)| !drop_direct(c));
        if rebuild && let Some(&(i, ..)) = self.renames.first() {
            return Err(rename_first(i));
        }
        if rebuild {
            self.rebuild(&indexes, &dependents)
        } else {
            self.direct()
        }
    }

    fn direct(self) -> AppResult<DdlPlan> {
        let table = &self.table.qualified;
        let mut statements = Vec::new();
        let index_at = |name: &str| {
            self.info
                .indexes
                .iter()
                .position(|x| x.name == name)
                .unwrap_or(usize::MAX)
        };
        let column_at = |name: &str| {
            self.info
                .columns
                .iter()
                .position(|c| c.name == name)
                .unwrap_or(usize::MAX)
        };
        let mut drop_indexes = self.drop_indexes.clone();
        drop_indexes.sort_by_key(|n| index_at(n));
        for name in drop_indexes {
            statements.push(format!("DROP INDEX {}", self.table.object(name)?));
        }
        let mut drops = self.drop_columns.clone();
        drops.sort_by_key(|(_, c)| column_at(c));
        for (_, column) in drops {
            statements.push(format!("ALTER TABLE {table} DROP COLUMN {}", q(column)?));
        }
        let mut renames = self.renames.clone();
        renames.sort_by_key(|(_, c, _)| column_at(c));
        for (_, column, new) in renames {
            statements.push(format!(
                "ALTER TABLE {table} RENAME COLUMN {} TO {}",
                q(column)?,
                q(new)?
            ));
        }
        for (_, _, sql, _) in &self.adds {
            statements.push(format!("ALTER TABLE {table} ADD COLUMN {sql}"));
        }
        self.tail(&mut statements)?;
        Ok(DdlPlan {
            statements,
            transactional: true,
            notes: Vec::new(),
            rebuild: false,
        })
    }

    /// The added indexes, then the table rename: the end of both kinds of plan.
    fn tail(&self, statements: &mut Vec<String>) -> AppResult<()> {
        let bare = q(self.table.name)?;
        for (_, index) in &self.add_indexes {
            let columns = index
                .columns
                .iter()
                .map(|c| q(c))
                .collect::<AppResult<Vec<_>>>()?;
            statements.push(format!(
                "CREATE {}INDEX {} ON {bare} ({})",
                if index.unique { "UNIQUE " } else { "" },
                self.table.object(&index.name)?,
                columns.join(", ")
            ));
        }
        if let Some((_, name)) = self.rename_table {
            statements.push(format!(
                "ALTER TABLE {} RENAME TO {}",
                self.table.qualified,
                q(name)?
            ));
        }
        Ok(())
    }

    fn rebuild(self, indexes: &[IndexDep], dependents: &[Dependent]) -> AppResult<DdlPlan> {
        let first = self
            .alters
            .first()
            .map(|a| a.0)
            .into_iter()
            .chain(self.adds.first().map(|a| a.0))
            .chain(self.drop_columns.first().map(|d| d.0))
            .min()
            .unwrap_or(0);
        let ct = self.table.definition(first)?;
        let target = self.target.as_ref().unwrap_or(ct);
        let table = &self.table.qualified;
        let schema = q(&self.table.schema)?;
        let temp = temp_name(self.table.name, &self.ctx.names);
        let temp_table = self.table.object(&temp)?;
        let mut statements = Vec::new();

        // 1. Dependents out of the way (triggers first: an INSTEAD OF trigger goes with its
        //    view anyway).
        for d in dependents
            .iter()
            .filter(|d| d.kind == DependentKind::Trigger)
        {
            statements.push(format!("DROP TRIGGER {}", self.table.object(d.name)?));
        }
        for d in dependents.iter().filter(|d| d.kind == DependentKind::View) {
            statements.push(format!("DROP VIEW {}", self.table.object(d.name)?));
        }

        // 2. The new table.
        statements.push(target.render(&temp_table));

        // 3. The rows.
        let mut copied = Vec::new();
        for c in columns_of(ct) {
            let dropped = self.drop_columns.iter().any(|&(_, d)| same(d, c.name()));
            if !dropped && !is_generated(c) {
                copied.push(q(c.name())?);
            }
        }
        if self.info.has_rowid {
            let rowid = ROWID_NAMES
                .iter()
                .find(|r| {
                    !columns_of(ct).any(|c| same(c.name(), r))
                        && !columns_of(target).any(|c| same(c.name(), r))
                })
                .ok_or_else(|| {
                    change(
                        first,
                        "the table has columns named rowid, _rowid_ and oid: its rowids cannot \
                         be copied"
                            .into(),
                    )
                })?;
            copied.push((*rowid).to_string());
        }
        let list = copied.join(", ");
        statements.push(format!(
            "INSERT OR ABORT INTO {temp_table} ({list}) SELECT {list} FROM {table}"
        ));

        // 4. The AUTOINCREMENT counter, carried to the new table's name.
        if self.table.autoincrement {
            let sequence = format!("{schema}.\"sqlite_sequence\"");
            let temp_literal = quote_literal(LITE, &temp, false);
            statements.push(format!(
                "DELETE FROM {sequence} WHERE name = {temp_literal}"
            ));
            statements.push(format!(
                "INSERT INTO {sequence} (name, seq) SELECT {temp_literal}, seq FROM {sequence} \
                 WHERE name = {}",
                quote_literal(LITE, self.table.name, false)
            ));
        }

        // 5. The swap.
        statements.push(format!("DROP TABLE {table}"));
        statements.push(format!(
            "ALTER TABLE {temp_table} RENAME TO {}",
            q(self.table.name)?
        ));

        // 6. The indexes kept, then the views and triggers.
        let mut affected = Vec::new();
        for ix in indexes {
            if self.drop_indexes.contains(&ix.name) {
                continue;
            }
            let loses_column = self
                .drop_columns
                .iter()
                .any(|&(_, c)| ix.columns.iter().any(|x| same(x, c)));
            if loses_column {
                affected.push(ix.name);
                continue;
            }
            statements.push(recreate(
                ix.sql,
                DependentKind::Index,
                ix.name,
                &self.table.schema,
            )?);
        }
        for d in dependents.iter().filter(|d| d.kind == DependentKind::View) {
            statements.push(recreate(d.sql, d.kind, d.name, &self.table.schema)?);
        }
        for d in dependents
            .iter()
            .filter(|d| d.kind == DependentKind::Trigger)
        {
            statements.push(recreate(d.sql, d.kind, d.name, &self.table.schema)?);
        }

        // 7. The added indexes and the table rename.
        self.tail(&mut statements)?;

        let mut notes = vec![DdlNote::TableRebuild];
        if !affected.is_empty() {
            // In table-info order, as the other engines list them.
            let names = self
                .info
                .indexes
                .iter()
                .filter(|x| affected.contains(&x.name.as_str()))
                .map(|x| x.name.clone())
                .collect();
            notes.push(DdlNote::IndexesAffected { names });
        }
        if !self.converted.is_empty() {
            let columns = self
                .info
                .columns
                .iter()
                .filter(|c| self.converted.contains(&c.name.as_str()))
                .map(|c| c.name.clone())
                .collect();
            notes.push(DdlNote::ValuesConverted { columns });
        }
        Ok(DdlPlan {
            statements,
            transactional: true,
            notes,
            rebuild: true,
        })
    }
}

fn rename_first(i: usize) -> AppError {
    change(
        i,
        "commit the column rename first, this commit rebuilds the table".into(),
    )
}

fn strict_type(i: usize) -> AppError {
    change(
        i,
        "a STRICT table only takes the types INT, INTEGER, REAL, TEXT, BLOB and ANY".into(),
    )
}

fn complex_index(i: usize, index: &str, column: &str) -> AppError {
    change(
        i,
        format!(
            "index {} uses column {} in an expression or a WHERE clause: drop the index first",
            shown(index),
            shown(column)
        ),
    )
}

fn kind_name(kind: DependentKind) -> &'static str {
    match kind {
        DependentKind::Index => "index",
        DependentKind::Trigger => "trigger",
        DependentKind::View => "view",
    }
}

fn set_default(def: &mut ColumnDef, default: &ColumnDefault) -> AppResult<()> {
    match default {
        ColumnDefault::None => def.set_default(None),
        ColumnDefault::Null => def.set_default(Some("NULL")),
        ColumnDefault::Expression(expr) => def.set_default(Some(expr)),
    }
}

/// Whether `ALTER TABLE … ADD COLUMN` takes the column `def` (written for `column`) whatever
/// the rows: no default or a literal one SQLite takes there (a number, a string, a blob,
/// `TRUE`, `FALSE`, `NULL` on a nullable column), a non-null one when it is NOT NULL, and on a
/// STRICT table a literal of the column's own type (SQLite checks the default against the
/// type when the table has rows: "type mismatch on DEFAULT").
fn add_column_direct(column: &NewColumn, def: &ColumnDef, strict: bool) -> bool {
    let expr = match &column.default {
        ColumnDefault::None | ColumnDefault::Null => return column.nullable,
        ColumnDefault::Expression(expr) => expr.as_str(),
    };
    let bare = def
        .constraints()
        .iter()
        .find(|k| k.kind == ConstraintKind::Default)
        .is_some_and(|k| {
            !k.sql
                .trim_start_matches("DEFAULT")
                .trim_start()
                .starts_with('(')
        });
    let Ok(toks) = significant(expr) else {
        return false;
    };
    let text = |t: &Tok| &expr[t.start..t.end];
    let integer = |t: &Tok| {
        let s = text(t);
        s.bytes().all(|b| b.is_ascii_digit())
            || (s.len() > 2
                && s[..2].eq_ignore_ascii_case("0x")
                && s[2..].bytes().all(|b| b.is_ascii_hexdigit()))
    };
    let literal = match toks.as_slice() {
        [t] => match t.kind {
            Kind::Number if integer(t) => Some(Literal::Integer),
            Kind::Number => Some(Literal::Real),
            Kind::Str => Some(Literal::Text),
            Kind::Blob => Some(Literal::Blob),
            Kind::Word if same(text(t), "TRUE") || same(text(t), "FALSE") => Some(Literal::Integer),
            Kind::Word if same(text(t), "NULL") => Some(Literal::Null),
            _ => None,
        },
        [sign, n]
            if sign.kind == Kind::Op
                && matches!(text(sign), "-" | "+")
                && n.kind == Kind::Number =>
        {
            Some(if integer(n) {
                Literal::Integer
            } else {
                Literal::Real
            })
        }
        _ => None,
    };
    let Some(literal) = literal else {
        return false;
    };
    let fits = !strict
        || match column.type_name.to_ascii_uppercase().as_str() {
            "ANY" => true,
            "INT" | "INTEGER" => literal == Literal::Integer,
            "REAL" => matches!(literal, Literal::Integer | Literal::Real),
            "TEXT" => literal == Literal::Text,
            "BLOB" => literal == Literal::Blob,
            _ => false,
        };
    bare && fits && (literal != Literal::Null || column.nullable)
}

/// The kind of a literal default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Literal {
    Integer,
    Real,
    Text,
    Blob,
    Null,
}

/// The rebuild's temporary table: `<table>__tablemax_new`, else with `_2`, `_3`… the first
/// name `names` does not hold (ASCII case ignored).
pub(crate) fn temp_name(table: &str, names: &[String]) -> String {
    let base = format!("{table}{TEMP_SUFFIX}");
    let taken = |n: &str| names.iter().any(|x| same(x, n));
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|k| format!("{base}_{k}"))
        .find(|n| !taken(n))
        .expect("names is finite")
}

/// The head of a stored `CREATE INDEX` / `VIEW` / `TRIGGER`.
struct Head {
    /// The object's name token, and its schema qualifier when the text has one.
    name: Tok,
    qualifier: Option<Tok>,
    temp: bool,
    /// A view with its own column list (`CREATE VIEW v(a, b) AS …`).
    column_list: bool,
}

/// Reads the head of `sql`, the stored text of a dependent of kind `kind`.
fn read_head(sql: &str, toks: &[Tok], kind: DependentKind) -> Result<Head, String> {
    let mut k = 0;
    let word = |k: usize, w: &str| toks.get(k).is_some_and(|t| is_word(sql, t, w));
    if !word(k, "CREATE") {
        return Err("it does not start with CREATE".into());
    }
    k += 1;
    let temp = word(k, "TEMP") || word(k, "TEMPORARY");
    if temp {
        k += 1;
    }
    if kind == DependentKind::Index && word(k, "UNIQUE") {
        k += 1;
    }
    if !word(k, kind_name(kind)) {
        return Err(format!(
            "it is not a CREATE {}",
            kind_name(kind).to_uppercase()
        ));
    }
    k += 1;
    if word(k, "IF") && word(k + 1, "NOT") && word(k + 2, "EXISTS") {
        k += 3;
    }
    let is_name = |t: Option<&Tok>| {
        t.is_some_and(|t| matches!(t.kind, Kind::Word | Kind::Quoted | Kind::Str))
    };
    if !is_name(toks.get(k)) {
        return Err("its name cannot be read".into());
    }
    let (qualifier, name) = if toks.get(k + 1).is_some_and(|t| t.kind == Kind::Dot) {
        if !is_name(toks.get(k + 2)) {
            return Err("its name cannot be read".into());
        }
        k += 2;
        (Some(toks[k - 2]), toks[k])
    } else {
        (None, toks[k])
    };
    let column_list =
        kind == DependentKind::View && toks.get(k + 1).is_some_and(|t| t.kind == Kind::LParen);
    Ok(Head {
        name,
        qualifier,
        temp,
        column_list,
    })
}

/// The stored text of the dependent `name` with the schema `schema` on its name, so that it
/// is created there again: the qualifier the text has is replaced, else `"schema".` goes
/// before the name. Nothing else changes.
pub(crate) fn recreate(
    sql: &str,
    kind: DependentKind,
    name: &str,
    schema: &str,
) -> AppResult<String> {
    let unreadable = |why: String| {
        invalid(format!(
            "the definition of {} {} cannot be read: {why}",
            kind_name(kind),
            shown(name)
        ))
    };
    let toks = significant(sql).map_err(unreadable)?;
    let head = read_head(sql, &toks, kind).map_err(unreadable)?;
    if !same(&sqlite_create::unquote(sql, head.name), name) {
        return Err(unreadable("it names another object".into()));
    }
    if head.temp && schema != "temp" {
        return Err(unreadable("it is TEMP outside the temp schema".into()));
    }
    let schema = q(schema)?;
    Ok(match head.qualifier {
        Some(qual) => format!("{}{schema}{}", &sql[..qual.start], &sql[qual.end..]),
        None => format!(
            "{}{schema}.{}",
            &sql[..head.name.start],
            &sql[head.name.start..]
        ),
    })
}

/// Why the view or trigger `d` reads the columns of the table (or of a view of `targets`) by
/// position, if it does: a `SELECT *` (or `t.*`), except a plain view's own top-level one
/// (no column list, no compound SELECT: it follows the table's columns) and
/// `EXISTS (SELECT * …)`; an `INSERT` / `REPLACE` into one of `targets` without a column
/// list. Too wide on purpose (a text it cannot read counts): a false hit only refuses.
fn positional(d: &Dependent, targets: &[&str]) -> Option<&'static str> {
    let sql = d.sql;
    let Ok(toks) = significant(sql) else {
        return Some("cannot be read");
    };
    let plain_view = d.kind == DependentKind::View
        && read_head(sql, &toks, d.kind).is_ok_and(|h| !h.column_list)
        && !["UNION", "INTERSECT", "EXCEPT"]
            .iter()
            .any(|w| toks.iter().any(|t| is_word(sql, t, w)));
    let word = |k: usize, w: &str| toks.get(k).is_some_and(|t| is_word(sql, t, w));
    let mut depth = 0usize;
    for (k, t) in toks.iter().enumerate() {
        match t.kind {
            Kind::LParen => depth += 1,
            Kind::RParen => depth = depth.saturating_sub(1),
            Kind::Op if &sql[t.start..t.end] == "*" && k > 0 => {
                let prev = &toks[k - 1];
                let result_star = matches!(prev.kind, Kind::Comma | Kind::Dot)
                    || ["SELECT", "DISTINCT", "ALL"]
                        .iter()
                        .any(|w| is_word(sql, prev, w));
                if !result_star {
                    continue;
                }
                let exists = is_word(sql, prev, "SELECT")
                    && k >= 3
                    && toks[k - 2].kind == Kind::LParen
                    && word(k - 3, "EXISTS");
                if exists || (plain_view && depth == 0) {
                    continue;
                }
                return Some("reads the table's columns with *");
            }
            Kind::Word if word(k, "INSERT") || word(k, "REPLACE") => {
                // INSERT [OR <action>] INTO <name>[.<name>] [AS <alias>] <next>
                let mut j = k + 1;
                if word(j, "OR") {
                    j += 2;
                }
                if !word(j, "INTO") {
                    continue;
                }
                j += 1;
                let Some(first) = toks.get(j) else {
                    return Some("cannot be read");
                };
                let mut target = sqlite_create::unquote(sql, *first);
                if toks.get(j + 1).is_some_and(|t| t.kind == Kind::Dot) {
                    j += 2;
                    match toks.get(j) {
                        Some(t) => target = sqlite_create::unquote(sql, *t),
                        None => return Some("cannot be read"),
                    }
                }
                j += 1;
                if word(j, "AS") {
                    j += 2;
                }
                let listed = toks
                    .get(j)
                    .is_some_and(|t| t.kind == Kind::LParen || is_word(sql, t, "DEFAULT"));
                if !listed && targets.iter().any(|n| same(n, &target)) {
                    return Some("inserts into the table without a column list");
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    //! The generator's own tests, and an oracle: SQLite itself. Every plan of the corpus runs
    //! on a real in-memory database exactly as Task 10 must run it ([`execute`], the module's
    //! "Execution protocol"), and the result is compared with what the changes ask for: the
    //! table's columns and collations, every row with its rowid and the exact value and type
    //! of each cell, the AUTOINCREMENT counter, indexes, triggers (fired), views (queried),
    //! the other objects of the schema, `foreign_key_check`, `integrity_check`, and the
    //! connection's pragmas. A plan that fails must leave everything as it was.

    use rusqlite::types::{Value, ValueRef};
    use rusqlite::{Connection, OptionalExtension};

    use super::*;
    use crate::driver::ObjectRef;
    use crate::driver::ddl::{self, DdlContext, DialectContext, NewIndex};
    use crate::driver::meta::{ColumnInfo, IndexInfo, derive_row_key, sort_indexes};

    // ---- The context, as Task 10's `ddl_context` reads it -----------------------------

    fn quoted(name: &str) -> String {
        quote_ident(LITE, name)
    }

    /// `SqliteContext` read from SQLite: the reference for Task 10's `ddl_context`.
    fn context_of(c: &Connection, schema: &str, table: &str) -> SqliteContext {
        let s = quoted(schema);
        let mut stmt = c
            .prepare(&format!(
                "SELECT type, name, tbl_name, sql FROM {s}.sqlite_schema ORDER BY rowid"
            ))
            .unwrap();
        type Row = (String, String, String, Option<String>);
        let rows: Vec<Row> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut ctx = SqliteContext {
            schema: schema.into(),
            ..SqliteContext::default()
        };
        for (ty, name, tbl, sql) in &rows {
            ctx.names.push(name.clone());
            match ty.as_str() {
                "table" if name == table => ctx.create_sql = sql.clone().unwrap_or_default(),
                "index" if tbl.eq_ignore_ascii_case(table) => {
                    ctx.dependents.push(SqliteDependent {
                        kind: DependentKind::Index,
                        name: name.clone(),
                        sql: sql.clone(),
                    })
                }
                "view" | "trigger" => ctx.dependents.push(SqliteDependent {
                    kind: if ty == "view" {
                        DependentKind::View
                    } else {
                        DependentKind::Trigger
                    },
                    name: name.clone(),
                    sql: sql.clone(),
                }),
                _ => {}
            }
        }
        ctx.table_type = c
            .query_row(
                "SELECT type FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
                [schema, table],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
            .unwrap_or_default();
        ctx.virtual_table = ctx.table_type == "virtual";
        if rows.iter().any(|r| r.1 == "sqlite_sequence") {
            ctx.autoincrement_seq = c
                .query_row(
                    &format!("SELECT seq FROM {s}.sqlite_sequence WHERE name = ?1"),
                    [table],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
        }
        for (ty, name, ..) in &rows {
            if ty != "table" {
                continue;
            }
            let mut stmt = c
                .prepare("SELECT id, \"table\", \"to\" FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq")
                .unwrap();
            let keys: Vec<(i64, String, Option<String>)> = stmt
                .query_map([name.as_str(), schema], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let mut last = None;
            for (id, parent, to) in keys {
                if !parent.eq_ignore_ascii_case(table) {
                    continue;
                }
                if last != Some(id) {
                    last = Some(id);
                    ctx.referenced_by.push(SqliteReference {
                        table: name.clone(),
                        columns: Vec::new(),
                    });
                }
                if let Some(to) = to {
                    ctx.referenced_by.last_mut().unwrap().columns.push(to);
                }
            }
        }
        ctx
    }

    /// `TableInfo` as the SQLite driver's `table_info` reads it (`driver::sqlite::
    /// table_info_of`, private there): the fields the generator reads.
    /// `reader_agrees_with_the_driver` checks it against the driver on files.
    fn info_of(c: &Connection, schema: &str, table: &str) -> TableInfo {
        let s = quoted(schema);
        let ty: String = c
            .query_row(
                &format!("SELECT type FROM {s}.sqlite_schema WHERE name = ?1"),
                [table],
                |r| r.get(0),
            )
            .unwrap();
        let kind = if ty == "view" {
            ObjectKind::View
        } else {
            ObjectKind::Table
        };
        let without_rowid: bool = c
            .query_row(
                "SELECT wr FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
                [schema, table],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
            .unwrap_or(false);
        let has_rowid = kind == ObjectKind::Table && !without_rowid;
        type XInfo = (String, String, bool, Option<String>, i64, i64);
        let mut stmt = c
            .prepare(
                "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
                 FROM pragma_table_xinfo(?1, ?2) WHERE hidden <> 1 ORDER BY cid",
            )
            .unwrap();
        let raw: Vec<XInfo> = stmt
            .query_map([table, schema], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut pk: Vec<(i64, String)> = raw
            .iter()
            .filter(|x| x.4 > 0)
            .map(|x| (x.4, x.0.clone()))
            .collect();
        pk.sort();
        let primary_key: Vec<String> = pk.into_iter().map(|(_, n)| n).collect();
        let columns: Vec<ColumnInfo> = raw
            .iter()
            .map(|x| {
                let alias = has_rowid
                    && primary_key.len() == 1
                    && x.4 == 1
                    && x.1.eq_ignore_ascii_case("INTEGER");
                ColumnInfo {
                    name: x.0.clone(),
                    type_name: x.1.clone(),
                    base_type: x.1.clone(),
                    nullable: !(x.2 || alias || (without_rowid && x.4 > 0)),
                    default: x.3.clone().filter(|d| !d.eq_ignore_ascii_case("NULL")),
                    auto_increment: alias,
                    generated: x.5 == 2 || x.5 == 3,
                    binary: false,
                    comment: None,
                }
            })
            .collect();
        let mut stmt = c
            .prepare("SELECT name, \"unique\", origin FROM pragma_index_list(?1, ?2)")
            .unwrap();
        let listed: Vec<(String, bool, String)> = stmt
            .query_map([table, schema], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut indexes = Vec::new();
        for (idx, unique, origin) in listed {
            let mut stmt = c
                .prepare("SELECT cid, name FROM pragma_index_info(?1, ?2) ORDER BY seqno")
                .unwrap();
            let cols: Vec<String> = stmt
                .query_map([idx.as_str(), schema], |r| {
                    let cid: i64 = r.get(0)?;
                    let name: Option<String> = r.get(1)?;
                    Ok(name.unwrap_or_else(|| {
                        let name = if cid == -1 { "rowid" } else { "(expression)" };
                        name.to_string()
                    }))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            let definition: Option<String> = c
                .query_row(
                    &format!(
                        "SELECT sql FROM {s}.sqlite_schema WHERE type = 'index' AND name = ?1"
                    ),
                    [idx.as_str()],
                    |r| r.get(0),
                )
                .optional()
                .unwrap()
                .flatten();
            indexes.push(IndexInfo {
                name: idx,
                columns: cols,
                unique,
                primary: origin == "pk",
                definition,
                owner: None,
            });
        }
        if !primary_key.is_empty() && !indexes.iter().any(|i| i.primary) {
            indexes.push(IndexInfo {
                name: "PRIMARY".into(),
                columns: primary_key.clone(),
                unique: true,
                primary: true,
                definition: None,
                owner: None,
            });
        }
        sort_indexes(&mut indexes);
        let row_key = derive_row_key(&primary_key, indexes.iter(), &columns);
        TableInfo {
            object: ObjectRef {
                schema: Some(schema.into()),
                name: table.into(),
            },
            kind,
            columns,
            primary_key,
            indexes,
            foreign_keys: Vec::new(),
            row_key,
            has_rowid,
            identity: None,
            order_key: Vec::new(),
        }
    }

    /// The plan of `ops` on `schema.table` as it is in `c`, through `ddl::plan` (validation
    /// first), as the manager calls it.
    fn plan_on(c: &Connection, schema: &str, table: &str, ops: &[AlterOp]) -> AppResult<DdlPlan> {
        let ctx = DdlContext {
            info: info_of(c, schema, table),
            dialect: DialectContext::Sqlite(context_of(c, schema, table)),
        };
        ddl::plan(&ctx, ops)
    }

    fn open(script: &str) -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(script)
            .unwrap_or_else(|e| panic!("setup failed: {e}\n{script}"));
        c
    }

    fn pragma(c: &Connection, name: &str) -> i64 {
        c.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
            .unwrap()
    }

    // ---- The execution protocol (what Task 10's `apply_ddl` must do) ------------------

    /// Runs one statement of a plan: one statement only (`prepare` refuses a second one),
    /// and no row may come back.
    fn run_one(c: &Connection, sql: &str) -> Result<(), String> {
        let mut stmt = c.prepare(sql).map_err(|e| e.to_string())?;
        let mut rows = stmt.raw_query();
        match rows.next().map_err(|e| e.to_string())? {
            Some(_) => Err(format!("the statement returned rows: {sql}")),
            None => Ok(()),
        }
    }

    /// Runs `plan` as the module's "Execution protocol" says, on every path.
    fn execute(c: &Connection, schema: &str, plan: &DdlPlan) -> Result<(), String> {
        let foreign_keys = pragma(c, "foreign_keys") != 0;
        let legacy = pragma(c, "legacy_alter_table") != 0;
        assert!(
            c.is_autocommit(),
            "the protocol starts outside a transaction"
        );
        if pragma(c, "writable_schema") != 0 {
            return Err("writable_schema is on".into());
        }
        if plan.rebuild && foreign_keys {
            c.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
            assert_eq!(
                pragma(c, "foreign_keys"),
                0,
                "foreign keys must be off before BEGIN"
            );
        }
        if legacy {
            c.execute_batch("PRAGMA legacy_alter_table = OFF").unwrap();
        }
        let run = || -> Result<(), String> {
            c.execute_batch("BEGIN IMMEDIATE")
                .map_err(|e| e.to_string())?;
            for (k, sql) in plan.statements.iter().enumerate() {
                run_one(c, sql).map_err(|e| format!("statement {k}: {e}"))?;
            }
            if plan.rebuild {
                let violations = foreign_key_check(c, schema);
                if !violations.is_empty() {
                    return Err(format!(
                        "FOREIGN KEY check failed: {}",
                        violations
                            .iter()
                            .take(5)
                            .cloned()
                            .collect::<Vec<_>>()
                            .join("; ")
                    ));
                }
            }
            c.execute_batch("COMMIT").map_err(|e| e.to_string())
        };
        let result = run();
        if !c.is_autocommit() {
            c.execute_batch("ROLLBACK").unwrap();
        }
        if legacy {
            c.execute_batch("PRAGMA legacy_alter_table = ON").unwrap();
        }
        if plan.rebuild && foreign_keys {
            c.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        }
        assert_eq!(
            pragma(c, "foreign_keys") != 0,
            foreign_keys,
            "foreign_keys restored"
        );
        assert_eq!(
            pragma(c, "legacy_alter_table") != 0,
            legacy,
            "legacy_alter_table restored"
        );
        result
    }

    fn foreign_key_check(c: &Connection, schema: &str) -> Vec<String> {
        let mut stmt = c
            .prepare(&format!("PRAGMA {}.foreign_key_check", quoted(schema)))
            .unwrap();
        stmt.query_map([], |r| {
            Ok(format!(
                "{} rowid {:?} -> {}",
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, String>(2)?
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
    }

    // ---- Snapshots ----------------------------------------------------------------------

    #[derive(Debug, Clone, PartialEq)]
    struct Col {
        name: String,
        ty: String,
        notnull: i64,
        dflt: Option<String>,
        pk: i64,
        hidden: i64,
        /// The column's collation, as an index on it reports it.
        coll: String,
    }

    #[derive(Debug, Clone, PartialEq)]
    struct IndexLine {
        /// The name of an explicit index; `None` for an automatic one (its number depends
        /// on the order SQLite creates them).
        name: Option<String>,
        unique: i64,
        origin: String,
        partial: i64,
        /// (column or `<expr>`, desc, collation).
        cols: Vec<(String, i64, String)>,
    }

    #[derive(Debug, Clone)]
    struct Row {
        rowid: Option<i64>,
        cells: Vec<(String, Value)>,
    }

    #[derive(Debug, Clone)]
    struct Snap {
        columns: Vec<Col>,
        indexes: Vec<IndexLine>,
        foreign_keys: Vec<String>,
        rows: Vec<Row>,
        sequence: Vec<i64>,
        /// Every other object of the schema: (type, name, tbl_name, sql), sorted.
        objects: Vec<(String, String, String, String)>,
        without_rowid: bool,
        strict: bool,
        /// `count(*)` of each view of the schema (`Err`: the view does not run).
        views: Vec<(String, Result<i64, String>)>,
        integrity: String,
    }

    fn cell(v: ValueRef) -> String {
        match v {
            ValueRef::Null => "null".into(),
            ValueRef::Integer(i) => format!("integer {i}"),
            ValueRef::Real(f) => format!("real {f:?} {:016x}", f.to_bits()),
            ValueRef::Text(t) => format!("text {:?}", String::from_utf8_lossy(t)),
            ValueRef::Blob(b) => format!(
                "blob {}",
                b.iter().map(|x| format!("{x:02x}")).collect::<String>()
            ),
        }
    }

    fn value_cell(v: &Value) -> String {
        cell(ValueRef::from(v))
    }

    fn snap(c: &Connection, schema: &str, table: &str) -> Snap {
        let s = quoted(schema);
        let qt = format!("{s}.{}", quoted(table));
        let mut stmt = c
            .prepare(
                "SELECT name, type, \"notnull\", dflt_value, pk, hidden \
                 FROM pragma_table_xinfo(?1, ?2) ORDER BY cid",
            )
            .unwrap();
        let mut columns: Vec<Col> = stmt
            .query_map([table, schema], |r| {
                Ok(Col {
                    name: r.get(0)?,
                    ty: r.get(1)?,
                    notnull: r.get(2)?,
                    dflt: r.get(3)?,
                    pk: r.get(4)?,
                    hidden: r.get(5)?,
                    coll: String::new(),
                })
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        drop(stmt);
        assert!(!columns.is_empty(), "no table {qt}");
        c.execute_batch("SAVEPOINT probe").unwrap();
        for col in &mut columns {
            let made = c.execute(
                &format!(
                    "CREATE INDEX {s}.\"tablemax probe\" ON {} ({})",
                    quoted(table),
                    quoted(&col.name)
                ),
                [],
            );
            col.coll = match made {
                Ok(_) => {
                    let coll = c
                        .query_row(
                            "SELECT coll FROM pragma_index_xinfo('tablemax probe', ?1) WHERE key",
                            [schema],
                            |r| r.get(0),
                        )
                        .unwrap();
                    c.execute_batch(&format!("DROP INDEX {s}.\"tablemax probe\""))
                        .unwrap();
                    coll
                }
                Err(e) => format!("error: {e}"),
            };
        }
        c.execute_batch("ROLLBACK TO probe; RELEASE probe").unwrap();
        let mut stmt = c
            .prepare("SELECT name, \"unique\", origin, partial FROM pragma_index_list(?1, ?2)")
            .unwrap();
        let listed: Vec<(String, i64, String, i64)> = stmt
            .query_map([table, schema], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let mut indexes = Vec::new();
        for (name, unique, origin, partial) in listed {
            let mut stmt = c
                .prepare(
                    "SELECT coalesce(name, '<expr>'), \"desc\", coll FROM pragma_index_xinfo(?1, ?2) \
                     WHERE key ORDER BY seqno",
                )
                .unwrap();
            let cols = stmt
                .query_map([name.as_str(), schema], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            indexes.push(IndexLine {
                name: (origin == "c").then_some(name),
                unique,
                origin,
                partial,
                cols,
            });
        }
        let index_key = |x: &IndexLine| format!("{x:?}");
        indexes.sort_by_key(index_key);
        let mut stmt = c
            .prepare(
                "SELECT \"from\", \"table\", \"to\", on_update, on_delete, \"match\", seq \
                 FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
            )
            .unwrap();
        let foreign_keys: Vec<String> = stmt
            .query_map([table, schema], |r| {
                Ok(format!(
                    "{} -> {} {:?} {} {} {} {}",
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?
                ))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let (without_rowid, strict): (bool, bool) = c
            .query_row(
                "SELECT wr, strict FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
                [schema, table],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let rowid = (!without_rowid)
            .then(|| {
                ROWID_NAMES
                    .iter()
                    .find(|r| !columns.iter().any(|c| c.name.eq_ignore_ascii_case(r)))
            })
            .flatten();
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        let mut list: Vec<String> = names.iter().map(|n| quoted(n)).collect();
        if let Some(r) = rowid {
            list.insert(0, (*r).to_string());
        }
        let mut stmt = c
            .prepare(&format!("SELECT {} FROM {qt}", list.join(", ")))
            .unwrap();
        let offset = usize::from(rowid.is_some());
        let mut rows: Vec<Row> = stmt
            .query_map([], |r| {
                Ok(Row {
                    rowid: if offset == 1 { Some(r.get(0)?) } else { None },
                    cells: names
                        .iter()
                        .enumerate()
                        .map(|(k, n)| Ok((n.to_string(), r.get::<_, Value>(k + offset)?)))
                        .collect::<rusqlite::Result<_>>()?,
                })
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        rows.sort_by_key(|r| (r.rowid, row_text(r)));
        let has_sequence: bool = c
            .query_row(
                &format!(
                    "SELECT count(*) > 0 FROM {s}.sqlite_schema WHERE name = 'sqlite_sequence'"
                ),
                [],
                |r| r.get(0),
            )
            .unwrap();
        let sequence = if has_sequence {
            let mut stmt = c
                .prepare(&format!(
                    "SELECT seq FROM {s}.sqlite_sequence WHERE name = ?1"
                ))
                .unwrap();
            stmt.query_map([table], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap()
        } else {
            Vec::new()
        };
        let mut stmt = c
            .prepare(&format!(
                "SELECT type, name, tbl_name, sql FROM {s}.sqlite_schema \
                 WHERE sql IS NOT NULL AND NOT (type = 'table' AND name = ?1)"
            ))
            .unwrap();
        let mut objects: Vec<(String, String, String, String)> = stmt
            .query_map([table], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        objects.sort();
        let mut stmt = c
            .prepare(&format!(
                "SELECT name FROM {s}.sqlite_schema WHERE type = 'view' ORDER BY name"
            ))
            .unwrap();
        let view_names: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let views = view_names
            .into_iter()
            .map(|v| {
                let n = c
                    .query_row(
                        &format!("SELECT count(*) FROM {s}.{}", quoted(&v)),
                        [],
                        |r| r.get(0),
                    )
                    .map_err(|e| e.to_string());
                (v, n)
            })
            .collect();
        let integrity: String = c
            .query_row(&format!("PRAGMA {s}.integrity_check"), [], |r| r.get(0))
            .unwrap();
        Snap {
            columns,
            indexes,
            foreign_keys,
            rows,
            sequence,
            objects,
            without_rowid,
            strict,
            views,
            integrity,
        }
    }

    fn row_text(r: &Row) -> String {
        r.cells
            .iter()
            .map(|(n, v)| format!("{n}={}", value_cell(v)))
            .collect::<Vec<_>>()
            .join("|")
    }

    /// The snapshot fields that a failed or refused commit must leave as they were.
    fn same_state(a: &Snap, b: &Snap) -> bool {
        a.columns == b.columns
            && a.indexes == b.indexes
            && a.foreign_keys == b.foreign_keys
            && a.rows.iter().map(row_text).eq(b.rows.iter().map(row_text))
            && a.rows
                .iter()
                .map(|r| r.rowid)
                .eq(b.rows.iter().map(|r| r.rowid))
            && a.sequence == b.sequence
            && a.objects == b.objects
            && a.views == b.views
    }

    // ---- What SQLite stores (the expectations of a type change or an added column) ----

    /// How SQLite stores `v` in a column of type `type_sql` (STRICT or not): the oracle of
    /// a type change's copy. `Err`: a STRICT table refuses it.
    fn stored_as(type_sql: &str, strict: bool, v: &Value) -> Result<Value, String> {
        let c = Connection::open_in_memory().unwrap();
        let strict = if strict { " STRICT" } else { "" };
        c.execute_batch(&format!("CREATE TABLE conv (v {type_sql}){strict}"))
            .map_err(|e| e.to_string())?;
        c.execute("INSERT INTO conv (v) VALUES (?1)", [v])
            .map_err(|e| e.to_string())?;
        Ok(c.query_row("SELECT v FROM conv", [], |r| r.get(0)).unwrap())
    }

    /// The value an added column takes in the existing rows (`None`: depends on the time).
    fn default_of(column: &NewColumn, strict: bool) -> Result<Option<Value>, String> {
        let expr = match &column.default {
            ColumnDefault::None | ColumnDefault::Null => return Ok(Some(Value::Null)),
            ColumnDefault::Expression(e) => e,
        };
        if expr.to_ascii_uppercase().contains("CURRENT_") || expr.contains("datetime") {
            return Ok(None);
        }
        let c = Connection::open_in_memory().unwrap();
        let strict = if strict { " STRICT" } else { "" };
        c.execute_batch(&format!(
            "CREATE TABLE d (k INTEGER, v {} DEFAULT ({expr})){strict}",
            column.type_name
        ))
        .map_err(|e| e.to_string())?;
        c.execute("INSERT INTO d (k) VALUES (1)", [])
            .map_err(|e| e.to_string())?;
        Ok(Some(
            c.query_row("SELECT v FROM d", [], |r| r.get(0)).unwrap(),
        ))
    }

    // ---- The oracle -------------------------------------------------------------------

    /// One table of the corpus.
    struct Case {
        script: &'static str,
        schema: &'static str,
        table: &'static str,
        foreign_keys: bool,
        /// Statements that fire the table's triggers (`{t}` = the table's name after the
        /// commit), each with a query whose count must grow by one.
        fires: &'static [(&'static str, &'static str)],
    }

    /// What one commit did.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    enum Outcome {
        Refused,
        Direct,
        Rebuild,
        /// Planned, then failed on the data (NOT NULL, CHECK, UNIQUE, STRICT, foreign key):
        /// rolled back, nothing changed.
        FailedOnData,
    }

    /// Plans `ops` on the case's table, runs the plan with the protocol and checks the result
    /// against the oracle. Panics on any difference.
    fn check(case: &Case, ops: &[AlterOp]) -> Outcome {
        let c = open(case.script);
        c.execute_batch(if case.foreign_keys {
            "PRAGMA foreign_keys = ON"
        } else {
            "PRAGMA foreign_keys = OFF"
        })
        .unwrap();
        let before = snap(&c, case.schema, case.table);
        let fk_before = foreign_key_check(&c, case.schema);
        let plan = match plan_on(&c, case.schema, case.table, ops) {
            Ok(plan) => plan,
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Invalid, "{ops:?}: {}", e.message);
                assert!(e.message.chars().count() < 600, "{}", e.message);
                return Outcome::Refused;
            }
        };
        let what = format!("{ops:?}\n{}", plan.statements.join(";\n"));
        // Deterministic: the approval of a preview compares the statements.
        assert_eq!(
            plan_on(&c, case.schema, case.table, ops).unwrap(),
            plan,
            "{what}"
        );
        assert!(plan.transactional);
        assert_eq!(
            plan.rebuild,
            plan.notes.contains(&DdlNote::TableRebuild),
            "{what}"
        );
        for sql in &plan.statements {
            let first = sql
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_ascii_uppercase();
            assert!(
                !matches!(
                    first.as_str(),
                    "PRAGMA" | "BEGIN" | "COMMIT" | "ROLLBACK" | "SAVEPOINT"
                ),
                "{what}"
            );
            assert!(!sql.contains('\0'));
        }
        let final_name = ops
            .iter()
            .find_map(|op| match op {
                AlterOp::RenameTable { name } => Some(name.as_str()),
                _ => None,
            })
            .unwrap_or(case.table);
        let fired_before = fire_counts(&c, case, &[]);
        let result = execute(&c, case.schema, &plan);
        if let Err(e) = result {
            let data = [
                "NOT NULL constraint failed",
                "CHECK constraint failed",
                "UNIQUE constraint failed",
                "cannot store",
                "datatype mismatch",
                "FOREIGN KEY check failed",
            ]
            .iter()
            .any(|m| e.contains(m));
            assert!(
                data,
                "the plan failed on something other than the data: {e}\n{what}"
            );
            if !plan.rebuild {
                let unique_index = ops
                    .iter()
                    .any(|op| matches!(op, AlterOp::AddIndex { index } if index.unique));
                assert!(
                    unique_index && e.contains("UNIQUE"),
                    "a direct plan failed: {e}\n{what}"
                );
            }
            let after = snap(&c, case.schema, case.table);
            assert!(
                same_state(&before, &after),
                "a failed plan changed the table: {e}\n{what}"
            );
            return Outcome::FailedOnData;
        }
        let after = snap(&c, case.schema, final_name);
        compare(case, ops, &plan, &before, &after, &what);
        assert_eq!(after.integrity, "ok", "{what}");
        assert_eq!(foreign_key_check(&c, case.schema), fk_before, "{what}");
        // The temporary table is gone, whatever its name.
        assert!(
            !after.objects.iter().any(|o| o.1.contains(TEMP_SUFFIX))
                || before.objects.iter().any(|o| o.1.contains(TEMP_SUFFIX)),
            "{what}"
        );
        // Triggers still fire.
        let fired_after = fire_counts(&c, case, ops);
        for (k, (b, a)) in fired_before.iter().zip(&fired_after).enumerate() {
            let fire = case.fires[k];
            assert_eq!(b, &Ok(1), "fire {fire:?} before the commit");
            match a {
                Ok(n) => assert_eq!(*n, 1, "trigger of {fire:?} after the commit\n{what}"),
                // A row the new table refuses (an added NOT NULL column…), not a trigger.
                Err(e) => assert!(
                    e.contains("constraint failed") || e.contains("cannot store"),
                    "{fire:?} after the commit: {e}\n{what}"
                ),
            }
        }
        if plan.rebuild {
            Outcome::Rebuild
        } else {
            Outcome::Direct
        }
    }

    /// A fire statement of `case` after `ops`: `{t}` is the table under its final name,
    /// `{col:x}` the column `x` under its final name.
    fn fire_sql(template: &str, case: &Case, ops: &[AlterOp]) -> String {
        let mut table = case.table;
        for op in ops {
            if let AlterOp::RenameTable { name } = op {
                table = name;
            }
        }
        let mut out =
            template.replace("{t}", &format!("{}.{}", quoted(case.schema), quoted(table)));
        while let Some(at) = out.find("{col:") {
            let end = at + out[at..].find('}').unwrap();
            let column = out[at + 5..end].to_string();
            let mut name = column.clone();
            for op in ops {
                if let AlterOp::AlterColumn { name: old, patch } = op
                    && let Some(new) = &patch.name
                    && old.eq_ignore_ascii_case(&column)
                {
                    name = new.clone();
                }
            }
            out.replace_range(at..=end, &quoted(&name));
        }
        out
    }

    /// For each fire of the case: how much its query's count grows when the statement runs
    /// (rolled back), or why the statement fails.
    fn fire_counts(c: &Connection, case: &Case, ops: &[AlterOp]) -> Vec<Result<i64, String>> {
        case.fires
            .iter()
            .map(|(fire, count)| {
                let count = fire_sql(count, case, ops);
                let base: i64 = c.query_row(&count, [], |r| r.get(0)).unwrap();
                c.execute_batch("SAVEPOINT fire").unwrap();
                let fired = c.execute_batch(&fire_sql(fire, case, ops));
                let n: i64 = c.query_row(&count, [], |r| r.get(0)).unwrap();
                c.execute_batch("ROLLBACK TO fire; RELEASE fire").unwrap();
                fired.map(|_| n - base).map_err(|e| e.to_string())
            })
            .collect()
    }

    /// The renames of `ops` run directly on a fresh copy of the database: what SQLite's own
    /// RENAME does to the other objects of the schema.
    fn renamed_objects(case: &Case, ops: &[AlterOp]) -> Vec<(String, String, String, String)> {
        let c = open(case.script);
        c.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = OFF")
            .unwrap();
        let s = quoted(case.schema);
        let mut table = case.table.to_string();
        for op in ops {
            if let AlterOp::AlterColumn { name, patch } = op
                && let Some(new) = &patch.name
            {
                c.execute_batch(&format!(
                    "ALTER TABLE {s}.{} RENAME COLUMN {} TO {}",
                    quoted(&table),
                    quoted(name),
                    quoted(new)
                ))
                .unwrap();
            }
        }
        for op in ops {
            if let AlterOp::RenameTable { name } = op {
                c.execute_batch(&format!(
                    "ALTER TABLE {s}.{} RENAME TO {}",
                    quoted(&table),
                    quoted(name)
                ))
                .unwrap();
                table = name.clone();
            }
        }
        snap(&c, case.schema, &table).objects
    }

    /// A row after the commit: rowid, (column, cell).
    type GotRow = (Option<i64>, Vec<(String, String)>);
    /// A row as expected: rowid, (column, cell or `None` when any value goes).
    type WantRow = (Option<i64>, Vec<(String, Option<String>)>);

    fn compare(
        case: &Case,
        ops: &[AlterOp],
        plan: &DdlPlan,
        before: &Snap,
        after: &Snap,
        what: &str,
    ) {
        let strict = before.strict;
        let mut dropped: Vec<&str> = Vec::new();
        let mut renamed: Vec<(&str, &str)> = Vec::new();
        let mut patches: Vec<(&str, &ColumnPatch)> = Vec::new();
        let mut added: Vec<&NewColumn> = Vec::new();
        let mut dropped_indexes: Vec<&str> = Vec::new();
        let mut added_indexes: Vec<&NewIndex> = Vec::new();
        for op in ops {
            match op {
                AlterOp::DropColumn { name } => dropped.push(name),
                AlterOp::AlterColumn { name, patch } => match &patch.name {
                    Some(new) => renamed.push((name.as_str(), new.as_str())),
                    None => patches.push((name.as_str(), patch)),
                },
                AlterOp::AddColumn { column } => added.push(column),
                AlterOp::DropIndex { name } => dropped_indexes.push(name),
                AlterOp::AddIndex { index } => added_indexes.push(index),
                AlterOp::RenameTable { .. } => {}
            }
        }
        let new_name = |n: &str| {
            renamed
                .iter()
                .find(|(o, _)| o.eq_ignore_ascii_case(n))
                .map_or(n.to_string(), |(_, new)| new.to_string())
        };
        let is_dropped = |n: &str| dropped.iter().any(|d| d.eq_ignore_ascii_case(n));
        let patch_of = |n: &str| {
            patches
                .iter()
                .find(|(o, _)| o.eq_ignore_ascii_case(n))
                .map(|p| p.1)
        };
        let retyped = patches.iter().any(|(_, p)| p.type_name.is_some());

        // Columns.
        let mut want: Vec<Col> = Vec::new();
        for col in &before.columns {
            if is_dropped(&col.name) {
                continue;
            }
            let mut col = col.clone();
            col.name = new_name(&col.name);
            if let Some(p) = patch_of(&col.name) {
                if let Some(t) = &p.type_name {
                    col.ty = t.clone();
                }
                if let Some(nullable) = p.nullable {
                    let implied = col.pk > 0 && (before.without_rowid || strict);
                    col.notnull = if implied {
                        col.notnull.max(i64::from(!nullable))
                    } else {
                        i64::from(!nullable)
                    };
                }
                if let Some(d) = &p.default {
                    col.dflt = reported_default(d);
                }
            }
            want.push(col);
        }
        for a in &added {
            want.push(Col {
                name: a.name.clone(),
                ty: a.type_name.clone(),
                notnull: i64::from(!a.nullable),
                dflt: reported_default(&a.default),
                pk: 0,
                hidden: 0,
                coll: "BINARY".into(),
            });
        }
        let got: Vec<Col> = after.columns.clone();
        assert_eq!(got.len(), want.len(), "columns\n{what}");
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g.name, w.name, "{what}");
            assert!(
                g.ty.eq_ignore_ascii_case(&w.ty),
                "type of {}: {} / {}\n{what}",
                g.name,
                g.ty,
                w.ty
            );
            assert_eq!(
                (g.notnull, &g.dflt, g.pk, g.hidden),
                (w.notnull, &w.dflt, w.pk, w.hidden),
                "column {}\n{what}",
                g.name
            );
            assert!(
                g.coll.eq_ignore_ascii_case(&w.coll),
                "collation of {}: {} / {}\n{what}",
                g.name,
                g.coll,
                w.coll
            );
        }
        assert_eq!(after.without_rowid, before.without_rowid);
        assert_eq!(after.strict, before.strict);

        // Rows: rowids, values and their types.
        assert_eq!(after.rows.len(), before.rows.len(), "row count\n{what}");
        let generated: Vec<String> = before
            .columns
            .iter()
            .filter(|c| c.hidden >= 2)
            .map(|c| new_name(&c.name))
            .collect();
        let mut expected: Vec<WantRow> = Vec::new();
        for row in &before.rows {
            let mut cells = Vec::new();
            for (name, v) in &row.cells {
                if is_dropped(name) {
                    continue;
                }
                let name = new_name(name);
                let want = if generated.contains(&name) && retyped {
                    None
                } else {
                    match patch_of(&name).and_then(|p| p.type_name.as_ref()) {
                        Some(t) => Some(value_cell(&stored_as(t, strict, v).unwrap_or_else(|e| {
                            panic!("the copy should have failed: {e}\n{what}")
                        }))),
                        None => Some(value_cell(v)),
                    }
                };
                cells.push((name, want));
            }
            for a in &added {
                let v = default_of(a, strict).unwrap();
                cells.push((a.name.clone(), v.map(|v| value_cell(&v))));
            }
            expected.push((row.rowid, cells));
        }
        let got_rows: Vec<GotRow> = after
            .rows
            .iter()
            .map(|r| {
                (
                    r.rowid,
                    r.cells
                        .iter()
                        .map(|(n, v)| (n.clone(), value_cell(v)))
                        .collect(),
                )
            })
            .collect();
        let matches = |g: &GotRow, w: &WantRow| {
            g.0 == w.0
                && g.1.len() == w.1.len()
                && g.1
                    .iter()
                    .zip(&w.1)
                    .all(|((gn, gv), (wn, wv))| gn == wn && wv.as_ref().is_none_or(|wv| wv == gv))
        };
        if before.rows.iter().all(|r| r.rowid.is_some())
            && after.rows.iter().all(|r| r.rowid.is_some())
        {
            let mut expected = expected;
            expected.sort_by_key(|r| r.0);
            for (g, w) in got_rows.iter().zip(&expected) {
                assert!(
                    matches(g, w),
                    "row rowid {:?}:\n got {:?}\nwant {:?}\n{what}",
                    g.0,
                    g.1,
                    w.1
                );
            }
        } else {
            // No rowid to pair rows with: every expected row matches one row, once.
            let mut left: Vec<_> = got_rows.clone();
            for w in &expected {
                let k = left
                    .iter()
                    .position(|g| matches(&(None, g.1.clone()), &(None, w.1.clone())))
                    .unwrap_or_else(|| panic!("row {:?} is missing in {left:?}\n{what}", w.1));
                left.remove(k);
            }
        }

        // The AUTOINCREMENT counter.
        assert_eq!(after.sequence, before.sequence, "sqlite_sequence\n{what}");

        // Indexes.
        let affected: Vec<String> = plan
            .notes
            .iter()
            .find_map(|n| match n {
                DdlNote::IndexesAffected { names } => Some(names.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let coll_of = |n: &str| {
            after
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(n))
                .map(|c| c.coll.clone())
                .unwrap_or_default()
        };
        let mut want_indexes: Vec<IndexLine> = Vec::new();
        for ix in &before.indexes {
            if let Some(n) = &ix.name
                && (dropped_indexes.contains(&n.as_str()) || affected.contains(n))
            {
                continue;
            }
            if ix.cols.iter().any(|(c, ..)| is_dropped(c)) {
                assert!(
                    ix.name.is_none() || affected.contains(ix.name.as_ref().unwrap()),
                    "index {:?} on a dropped column is not noted\n{what}",
                    ix.name
                );
                continue;
            }
            let mut ix = ix.clone();
            for col in &mut ix.cols {
                col.0 = new_name(&col.0);
            }
            want_indexes.push(ix);
        }
        for ix in &added_indexes {
            want_indexes.push(IndexLine {
                name: Some(ix.name.clone()),
                unique: i64::from(ix.unique),
                origin: "c".into(),
                partial: 0,
                cols: ix
                    .columns
                    .iter()
                    .map(|c| (c.clone(), 0, coll_of(c)))
                    .collect(),
            });
        }
        want_indexes.sort_by_key(|x| format!("{x:?}"));
        let mut got_indexes = after.indexes.clone();
        got_indexes.sort_by_key(|x| format!("{x:?}"));
        assert_eq!(
            got_indexes.len(),
            want_indexes.len(),
            "indexes {got_indexes:?} / {want_indexes:?}\n{what}"
        );
        for (g, w) in got_indexes.iter().zip(&want_indexes) {
            assert_eq!(
                (&g.name, g.unique, &g.origin, g.partial, g.cols.len()),
                (&w.name, w.unique, &w.origin, w.partial, w.cols.len()),
                "{what}"
            );
            for (gc, wc) in g.cols.iter().zip(&w.cols) {
                assert_eq!(&gc.0, &wc.0, "{what}");
                assert_eq!(gc.1, wc.1, "{what}");
                assert!(gc.2.eq_ignore_ascii_case(&wc.2), "{what}");
            }
        }

        // Foreign keys of the table.
        let want_keys: Vec<String> = before
            .foreign_keys
            .iter()
            .filter(|k| !is_dropped(k.split(" -> ").next().unwrap()))
            .cloned()
            .collect();
        if renamed.is_empty()
            && !ops
                .iter()
                .any(|op| matches!(op, AlterOp::RenameTable { .. }))
        {
            assert_eq!(after.foreign_keys, want_keys, "foreign keys\n{what}");
        } else {
            assert_eq!(
                after.foreign_keys.len(),
                want_keys.len(),
                "foreign keys\n{what}"
            );
        }

        // Every other object of the schema: as SQLite's own renames leave them (no rename:
        // as they were), without the indexes the commit drops or adds.
        let renames = !renamed.is_empty()
            || ops
                .iter()
                .any(|op| matches!(op, AlterOp::RenameTable { .. }));
        let reference = if renames {
            renamed_objects(case, ops)
        } else {
            before.objects.clone()
        };
        let gone = |o: &(String, String, String, String)| {
            let name = o.1.as_str();
            o.0 == "index"
                && (dropped_indexes.contains(&name)
                    || affected.iter().any(|a| a == name)
                    || added_indexes.iter().any(|a| a.name == name))
        };
        let want_objects: Vec<_> = reference.iter().filter(|o| !gone(o)).collect();
        let got_objects: Vec<_> = after.objects.iter().filter(|o| !gone(o)).collect();
        assert_eq!(got_objects, want_objects, "objects of the schema\n{what}");

        // Views run, and return as many rows as before unless a type changed.
        assert_eq!(after.views.len(), before.views.len(), "{what}");
        for ((name, b), (_, a)) in before.views.iter().zip(&after.views) {
            assert!(
                a.is_ok() || b.is_err(),
                "view {name} no longer runs: {a:?}\n{what}"
            );
            if !retyped {
                assert_eq!(a, b, "view {name}\n{what}");
            }
        }
    }

    /// `dflt_value` as SQLite reports a default set by the generator.
    fn reported_default(d: &ColumnDefault) -> Option<String> {
        match d {
            ColumnDefault::None => None,
            ColumnDefault::Null => Some("NULL".into()),
            ColumnDefault::Expression(e) => {
                let inner = e
                    .strip_prefix('(')
                    .and_then(|x| x.strip_suffix(')'))
                    .filter(|x| !x.contains('(') && !x.contains(')'));
                Some(inner.unwrap_or(e).trim().to_string())
            }
        }
    }

    // ---- The corpus -------------------------------------------------------------------

    const ITEMS: &str = "
        CREATE TABLE items (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL COLLATE NOCASE,
          qty INTEGER DEFAULT 0 CHECK (qty >= 0),
          price REAL,
          note TEXT,
          code TEXT UNIQUE,
          raw BLOB,
          total REAL GENERATED ALWAYS AS (qty * price) VIRTUAL,
          label TEXT AS (upper(name)) STORED
        );
        CREATE INDEX items_name ON items (name);
        CREATE INDEX items_partial ON items (qty) WHERE note IS NOT NULL;
        CREATE INDEX items_expr ON items (lower(code));
        CREATE INDEX items_price ON items (price DESC, raw);
        CREATE TABLE log (x);
        CREATE TABLE orders (item TEXT);
        CREATE TRIGGER items_ins AFTER INSERT ON items BEGIN INSERT INTO log (x) VALUES (new.name); END;
        CREATE TRIGGER orders_ins AFTER INSERT ON orders
          BEGIN INSERT INTO log (x) SELECT name FROM items WHERE name = new.item; END;
        CREATE VIEW items_view AS SELECT id, name FROM items WHERE qty > 0;
        CREATE VIEW items_all AS SELECT * FROM items;
        CREATE VIEW items_count AS SELECT count(*) AS n FROM items_view;
        INSERT INTO items (name, qty, price, note, code, raw) VALUES
          ('a', 1, 1.5, 'n', 'c1', X'00ff'),
          ('B', 2, 0.30000000000000004, NULL, '007', NULL),
          ('c', 0, NULL, 'x', NULL, X''),
          ('d', 3, 9007199254740993, '1e3', '12', NULL),
          ('e', 5, -0.0, ' 7 ', 'abc', 'text in a blob column');
        DELETE FROM items WHERE id = 4;
        INSERT INTO items (id, name) VALUES (10, 'gap');
        DELETE FROM items WHERE id = 10;
    ";

    const PLAIN: &str = "
        CREATE TABLE plain (rowid TEXT, oid TEXT, v ANY, w, z NUMERIC DEFAULT 'x');
        CREATE INDEX plain_w ON plain (w COLLATE NOCASE);
        INSERT INTO plain (_rowid_, rowid, oid, v, w, z) VALUES
          (5, 'r', 'o', 1, 'x', '1.0'), (7, NULL, 'p', 'text', 2.5, '007'),
          (100, 'z', NULL, X'01', NULL, 'abc'), (-3, '', '', 1e300, 'W', NULL);
    ";

    const WITHOUT_ROWID: &str = "
        CREATE TABLE wr (a TEXT, b INTEGER, c REAL DEFAULT 1.5, d TEXT COLLATE RTRIM,
          PRIMARY KEY (a, b)) WITHOUT ROWID;
        CREATE INDEX wr_d ON wr (d);
        INSERT INTO wr VALUES ('x', 1, 2.0, 'd '), ('y', 2, NULL, NULL), ('x', 3, 0.1, 'e');
    ";

    const STRICT: &str = "
        CREATE TABLE st (id INTEGER PRIMARY KEY, i INT, r REAL, t TEXT, b BLOB, a ANY) STRICT;
        CREATE INDEX st_t ON st (t);
        INSERT INTO st VALUES (1, 1, 1.5, '007', X'00', 'x'), (2, NULL, 2, 'abc', NULL, 3),
          (3, 5, NULL, '12', NULL, NULL);
    ";

    const FAMILY: &str = "
        CREATE TABLE parent (id INTEGER PRIMARY KEY, k TEXT UNIQUE, v TEXT);
        CREATE TABLE child (cid INTEGER PRIMARY KEY,
          pid INTEGER REFERENCES parent (id) ON DELETE CASCADE,
          pk TEXT REFERENCES parent (k) ON UPDATE CASCADE, w TEXT);
        CREATE TABLE selfref (id INTEGER PRIMARY KEY,
          up INTEGER REFERENCES selfref (id) ON DELETE CASCADE, v TEXT);
        CREATE TABLE implicit_child (x INTEGER REFERENCES parent);
        CREATE TABLE clog (x);
        CREATE TRIGGER child_upd AFTER UPDATE ON child BEGIN INSERT INTO clog VALUES (old.cid); END;
        INSERT INTO parent VALUES (1, 'a', 'x'), (2, 'b', NULL), (3, 'c', 'unused');
        INSERT INTO child VALUES (1, 1, 'a', 'w'), (2, 2, 'b', NULL), (3, NULL, NULL, 'z');
        INSERT INTO selfref VALUES (1, NULL, 'root'), (2, 1, 'kid'), (3, 2, 'grandkid');
        INSERT INTO implicit_child VALUES (1), (2);
    ";

    const WEIRD: &str = "
        CREATE TABLE \"we\"\"ird; --
名前 😀\" (\"sel\"\"ect\" INTEGER PRIMARY KEY, \"it's\" TEXT, \"a;b\" REAL DEFAULT 0,
          \"x--y\" TEXT, \"order\" TEXT, [br acket] TEXT, \"sqlite_col\" INT);
        CREATE INDEX \"idx \"\"q\"\"\" ON \"we\"\"ird; --
名前 😀\" (\"it's\");
        CREATE VIEW \"v'w\" AS SELECT \"it's\", \"order\" FROM \"we\"\"ird; --
名前 😀\";
        CREATE TABLE \"lo;g\" (x);
        CREATE TRIGGER \"t;r\" AFTER INSERT ON \"we\"\"ird; --
名前 😀\" BEGIN INSERT INTO \"lo;g\" VALUES (new.\"it's\"); END;
        INSERT INTO \"we\"\"ird; --
名前 😀\" VALUES (1, 'it''s', 1.25, '--', 'o', 'b', 1), (2, NULL, NULL, NULL, NULL, NULL, NULL);
    ";

    const DESC_KEY: &str = "
        CREATE TABLE dpk (id INTEGER PRIMARY KEY DESC, v TEXT, w INTEGER);
        INSERT INTO dpk (rowid, id, v, w) VALUES (100, 3, 'a', 1), (200, 1, 'b', NULL);
    ";

    const ATTACHED: &str = "
        ATTACH ':memory:' AS aux;
        CREATE TABLE main.at (z);
        CREATE TABLE aux.at (id INTEGER PRIMARY KEY, a TEXT, b INTEGER, c TEXT);
        CREATE INDEX aux.at_a ON at (a);
        CREATE VIEW aux.at_v AS SELECT a FROM at;
        CREATE TABLE aux.atlog (x);
        CREATE TRIGGER aux.at_t AFTER INSERT ON at BEGIN INSERT INTO atlog VALUES (new.a); END;
        INSERT INTO aux.at VALUES (1, 'x', 1, 'c'), (5, 'y', NULL, NULL);
    ";

    const TEMP: &str = "
        CREATE TABLE tt (z);
        CREATE TEMP TABLE tt (k TEXT PRIMARY KEY, v, w REAL);
        CREATE INDEX temp.tt_v ON tt (v);
        CREATE TEMP VIEW tt_view AS SELECT k FROM temp.tt;
        INSERT INTO temp.tt VALUES ('a', 1, 0.5), ('b', NULL, NULL);
    ";

    const COLLIDING: &str = "
        CREATE TABLE coll (a INTEGER, b TEXT);
        CREATE VIEW coll__tablemax_new AS SELECT 1;
        CREATE INDEX \"COLL__TABLEMAX_NEW_2\" ON coll (a);
        CREATE TABLE \"coll__tablemax_new_3\" (x);
        INSERT INTO coll VALUES (1, 'x'), (2, NULL);
    ";

    const CASES: &[Case] = &[
        Case {
            script: ITEMS,
            schema: "main",
            table: "items",
            foreign_keys: true,
            fires: &[
                (
                    "INSERT INTO {t} ({col:name}) VALUES ('fire')",
                    "SELECT count(*) FROM log",
                ),
                (
                    "INSERT INTO orders VALUES ('a')",
                    "SELECT count(*) FROM log",
                ),
            ],
        },
        Case {
            script: PLAIN,
            schema: "main",
            table: "plain",
            foreign_keys: false,
            fires: &[],
        },
        Case {
            script: WITHOUT_ROWID,
            schema: "main",
            table: "wr",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: STRICT,
            schema: "main",
            table: "st",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: FAMILY,
            schema: "main",
            table: "parent",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: FAMILY,
            schema: "main",
            table: "child",
            foreign_keys: true,
            fires: &[(
                "UPDATE {t} SET {col:cid} = {col:cid} WHERE {col:cid} = 3",
                "SELECT count(*) FROM clog",
            )],
        },
        Case {
            script: FAMILY,
            schema: "main",
            table: "selfref",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: WEIRD,
            schema: "main",
            table: "we\"ird; --\n名前 😀",
            foreign_keys: true,
            fires: &[(
                "INSERT INTO {t} ({col:it's}) VALUES ('fire')",
                "SELECT count(*) FROM \"lo;g\"",
            )],
        },
        Case {
            script: DESC_KEY,
            schema: "main",
            table: "dpk",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: ATTACHED,
            schema: "aux",
            table: "at",
            foreign_keys: true,
            fires: &[(
                "INSERT INTO {t} ({col:a}) VALUES ('fire')",
                "SELECT count(*) FROM aux.atlog",
            )],
        },
        Case {
            script: TEMP,
            schema: "temp",
            table: "tt",
            foreign_keys: true,
            fires: &[],
        },
        Case {
            script: COLLIDING,
            schema: "main",
            table: "coll",
            foreign_keys: true,
            fires: &[],
        },
    ];

    fn case(table: &str) -> &'static Case {
        CASES.iter().find(|c| c.table == table).unwrap()
    }

    // ---- Changes ----------------------------------------------------------------------

    fn add(name: &str, type_name: &str, nullable: bool, default: ColumnDefault) -> AlterOp {
        AlterOp::AddColumn {
            column: NewColumn {
                name: name.into(),
                type_name: type_name.into(),
                nullable,
                default,
                comment: None,
            },
        }
    }

    fn expr(e: &str) -> ColumnDefault {
        ColumnDefault::Expression(e.into())
    }

    fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
        AlterOp::AlterColumn {
            name: name.into(),
            patch,
        }
    }

    fn retype(name: &str, type_name: &str) -> AlterOp {
        alter(
            name,
            ColumnPatch {
                type_name: Some(type_name.into()),
                ..ColumnPatch::default()
            },
        )
    }

    fn rename(name: &str, new: &str) -> AlterOp {
        alter(
            name,
            ColumnPatch {
                name: Some(new.into()),
                ..ColumnPatch::default()
            },
        )
    }

    fn drop_column(name: &str) -> AlterOp {
        AlterOp::DropColumn { name: name.into() }
    }

    fn add_index(name: &str, columns: &[&str], unique: bool) -> AlterOp {
        AlterOp::AddIndex {
            index: NewIndex {
                name: name.into(),
                columns: columns.iter().map(|c| c.to_string()).collect(),
                unique,
            },
        }
    }

    fn drop_index(name: &str) -> AlterOp {
        AlterOp::DropIndex { name: name.into() }
    }

    fn rename_table(name: &str) -> AlterOp {
        AlterOp::RenameTable { name: name.into() }
    }

    /// The plan of `ops` on a case's table.
    fn plan_case(case: &Case, ops: &[AlterOp]) -> AppResult<DdlPlan> {
        let c = open(case.script);
        plan_on(&c, case.schema, case.table, ops)
    }

    fn refusal(case: &Case, ops: &[AlterOp]) -> String {
        let e = plan_case(case, ops).expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Invalid);
        e.message
    }

    /// Runs `ops` through the oracle and says what happened.
    fn oracle(table: &str, ops: &[AlterOp]) -> Outcome {
        check(case(table), ops)
    }

    // ---- The plan's tests ---------------------------------------------------------------

    #[test]
    fn direct_alters_for_rename_add_and_drop() {
        let items = case("items");
        let plan = plan_case(
            items,
            &[
                rename_table("goods"),
                add("added", "TEXT", true, ColumnDefault::None),
                drop_column("note"),
                drop_index("items_partial"),
                add("n", "INTEGER", false, expr("-1")),
                add_index("goods_added", &["added", "qty"], true),
            ],
        )
        .unwrap();
        assert_eq!(
            plan.statements,
            [
                r#"DROP INDEX "main"."items_partial""#,
                r#"ALTER TABLE "main"."items" DROP COLUMN "note""#,
                r#"ALTER TABLE "main"."items" ADD COLUMN "added" TEXT"#,
                r#"ALTER TABLE "main"."items" ADD COLUMN "n" INTEGER NOT NULL DEFAULT -1"#,
                r#"CREATE UNIQUE INDEX "main"."goods_added" ON "items" ("added", "qty")"#,
                r#"ALTER TABLE "main"."items" RENAME TO "goods""#,
            ]
        );
        assert!(!plan.rebuild && plan.transactional && plan.notes.is_empty());
        let plan = plan_case(items, &[rename("price", "unit price")]).unwrap();
        assert_eq!(
            plan.statements,
            [r#"ALTER TABLE "main"."items" RENAME COLUMN "price" TO "unit price""#]
        );
        // And SQLite takes them.
        for ops in [
            vec![
                rename_table("goods"),
                add("added", "TEXT", true, ColumnDefault::None),
                drop_column("note"),
                drop_index("items_partial"),
                add("n", "INTEGER", false, expr("-1")),
                add_index("goods_added", &["added", "qty"], false),
            ],
            vec![rename("price", "unit price")],
            vec![
                add("t", "TEXT", false, expr("'x'")),
                add("b", "BOOLEAN", true, expr("TRUE")),
            ],
            vec![
                add("z", "BLOB", true, expr("X'00'")),
                add("y", "REAL", false, expr("+1.5")),
            ],
            vec![add("nul", "INT", true, ColumnDefault::Null)],
        ] {
            assert_eq!(oracle("items", &ops), Outcome::Direct, "{ops:?}");
        }
    }

    #[test]
    fn add_column_rebuilds_when_alter_cannot() {
        let items = case("items");
        for (column, why) in [
            (
                add("c", "TEXT", false, ColumnDefault::None),
                "NOT NULL without a default",
            ),
            (
                add("c", "TEXT", false, ColumnDefault::Null),
                "NOT NULL with DEFAULT NULL",
            ),
            (
                add("c", "TEXT", false, expr("NULL")),
                "NOT NULL with DEFAULT NULL typed",
            ),
            (
                add("c", "TEXT", true, expr("CURRENT_TIMESTAMP")),
                "CURRENT_TIMESTAMP",
            ),
            (add("c", "TEXT", true, expr("current_date")), "CURRENT_DATE"),
            (add("c", "INTEGER", true, expr("(1 + 2)")), "parenthesized"),
            (
                add("c", "TEXT", true, expr("datetime('now')")),
                "a function call",
            ),
            (add("c", "TEXT", true, expr("abc")), "a bare name"),
        ] {
            let plan = plan_case(items, std::slice::from_ref(&column)).unwrap();
            assert!(plan.rebuild, "{why}");
            assert_eq!(plan.notes[0], DdlNote::TableRebuild, "{why}");
        }
        // Run: the empty-table-only one fails on the rows, the others keep every row.
        assert_eq!(
            oracle("items", &[add("c", "TEXT", false, ColumnDefault::None)]),
            Outcome::FailedOnData
        );
        for ops in [
            vec![add("c", "TEXT", true, expr("CURRENT_TIMESTAMP"))],
            vec![add("c", "INTEGER", false, expr("(1 + 2)"))],
            vec![add("c", "TEXT", true, expr("datetime('now')"))],
        ] {
            assert_eq!(oracle("items", &ops), Outcome::Rebuild, "{ops:?}");
        }
    }

    #[test]
    fn drop_column_rebuilds_when_the_column_is_referenced() {
        let items = case("items");
        // In an index: rebuilt, the index goes and is noted.
        let plan = plan_case(items, &[drop_column("raw")]).unwrap();
        assert!(plan.rebuild);
        assert!(plan.notes.contains(&DdlNote::IndexesAffected {
            names: vec!["items_price".into()]
        }));
        // In an expression index: refused (see indexes_on_dropped_columns_are_dropped_and_noted).
        assert!(
            plan_case(items, &[drop_column("code")])
                .is_err_and(|e| e.message.contains("items_expr"))
        );
        assert!(
            plan_case(case("child"), &[drop_column("pk")])
                .unwrap()
                .rebuild
        );
        // Not indexed, not named: direct.
        assert!(
            !plan_case(items, &[drop_column("note"), drop_index("items_partial")])
                .unwrap()
                .rebuild
        );
        for (table, ops) in [
            ("items", vec![drop_column("raw")]),
            ("child", vec![drop_column("pk")]),
            ("wr", vec![drop_column("d")]),
            ("st", vec![drop_column("t")]),
        ] {
            assert_eq!(oracle(table, &ops), Outcome::Rebuild, "{table} {ops:?}");
        }
        assert_eq!(oracle("child", &[drop_column("w")]), Outcome::Direct);
    }

    #[test]
    fn type_null_and_default_changes_rebuild() {
        for (table, op) in [
            ("items", retype("name", "VARCHAR(30)")),
            ("items", retype("price", "TEXT")),
            ("items", retype("raw", "TEXT")),
            (
                "items",
                alter(
                    "note",
                    ColumnPatch {
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            (
                "items",
                alter(
                    "price",
                    ColumnPatch {
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            (
                "items",
                alter(
                    "name",
                    ColumnPatch {
                        nullable: Some(true),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            (
                "items",
                alter(
                    "qty",
                    ColumnPatch {
                        default: Some(ColumnDefault::None),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            (
                "items",
                alter(
                    "note",
                    ColumnPatch {
                        default: Some(expr("'n/a'")),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            ("plain", retype("z", "TEXT")),
            ("plain", retype("v", "INTEGER")),
            (
                "plain",
                alter(
                    "w",
                    ColumnPatch {
                        default: Some(expr("CURRENT_TIME")),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            ("wr", retype("c", "INTEGER")),
            ("wr", retype("a", "VARCHAR(5)")),
            ("st", retype("t", "INTEGER")),
            ("st", retype("i", "TEXT")),
            ("st", retype("a", "REAL")),
            (
                "st",
                alter(
                    "r",
                    ColumnPatch {
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            ("child", retype("w", "BLOB")),
            ("child", retype("pid", "TEXT")),
            ("parent", retype("k", "INTEGER")),
            (
                "selfref",
                alter(
                    "v",
                    ColumnPatch {
                        nullable: Some(false),
                        default: Some(expr("'?'")),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            ("dpk", retype("w", "TEXT")),
        ] {
            let plan = plan_case(case(table), std::slice::from_ref(&op)).unwrap();
            assert!(plan.rebuild, "{table} {op:?}");
            let outcome = oracle(table, std::slice::from_ref(&op));
            assert!(
                matches!(outcome, Outcome::Rebuild | Outcome::FailedOnData),
                "{table} {op:?}"
            );
        }
        // What fails on the data fails whole.
        for (table, op) in [
            (
                "items",
                alter(
                    "price",
                    ColumnPatch {
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                ),
            ),
            ("st", retype("t", "INTEGER")),
            (
                "wr",
                alter(
                    "c",
                    ColumnPatch {
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                ),
            ),
        ] {
            assert_eq!(
                oracle(table, std::slice::from_ref(&op)),
                Outcome::FailedOnData,
                "{table} {op:?}"
            );
        }
        // A type affinity change is noted, and any type change of a key column.
        let notes = |table: &str, op: AlterOp| plan_case(case(table), &[op]).unwrap().notes;
        assert!(
            notes("items", retype("raw", "INTEGER")).contains(&DdlNote::ValuesConverted {
                columns: vec!["raw".into()]
            })
        );
        assert!(
            !notes("items", retype("price", "DOUBLE"))
                .iter()
                .any(|n| matches!(n, DdlNote::ValuesConverted { .. }))
        );
        assert!(
            notes("wr", retype("a", "VARCHAR(5)")).contains(&DdlNote::ValuesConverted {
                columns: vec!["a".into()]
            })
        );
        assert!(
            notes("st", retype("i", "INTEGER"))
                .iter()
                .all(|n| !matches!(n, DdlNote::ValuesConverted { .. }))
        );
    }

    #[test]
    fn rebuild_statement_sequence() {
        let ops = [
            alter(
                "price",
                ColumnPatch {
                    default: Some(expr("0")),
                    ..ColumnPatch::default()
                },
            ),
            add_index("items_note", &["note"], false),
        ];
        let plan = plan_case(case("items"), &ops).unwrap();
        let create = r#"CREATE TABLE "main"."items__tablemax_new" (
          id INTEGER PRIMARY KEY AUTOINCREMENT,
          name TEXT NOT NULL COLLATE NOCASE,
          qty INTEGER DEFAULT 0 CHECK (qty >= 0),
          price REAL DEFAULT 0,
          note TEXT,
          code TEXT UNIQUE,
          raw BLOB,
          total REAL GENERATED ALWAYS AS (qty * price) VIRTUAL,
          label TEXT AS (upper(name)) STORED
        )"#;
        let expected = [
            r#"DROP TRIGGER "main"."items_ins""#,
            r#"DROP TRIGGER "main"."orders_ins""#,
            r#"DROP VIEW "main"."items_view""#,
            r#"DROP VIEW "main"."items_all""#,
            r#"DROP VIEW "main"."items_count""#,
            create,
            r#"INSERT OR ABORT INTO "main"."items__tablemax_new" ("id", "name", "qty", "price", "note", "code", "raw", rowid) SELECT "id", "name", "qty", "price", "note", "code", "raw", rowid FROM "main"."items""#,
            r#"DELETE FROM "main"."sqlite_sequence" WHERE name = 'items__tablemax_new'"#,
            r#"INSERT INTO "main"."sqlite_sequence" (name, seq) SELECT 'items__tablemax_new', seq FROM "main"."sqlite_sequence" WHERE name = 'items'"#,
            r#"DROP TABLE "main"."items""#,
            r#"ALTER TABLE "main"."items__tablemax_new" RENAME TO "items""#,
            r#"CREATE INDEX "main".items_name ON items (name)"#,
            r#"CREATE INDEX "main".items_partial ON items (qty) WHERE note IS NOT NULL"#,
            r#"CREATE INDEX "main".items_expr ON items (lower(code))"#,
            r#"CREATE INDEX "main".items_price ON items (price DESC, raw)"#,
            r#"CREATE VIEW "main".items_view AS SELECT id, name FROM items WHERE qty > 0"#,
            r#"CREATE VIEW "main".items_all AS SELECT * FROM items"#,
            r#"CREATE VIEW "main".items_count AS SELECT count(*) AS n FROM items_view"#,
            r#"CREATE TRIGGER "main".items_ins AFTER INSERT ON items BEGIN INSERT INTO log (x) VALUES (new.name); END"#,
            "CREATE TRIGGER \"main\".orders_ins AFTER INSERT ON orders\n          BEGIN INSERT INTO log (x) SELECT name FROM items WHERE name = new.item; END",
            r#"CREATE INDEX "main"."items_note" ON "items" ("note")"#,
        ];
        assert_eq!(plan.statements, expected);
        assert_eq!(plan.notes, [DdlNote::TableRebuild]);
        assert!(plan.rebuild && plan.transactional);
        assert_eq!(oracle("items", &ops), Outcome::Rebuild);
    }

    #[test]
    fn rebuild_keeps_the_autoincrement_counter() {
        let c = open(ITEMS);
        let plan = plan_on(&c, "main", "items", &[retype("raw", "TEXT")]).unwrap();
        assert_eq!(
            c.query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'items'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            10
        );
        execute(&c, "main", &plan).unwrap();
        c.execute("INSERT INTO items (name) VALUES ('next')", [])
            .unwrap();
        // Ids 4 and 10 were used and deleted: never given again.
        assert_eq!(c.last_insert_rowid(), 11);
        // A table that never had a row keeps having no sqlite_sequence row.
        let c = open("CREATE TABLE e (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT)");
        let plan = plan_on(&c, "main", "e", &[retype("v", "INTEGER")]).unwrap();
        execute(&c, "main", &plan).unwrap();
        let rows: i64 = c
            .query_row("SELECT count(*) FROM sqlite_sequence", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn rebuild_copies_rowid_but_not_generated_columns() {
        let plan = plan_case(case("items"), &[retype("raw", "TEXT")]).unwrap();
        let insert = plan
            .statements
            .iter()
            .find(|s| s.starts_with("INSERT OR ABORT"))
            .unwrap();
        assert!(
            !insert.contains("total") && !insert.contains("label"),
            "{insert}"
        );
        assert!(
            insert.ends_with(r#""raw", rowid FROM "main"."items""#),
            "{insert}"
        );
        // `rowid` and `oid` are columns there: the rowid is copied as `_rowid_`.
        let plan = plan_case(case("plain"), &[retype("w", "TEXT")]).unwrap();
        let insert = plan
            .statements
            .iter()
            .find(|s| s.starts_with("INSERT OR ABORT"))
            .unwrap();
        assert_eq!(
            insert,
            r#"INSERT OR ABORT INTO "main"."plain__tablemax_new" ("rowid", "oid", "v", "w", "z", _rowid_) SELECT "rowid", "oid", "v", "w", "z", _rowid_ FROM "main"."plain""#
        );
        assert_eq!(oracle("plain", &[retype("w", "TEXT")]), Outcome::Rebuild);
        // A key that is not the rowid (INTEGER PRIMARY KEY DESC): rowids kept apart.
        assert_eq!(oracle("dpk", &[retype("v", "INTEGER")]), Outcome::Rebuild);
        // A new column never takes a rowid name (it would hide the rowid), whatever the case.
        for name in ["_rowid_", "ROWID", "Oid"] {
            assert_eq!(
                refusal(
                    case("items"),
                    &[add(name, "INT", true, ColumnDefault::None)]
                ),
                format!(
                    "change 0: a column cannot be named \"{name}\": the name would hide the \
                     table's rowid (SQLite keeps rowid, _rowid_ and oid for it)"
                )
            );
            assert!(
                refusal(case("items"), &[rename("note", name)])
                    .starts_with("change 0: a column cannot be named")
            );
        }
        // A table that already hides all three (another tool made it): its rowids cannot be
        // copied, so a rebuild is refused.
        let hidden = adhoc(
            "CREATE TABLE z (rowid TEXT, _rowid_ TEXT, oid TEXT, v TEXT); INSERT INTO z VALUES ('a', 'b', 'c', 'd');",
            "main",
            "z",
        );
        assert_eq!(
            refusal(&hidden, &[retype("v", "INTEGER")]),
            "change 0: the table has columns named rowid, _rowid_ and oid: its rowids cannot be copied"
        );
        assert_eq!(
            check(&hidden, &[add("w", "TEXT", true, ColumnDefault::None)]),
            Outcome::Direct
        );
        for op in [drop_column("oid"), rename("rowid", "r")] {
            assert_eq!(
                refusal(case("plain"), std::slice::from_ref(&op)),
                format!(
                    "change 0: column \"{}\" hides the table's rowid: SQLite does not drop or \
                     rename it",
                    if matches!(op, AlterOp::DropColumn { .. }) {
                        "oid"
                    } else {
                        "rowid"
                    }
                )
            );
        }
        // Without a rowid there is nothing to hide.
        assert_eq!(
            check(case("wr"), &[add("oid", "TEXT", true, ColumnDefault::None)]),
            Outcome::Direct
        );
    }

    #[test]
    fn without_rowid_copy_has_no_rowid() {
        let plan = plan_case(case("wr"), &[retype("c", "TEXT")]).unwrap();
        let insert = plan
            .statements
            .iter()
            .find(|s| s.starts_with("INSERT OR ABORT"))
            .unwrap();
        assert_eq!(
            insert,
            r#"INSERT OR ABORT INTO "main"."wr__tablemax_new" ("a", "b", "c", "d") SELECT "a", "b", "c", "d" FROM "main"."wr""#
        );
        assert_eq!(oracle("wr", &[retype("c", "TEXT")]), Outcome::Rebuild);
        assert_eq!(
            oracle(
                "wr",
                &[drop_column("c"), add("e", "TEXT", false, expr("'e'"))]
            ),
            Outcome::Direct
        );
    }

    #[test]
    fn indexes_on_dropped_columns_are_dropped_and_noted() {
        let plan = plan_case(
            case("items"),
            &[
                drop_column("raw"),
                drop_column("note"),
                drop_index("items_partial"),
            ],
        )
        .unwrap();
        assert_eq!(
            plan.notes,
            [
                DdlNote::TableRebuild,
                DdlNote::IndexesAffected {
                    names: vec!["items_price".into()]
                }
            ]
        );
        assert!(
            !plan
                .statements
                .iter()
                .any(|s| s.contains("items_price") || s.contains("items_partial"))
        );
        assert_eq!(
            oracle(
                "items",
                &[
                    drop_column("raw"),
                    drop_column("note"),
                    drop_index("items_partial")
                ]
            ),
            Outcome::Rebuild
        );
        // An index that names the column in its WHERE or an expression: refused, named.
        assert_eq!(
            refusal(case("items"), &[drop_column("note")]),
            "change 0: index \"items_partial\" uses column \"note\" in an expression or a WHERE clause: drop the index first"
        );
        assert_eq!(
            refusal(case("items"), &[retype("code", "BLOB")]),
            "change 0: index \"items_expr\" uses column \"code\" in an expression or a WHERE clause: drop the index first"
        );
        assert_eq!(
            oracle("items", &[retype("code", "BLOB"), drop_index("items_expr")]),
            Outcome::Rebuild
        );
    }

    #[test]
    fn column_rename_with_rebuild_is_refused() {
        let items = case("items");
        assert_eq!(
            refusal(items, &[retype("raw", "TEXT"), rename("price", "cost")]),
            "change 1: commit the column rename first, this commit rebuilds the table"
        );
        assert_eq!(
            refusal(
                items,
                &[alter(
                    "note",
                    ColumnPatch {
                        name: Some("n2".into()),
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    }
                )]
            ),
            "change 0: commit the column rename first, this commit rebuilds the table"
        );
        assert_eq!(
            refusal(
                items,
                &[
                    rename("price", "cost"),
                    add("c", "TEXT", false, ColumnDefault::None)
                ]
            ),
            "change 0: commit the column rename first, this commit rebuilds the table"
        );
        // With direct changes it goes.
        assert_eq!(
            oracle(
                "items",
                &[
                    rename("price", "cost"),
                    add("c", "TEXT", true, ColumnDefault::None)
                ]
            ),
            Outcome::Direct
        );
    }

    #[test]
    fn temp_name_avoids_existing_names() {
        let names: Vec<String> = ["t__tablemax_new", "T__TABLEMAX_NEW_2", "other"]
            .map(String::from)
            .to_vec();
        assert_eq!(temp_name("t", &names), "t__tablemax_new_3");
        assert_eq!(temp_name("u", &names), "u__tablemax_new");
        // COLLIDING has a view, an index and a table on the first three names.
        let plan = plan_case(case("coll"), &[retype("b", "INTEGER")]).unwrap();
        assert!(
            plan.statements
                .iter()
                .any(|s| s.starts_with(r#"CREATE TABLE "main"."coll__tablemax_new_4""#))
        );
        assert_eq!(oracle("coll", &[retype("b", "INTEGER")]), Outcome::Rebuild);
    }

    #[test]
    fn attached_schema_qualifies_index_names() {
        let at = case("at");
        let plan = plan_case(at, &[add_index("at_b", &["b"], false), drop_index("at_a")]).unwrap();
        assert_eq!(
            plan.statements,
            [
                r#"DROP INDEX "aux"."at_a""#,
                r#"CREATE INDEX "aux"."at_b" ON "at" ("b")"#
            ]
        );
        let plan = plan_case(at, &[retype("b", "TEXT")]).unwrap();
        assert!(
            plan.statements
                .contains(&r#"CREATE INDEX "aux".at_a ON at (a)"#.to_string()),
            "{:?}",
            plan.statements
        );
        assert!(
            plan.statements
                .contains(&r#"ALTER TABLE "aux"."at__tablemax_new" RENAME TO "at""#.to_string())
        );
        for ops in [
            vec![add_index("at_b", &["b"], false), drop_index("at_a")],
            vec![retype("b", "TEXT")],
            vec![retype("b", "TEXT"), rename_table("at2")],
            vec![
                drop_column("c"),
                add("d", "TEXT", false, ColumnDefault::None),
            ],
        ] {
            assert!(
                matches!(
                    oracle("at", &ops),
                    Outcome::Rebuild | Outcome::Direct | Outcome::FailedOnData
                ),
                "{ops:?}"
            );
        }
        // main.at is another table: untouched.
        let c = open(ATTACHED);
        let plan = plan_on(&c, "aux", "at", &[retype("b", "TEXT")]).unwrap();
        execute(&c, "aux", &plan).unwrap();
        assert_eq!(snap(&c, "main", "at").columns.len(), 1);
        // The temp schema.
        for ops in [
            vec![retype("w", "TEXT")],
            vec![drop_column("w")],
            vec![add_index("tt_w", &["w"], true)],
        ] {
            assert!(
                matches!(oracle("tt", &ops), Outcome::Rebuild | Outcome::Direct),
                "{ops:?}"
            );
        }
    }

    #[test]
    fn table_rename_after_rebuild() {
        let plan = plan_case(
            case("child"),
            &[rename_table("kids"), retype("w", "INTEGER")],
        )
        .unwrap();
        assert_eq!(
            plan.statements.last().unwrap(),
            r#"ALTER TABLE "main"."child" RENAME TO "kids""#
        );
        for (table, ops) in [
            ("child", vec![rename_table("kids"), retype("w", "INTEGER")]),
            (
                "parent",
                vec![rename_table("Parents \"x\""), retype("v", "BLOB")],
            ),
            (
                "items",
                vec![
                    retype("raw", "TEXT"),
                    rename_table("goods"),
                    add_index("goods_n", &["note"], false),
                ],
            ),
            (
                "selfref",
                vec![
                    rename_table("tree"),
                    alter(
                        "v",
                        ColumnPatch {
                            default: Some(expr("'leaf'")),
                            ..ColumnPatch::default()
                        },
                    ),
                ],
            ),
        ] {
            assert_eq!(oracle(table, &ops), Outcome::Rebuild, "{table} {ops:?}");
        }
        // Children follow the rename.
        let c = open(FAMILY);
        c.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        let plan = plan_on(
            &c,
            "main",
            "parent",
            &[rename_table("p2"), retype("v", "BLOB")],
        )
        .unwrap();
        execute(&c, "main", &plan).unwrap();
        let child: String = c
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'child'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            child.contains("REFERENCES \"p2\" (id)") && child.contains("REFERENCES \"p2\" (k)"),
            "{child}"
        );
        let e = c
            .execute("INSERT INTO child (cid, pid) VALUES (9, 99)", [])
            .unwrap_err();
        assert!(e.to_string().contains("FOREIGN KEY"), "{e}");
    }

    // ---- Refusals -----------------------------------------------------------------------

    /// A one-off case (scripts are leaked: tests only).
    fn adhoc(script: &str, schema: &'static str, table: &str) -> Case {
        Case {
            script: Box::leak(script.to_string().into_boxed_str()),
            schema,
            table: Box::leak(table.to_string().into_boxed_str()),
            foreign_keys: true,
            fires: &[],
        }
    }

    #[test]
    fn unique_and_foreign_key_columns_are_dropped_by_a_rebuild() {
        let u = adhoc(
            "CREATE TABLE p (id INTEGER PRIMARY KEY);
             CREATE TABLE u (a TEXT, b TEXT UNIQUE, c INTEGER REFERENCES p (id), d TEXT);
             INSERT INTO p VALUES (1);
             INSERT INTO u VALUES ('x', 'y', 1, 'z'), ('x2', NULL, NULL, NULL);",
            "main",
            "u",
        );
        for column in ["b", "c"] {
            assert!(
                plan_case(&u, &[drop_column(column)]).unwrap().rebuild,
                "{column}"
            );
            assert_eq!(
                check(&u, &[drop_column(column)]),
                Outcome::Rebuild,
                "{column}"
            );
        }
        assert_eq!(check(&u, &[drop_column("d")]), Outcome::Direct);
    }

    #[test]
    fn table_refusals() {
        let c = open(ITEMS);
        let info = info_of(&c, "main", "items");
        let ctx = context_of(&c, "main", "items");
        let ops = [retype("note", "INTEGER")];
        let message =
            |info: &TableInfo, ctx: &SqliteContext| plan(info, ctx, &ops).unwrap_err().message;
        assert_eq!(
            plan(&info, &ctx, &[]).unwrap_err().message,
            "nothing to change"
        );
        assert_eq!(
            message(
                &info,
                &SqliteContext {
                    virtual_table: true,
                    ..ctx.clone()
                }
            ),
            "\"items\" is a virtual table: its structure cannot be edited"
        );
        assert_eq!(
            message(
                &info,
                &SqliteContext {
                    table_type: "virtual".into(),
                    ..ctx.clone()
                }
            ),
            "\"items\" is a virtual table: its structure cannot be edited"
        );
        assert_eq!(
            message(
                &info,
                &SqliteContext {
                    table_type: "shadow".into(),
                    ..ctx.clone()
                }
            ),
            "\"items\" holds the data of a virtual table: its structure cannot be edited"
        );
        for unknown in ["", "view", "TABLE"] {
            assert_eq!(
                message(
                    &info,
                    &SqliteContext {
                        table_type: unknown.into(),
                        ..ctx.clone()
                    }
                ),
                "the type of \"items\" is unknown: reload the table"
            );
        }
        assert_eq!(
            message(&info, &SqliteContext::default()),
            "the type of \"items\" is unknown: reload the table"
        );
        assert_eq!(
            message(
                &info,
                &SqliteContext {
                    schema: String::new(),
                    ..ctx.clone()
                }
            ),
            "the schema of \"items\" is unknown: reload the table"
        );
        assert_eq!(
            message(
                &info,
                &SqliteContext {
                    schema: "aux".into(),
                    ..ctx.clone()
                }
            ),
            "the schema of \"items\" is unknown: reload the table"
        );
        let internal = TableInfo {
            object: ObjectRef {
                schema: Some("main".into()),
                name: "SQLite_stat1".into(),
            },
            ..info.clone()
        };
        assert_eq!(
            message(&internal, &ctx),
            "\"SQLite_stat1\" is an internal table of SQLite: its structure cannot be edited"
        );
        let nul = TableInfo {
            object: ObjectRef {
                schema: Some("main".into()),
                name: "a\0b".into(),
            },
            ..info.clone()
        };
        assert_eq!(
            message(&nul, &ctx),
            "the name \"a\\u{0}b\" contains a NUL character"
        );
        // A definition the reader refuses (or that disagrees with the table) refuses every
        // change that needs it, never guessed from TableInfo; the others still go.
        for create in [
            "CREATE TABLE items (id INTEGER PRIMARY KEY",
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE VIRTUAL TABLE items USING fts5(name)",
        ] {
            let bad = SqliteContext {
                create_sql: create.into(),
                ..ctx.clone()
            };
            let m = message(&info, &bad);
            assert!(
                m.starts_with("change 0: cannot read this CREATE TABLE: "),
                "{m}"
            );
            assert!(
                plan(
                    &info,
                    &bad,
                    &[drop_column("note"), drop_index("items_partial")]
                )
                .is_err()
            );
            let plan = plan(
                &info,
                &bad,
                &[
                    rename_table("goods"),
                    rename("price", "p"),
                    add_index("i2", &["qty"], false),
                ],
            )
            .unwrap();
            assert!(!plan.rebuild);
        }
        // The explicit indexes in ctx and in TableInfo disagree: read again.
        let mut stale = ctx.clone();
        stale.dependents.retain(|d| d.name != "items_name");
        assert_eq!(
            message(&info, &stale),
            "the indexes of the table changed while they were read: reload the table"
        );
    }

    #[test]
    fn change_refusals_name_the_change_and_the_object() {
        let items = case("items");
        let family = |t: &str| case(t);
        for (case, ops, message) in [
            (
                family("parent"),
                vec![drop_column("k")],
                "change 0: column \"k\" cannot be dropped: a foreign key of table \"child\" references it",
            ),
            (
                family("parent"),
                vec![
                    add("x", "TEXT", true, ColumnDefault::None),
                    rename("k", "key"),
                ],
                "change 1: column \"k\" cannot be renamed: a foreign key of table \"child\" references it",
            ),
            (
                items,
                vec![drop_column("qty")],
                "change 0: column \"qty\" is used by a table constraint or by another column's CHECK, generated expression or foreign key",
            ),
            (
                items,
                vec![drop_column("name")],
                "change 0: column \"name\" is used by a table constraint or by another column's CHECK, generated expression or foreign key",
            ),
            (
                items,
                vec![drop_column("id")],
                "change 0: column \"id\" is part of the primary key",
            ),
            (
                items,
                vec![retype("id", "INT")],
                "change 0: column \"id\" is the primary key of a rowid table: a type change to or from INTEGER changes whether it is the rowid",
            ),
            (
                family("child"),
                vec![retype("cid", "TEXT")],
                "change 0: column \"cid\" is the primary key of a rowid table: a type change to or from INTEGER changes whether it is the rowid",
            ),
            (
                family("st"),
                vec![retype("t", "VARCHAR(5)")],
                "change 0: a STRICT table only takes the types INT, INTEGER, REAL, TEXT, BLOB and ANY",
            ),
            (
                family("st"),
                vec![add("x", "BOOLEAN", true, ColumnDefault::None)],
                "change 0: a STRICT table only takes the types INT, INTEGER, REAL, TEXT, BLOB and ANY",
            ),
            (
                items,
                vec![retype("note", "TEXT")],
                "change 0: column \"note\" already is as this change sets it",
            ),
            (
                items,
                vec![add_index("items_view", &["qty"], false)],
                "change 0: the schema already has an object named \"items_view\"",
            ),
            (
                items,
                vec![add_index("LOG", &["qty"], false)],
                "change 0: the schema already has an object named \"LOG\"",
            ),
            (
                items,
                vec![add_index("sqlite_x", &["qty"], false)],
                "change 0: \"sqlite_x\" is reserved for SQLite's own objects",
            ),
            (
                items,
                vec![rename_table("Orders")],
                "change 0: the schema already has an object named \"Orders\"",
            ),
            (
                items,
                vec![rename_table("ITEMS")],
                "change 0: SQLite does not rename a table to a name that differs only in letter case",
            ),
            (
                items,
                vec![rename_table("sqlite_items")],
                "change 0: \"sqlite_items\" is reserved for SQLite's own objects",
            ),
            (
                items,
                vec![add_index("goods", &["qty"], false), rename_table("goods")],
                "change 0: another change of this commit uses the name \"goods\"",
            ),
            // Two changes of one column: validation refuses the second.
            (
                items,
                vec![
                    retype("raw", "TEXT"),
                    alter(
                        "raw",
                        ColumnPatch {
                            nullable: Some(false),
                            ..ColumnPatch::default()
                        },
                    ),
                ],
                "change 1: column \"raw\" is already changed by change 0",
            ),
        ] {
            assert_eq!(refusal(case, &ops), message, "{ops:?}");
        }
        // A view or trigger naming a dropped column, or reading the columns by position.
        let deps = adhoc(
            "CREATE TABLE t (a INTEGER, b TEXT, c TEXT);
             CREATE TABLE other (x, y);
             CREATE VIEW v_b AS SELECT b FROM t;
             CREATE VIEW v_list (p, q, r) AS SELECT * FROM t;
             CREATE TRIGGER tr_c AFTER UPDATE OF c ON t BEGIN SELECT 1; END;
             CREATE TRIGGER tr_pos AFTER INSERT ON other BEGIN INSERT INTO t VALUES (new.x, new.y, NULL); END;",
            "main",
            "t",
        );
        assert_eq!(
            refusal(&deps, &[drop_column("b")]),
            "change 0: column \"b\" is used by view \"v_b\": drop or change it first"
        );
        assert_eq!(
            refusal(&deps, &[drop_column("c")]),
            "change 0: column \"c\" is used by trigger \"tr_c\": drop or change it first"
        );
        assert_eq!(
            refusal(
                &deps,
                &[
                    retype("c", "INT"),
                    add("d", "TEXT", true, ColumnDefault::None)
                ]
            ),
            "change 1: view \"v_list\" reads the table's columns with *: adding or dropping a column would break it; drop or rewrite it first"
        );
        let positional = adhoc(
            "CREATE TABLE t (a INTEGER, b TEXT);
             CREATE TABLE other (x);
             CREATE VIEW plain_star AS SELECT * FROM t WHERE EXISTS (SELECT * FROM other);
             CREATE TRIGGER tr_pos AFTER INSERT ON other BEGIN REPLACE INTO t VALUES (new.x, NULL); END;",
            "main",
            "t",
        );
        assert_eq!(
            refusal(&positional, &[add("d", "TEXT", true, ColumnDefault::None)]),
            "change 0: trigger \"tr_pos\" inserts into the table without a column list: adding or dropping a column would break it; drop or rewrite it first"
        );
        // Without the trigger, a plain `SELECT *` view (no column list) follows the table.
        let plain = adhoc(
            "CREATE TABLE t (a INTEGER, b TEXT);
             CREATE TABLE other (x);
             CREATE VIEW plain_star AS SELECT * FROM t WHERE EXISTS (SELECT * FROM other);
             CREATE TRIGGER tr_listed AFTER INSERT ON other BEGIN INSERT INTO t (a) VALUES (new.x); END;
             INSERT INTO t VALUES (1, 'x');",
            "main",
            "t",
        );
        assert_eq!(
            check(&plain, &[add("d", "TEXT", true, ColumnDefault::None)]),
            Outcome::Direct
        );
        assert_eq!(
            check(&plain, &[add("d", "TEXT", false, ColumnDefault::None)]),
            Outcome::FailedOnData
        );
        assert_eq!(
            check(&plain, &[drop_column("b"), retype("a", "TEXT")]),
            Outcome::Rebuild
        );
        for star in [
            "CREATE VIEW s AS SELECT a FROM t UNION SELECT * FROM t",
            "CREATE VIEW s AS SELECT x.* FROM (SELECT * FROM t) AS x",
            "CREATE TRIGGER s AFTER DELETE ON t BEGIN INSERT INTO log SELECT * FROM t; END",
        ] {
            let c = adhoc(
                &format!("CREATE TABLE t (a, b); CREATE TABLE log (a, b); {star};"),
                "main",
                "t",
            );
            let m = refusal(&c, &[add("d", "TEXT", true, ColumnDefault::None)]);
            assert!(m.ends_with("reads the table's columns with *: adding or dropping a column would break it; drop or rewrite it first"), "{star}: {m}");
            // Type changes keep the column set: no refusal for that.
            assert!(plan_case(&c, &[retype("a", "TEXT")]).is_ok(), "{star}");
        }
        // Names in messages are quoted, escaped and cut.
        let long = "x".repeat(5000);
        let m = refusal(
            case("items"),
            &[add_index(&format!("sqlite_{long}"), &["qty"], false)],
        );
        assert!(m.chars().count() < 120, "{m}");
        let m = refusal(
            case("we\"ird; --\n名前 😀"),
            &[rename_table("WE\"IRD; --\n名前 😀")],
        );
        assert_eq!(
            m,
            "change 0: table name contains the control or format character U+000A"
        );
    }

    // ---- Names --------------------------------------------------------------------------

    #[test]
    fn names_are_quoted_everywhere() {
        let weird = case("we\"ird; --\n名前 😀");
        let t = "\"main\".\"we\"\"ird; --\n名前 😀\"";
        let plan = plan_case(weird, &[retype("x--y", "INTEGER")]).unwrap();
        assert!(plan.statements.contains(&format!(
            "INSERT OR ABORT INTO \"main\".\"we\"\"ird; --\n名前 😀__tablemax_new\" (\"sel\"\"ect\", \"it's\", \"a;b\", \"x--y\", \"order\", \"br acket\", \"sqlite_col\", rowid) SELECT \"sel\"\"ect\", \"it's\", \"a;b\", \"x--y\", \"order\", \"br acket\", \"sqlite_col\", rowid FROM {t}"
        )), "{:#?}", plan.statements);
        assert!(
            plan.statements
                .contains(&"DROP VIEW \"main\".\"v'w\"".to_string())
        );
        assert!(
            plan.statements
                .contains(&"DROP TRIGGER \"main\".\"t;r\"".to_string())
        );
        for ops in [
            vec![retype("x--y", "INTEGER")],
            vec![
                rename("order", "or\"der;--"),
                add("名前😀 \"q\"", "TEXT", true, expr("'it''s'")),
            ],
            vec![
                drop_column("x--y"),
                add_index("i'x \"y\"", &["a;b", "br acket"], true),
            ],
            vec![
                rename_table("t'2;\" --"),
                alter(
                    "a;b",
                    ColumnPatch {
                        default: Some(expr("1")),
                        ..ColumnPatch::default()
                    },
                ),
            ],
            vec![retype("sqlite_col", "TEXT"), rename_table("SELECT")],
            vec![
                drop_index("idx \"q\""),
                drop_column("x--y"),
                retype("order", "BLOB"),
            ],
        ] {
            assert!(
                matches!(check(weird, &ops), Outcome::Rebuild | Outcome::Direct),
                "{ops:?}"
            );
        }
        // Validation refuses a NUL, controls and padding in new names before anything.
        for bad in ["a\0b", "a\nb", " a", "a\u{202e}b"] {
            assert!(
                plan_case(
                    case("items"),
                    &[add(bad, "TEXT", true, ColumnDefault::None)]
                )
                .is_err(),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn dependents_are_recreated_in_their_schema_without_rewriting() {
        let sql = "CREATE  UNIQUE INDEX \"i\"\"x\" ON t (a) WHERE a > 0";
        assert_eq!(
            recreate(sql, DependentKind::Index, "i\"x", "aux").unwrap(),
            "CREATE  UNIQUE INDEX \"aux\".\"i\"\"x\" ON t (a) WHERE a > 0"
        );
        assert_eq!(
            recreate(
                "CREATE TRIGGER IF NOT EXISTS main.[tr] AFTER INSERT ON t BEGIN SELECT 1; END",
                DependentKind::Trigger,
                "tr",
                "x\"y"
            )
            .unwrap(),
            "CREATE TRIGGER IF NOT EXISTS \"x\"\"y\".[tr] AFTER INSERT ON t BEGIN SELECT 1; END"
        );
        assert_eq!(
            recreate(
                "CREATE VIEW/* c */'v'(a)AS SELECT 1",
                DependentKind::View,
                "v",
                "main"
            )
            .unwrap(),
            "CREATE VIEW/* c */\"main\".'v'(a)AS SELECT 1"
        );
        for (sql, kind, name) in [
            ("CREATE VIEW v AS SELECT 1", DependentKind::View, "w"),
            ("CREATE TEMP VIEW v AS SELECT 1", DependentKind::View, "v"),
            (
                "CREATE TRIGGER v AFTER INSERT ON t BEGIN SELECT 1; END",
                DependentKind::View,
                "v",
            ),
            ("SELECT 1", DependentKind::View, "v"),
        ] {
            let e = recreate(sql, kind, name, "main").unwrap_err();
            assert!(e.message.contains("cannot be read"), "{sql}: {}", e.message);
        }
        assert!(
            recreate(
                "CREATE TEMP VIEW v AS SELECT 1",
                DependentKind::View,
                "v",
                "temp"
            )
            .is_ok()
        );
    }

    // ---- The execution protocol ---------------------------------------------------------

    #[test]
    fn prepare_takes_one_statement() {
        // The protocol runs each statement through `prepare`, which refuses a second one.
        let c = open("CREATE TABLE t (a)");
        assert!(c.prepare("SELECT 1; DROP TABLE t").is_err());
        assert!(
            run_one(&c, "SELECT 1").is_err(),
            "a statement returning rows fails"
        );
        // `PRAGMA foreign_keys` inside a transaction changes nothing: why the protocol
        // sets it before BEGIN.
        c.execute_batch("PRAGMA foreign_keys = ON; BEGIN; PRAGMA foreign_keys = OFF")
            .unwrap();
        assert_eq!(pragma(&c, "foreign_keys"), 1);
        c.execute_batch("ROLLBACK").unwrap();
    }

    #[test]
    fn foreign_keys_must_be_off_before_begin() {
        // Run inside the transaction with foreign keys on, the rebuild's DROP TABLE
        // cascades: the protocol is what keeps the rows.
        let c = open(FAMILY);
        c.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        let plan = plan_on(&c, "main", "selfref", &[retype("v", "BLOB")]).unwrap();
        c.execute_batch("BEGIN").unwrap();
        for s in &plan.statements {
            run_one(&c, s).unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
        let kept: i64 = c
            .query_row("SELECT count(*) FROM selfref", [], |r| r.get(0))
            .unwrap();
        assert!(kept < 3, "the naive order should have lost rows ({kept})");
        // With the protocol: all rows, and the children of the parent too.
        assert_eq!(oracle("selfref", &[retype("v", "BLOB")]), Outcome::Rebuild);
        assert_eq!(oracle("parent", &[retype("v", "BLOB")]), Outcome::Rebuild);
    }

    #[test]
    fn legacy_alter_table_must_be_off() {
        // With legacy_alter_table on, a table rename leaves the children on the old name.
        let c = open(FAMILY);
        c.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = ON")
            .unwrap();
        let plan = plan_on(
            &c,
            "main",
            "parent",
            &[rename_table("p2"), retype("v", "BLOB")],
        )
        .unwrap();
        c.execute_batch("BEGIN").unwrap();
        for s in &plan.statements {
            run_one(&c, s).unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
        let child: String = c
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'child'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!child.contains("p2"), "{child}");
        // The protocol turns it off, then back on.
        let c = open(FAMILY);
        c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA legacy_alter_table = ON")
            .unwrap();
        let plan = plan_on(
            &c,
            "main",
            "parent",
            &[rename_table("p2"), retype("v", "BLOB")],
        )
        .unwrap();
        execute(&c, "main", &plan).unwrap();
        let child: String = c
            .query_row(
                "SELECT sql FROM sqlite_schema WHERE name = 'child'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(child.contains("\"p2\""), "{child}");
        assert_eq!(pragma(&c, "legacy_alter_table"), 1);
        assert_eq!(pragma(&c, "foreign_keys"), 1);
    }

    #[test]
    fn foreign_key_violation_rolls_back_and_restores_the_pragmas() {
        // An orphan inserted while foreign keys were off: the rebuild of the child fails
        // the check, everything is rolled back, both pragmas come back.
        let c = open(FAMILY);
        c.execute_batch("PRAGMA foreign_keys = OFF; INSERT INTO child VALUES (9, 99, NULL, 'orphan'); PRAGMA foreign_keys = ON")
            .unwrap();
        let before = snap(&c, "main", "child");
        let plan = plan_on(&c, "main", "child", &[retype("w", "BLOB")]).unwrap();
        let e = execute(&c, "main", &plan).unwrap_err();
        assert!(
            e.starts_with("FOREIGN KEY check failed: child rowid Some(9) -> parent"),
            "{e}"
        );
        assert!(same_state(&before, &snap(&c, "main", "child")));
        assert_eq!(pragma(&c, "foreign_keys"), 1);
        // A key that no longer matches after a type change ('01' becomes 1): same.
        let c = open(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE p (k TEXT PRIMARY KEY);
             CREATE TABLE c (x TEXT REFERENCES p (k));
             INSERT INTO p VALUES ('01');
             INSERT INTO c VALUES ('01');",
        );
        let before = snap(&c, "main", "c");
        let plan = plan_on(&c, "main", "c", &[retype("x", "INTEGER")]).unwrap();
        let e = execute(&c, "main", &plan).unwrap_err();
        assert!(
            e.starts_with("FOREIGN KEY check failed: c rowid Some(1) -> p"),
            "{e}"
        );
        assert!(same_state(&before, &snap(&c, "main", "c")));
        // A failed statement in the middle: rolled back, pragmas restored.
        let c = open(ITEMS);
        c.execute_batch("PRAGMA foreign_keys = ON; PRAGMA legacy_alter_table = ON")
            .unwrap();
        let before = snap(&c, "main", "items");
        let plan = plan_on(
            &c,
            "main",
            "items",
            &[alter(
                "price",
                ColumnPatch {
                    nullable: Some(false),
                    ..ColumnPatch::default()
                },
            )],
        )
        .unwrap();
        let e = execute(&c, "main", &plan).unwrap_err();
        assert!(e.contains("NOT NULL constraint failed"), "{e}");
        assert!(same_state(&before, &snap(&c, "main", "items")));
        assert_eq!(
            (pragma(&c, "foreign_keys"), pragma(&c, "legacy_alter_table")),
            (1, 1)
        );
    }

    #[test]
    fn plans_are_deterministic_and_ignore_the_order_of_independent_changes() {
        let items = case("items");
        let a = [
            drop_column("raw"),
            retype("note", "INTEGER"),
            drop_index("items_partial"),
            alter(
                "price",
                ColumnPatch {
                    default: Some(expr("0")),
                    ..ColumnPatch::default()
                },
            ),
        ];
        let b = [
            alter(
                "price",
                ColumnPatch {
                    default: Some(expr("0")),
                    ..ColumnPatch::default()
                },
            ),
            drop_index("items_partial"),
            retype("note", "INTEGER"),
            drop_column("raw"),
        ];
        let pa = plan_case(items, &a).unwrap();
        assert_eq!(pa, plan_case(items, &a).unwrap());
        assert_eq!(pa.statements, plan_case(items, &b).unwrap().statements);
        let d1 = [
            drop_index("items_expr"),
            drop_index("items_partial"),
            drop_column("note"),
        ];
        let d2 = [
            drop_column("note"),
            drop_index("items_partial"),
            drop_index("items_expr"),
        ];
        assert_eq!(
            plan_case(items, &d1).unwrap(),
            plan_case(items, &d2).unwrap()
        );
        assert_eq!(oracle("items", &d2), Outcome::Direct);
    }

    /// `info_of` (the tests' copy of the driver's reader) reads what the driver reads.
    #[tokio::test]
    async fn reader_agrees_with_the_driver() {
        let dir = tempfile::tempdir().unwrap();
        for (k, case) in CASES.iter().filter(|c| c.schema == "main").enumerate() {
            let path = dir.path().join(format!("case{k}.db"));
            {
                let c = Connection::open(&path).unwrap();
                c.execute_batch(case.script).unwrap();
            }
            let session = crate::driver::sqlite::connect_sqlite(&path).await.unwrap();
            let object = ObjectRef {
                schema: Some("main".into()),
                name: case.table.into(),
            };
            let real = session.table_info(&object).await.unwrap();
            let c = Connection::open(&path).unwrap();
            let mine = info_of(&c, "main", case.table);
            assert_eq!(real.object, mine.object, "{}", case.table);
            assert_eq!(real.kind, mine.kind);
            assert_eq!(real.primary_key, mine.primary_key, "{}", case.table);
            assert_eq!(real.has_rowid, mine.has_rowid, "{}", case.table);
            let cols = |i: &TableInfo| {
                i.columns
                    .iter()
                    .map(|c| (c.name.clone(), c.generated))
                    .collect::<Vec<_>>()
            };
            assert_eq!(cols(&real), cols(&mine), "{}", case.table);
            // The owners (a foreign key that needs the index, issue #668) are the driver's
            // own read, tested in `tests/sqlite_driver.rs`; this reader leaves them out.
            let mut real_indexes = real.indexes.clone();
            real_indexes.iter_mut().for_each(|i| i.owner = None);
            assert_eq!(real_indexes, mine.indexes, "{}", case.table);
            session.close().await.unwrap();
        }
    }

    // ---- Generated commits ----------------------------------------------------------------

    /// splitmix64: a failure replays from its seed.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.next() % 100 < percent
        }

        fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
            &items[self.below(items.len())]
        }
    }

    const TYPES: &[&str] = &[
        "INTEGER",
        "INT",
        "TEXT",
        "REAL",
        "BLOB",
        "ANY",
        "NUMERIC",
        "VARCHAR(10)",
        "DOUBLE PRECISION",
        "BOOLEAN",
        "DATETIME",
        "integer",
        "text",
    ];

    const DEFAULTS: &[Option<&str>] = &[
        None,
        Some("NULL"),
        Some("0"),
        Some("-1"),
        Some("'x'"),
        Some("'007'"),
        Some("X'00'"),
        Some("1.5"),
        Some("TRUE"),
        Some("CURRENT_TIMESTAMP"),
        Some("(1 + 2)"),
        Some("datetime('now')"),
        Some("abs(-3)"),
    ];

    const NEW_NAMES: &[&str] = &[
        "n1",
        "New Col",
        "q\"uote",
        "it''s",
        "se;mi",
        "dash--dash",
        "名前😀",
        "select",
        "oid",
        "_rowid_",
        "rowid",
        "sqlite_x",
        "x",
    ];

    const TABLE_NAMES: &[&str] = &["renamed", "Re \"named\"; --", "log", "sqlite_t", "表"];

    fn random_default(rng: &mut Rng) -> ColumnDefault {
        match rng.pick(DEFAULTS) {
            None => ColumnDefault::None,
            Some("NULL") if rng.chance(50) => ColumnDefault::Null,
            Some(e) => expr(e),
        }
    }

    /// One to three random changes on the table of `info`.
    fn random_ops(rng: &mut Rng, info: &TableInfo, direct_only: bool) -> Vec<AlterOp> {
        let columns: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
        let explicit: Vec<&str> = info
            .indexes
            .iter()
            .filter(|x| x.definition.is_some())
            .map(|x| x.name.as_str())
            .collect();
        let n = 1 + rng.below(3);
        let mut ops = Vec::new();
        for _ in 0..n {
            let roll = rng.below(100);
            let op = match roll {
                0..=24 => {
                    let default = if direct_only {
                        expr(rng.pick(&["0", "'x'", "-1", "X'00'", "1.5", "TRUE"]))
                    } else {
                        random_default(rng)
                    };
                    let nullable = direct_only || rng.chance(60);
                    add(rng.pick(NEW_NAMES), rng.pick(TYPES), nullable, default)
                }
                25..=39 => drop_column(rng.pick(&columns)),
                40..=64 if !direct_only => {
                    let mut patch = ColumnPatch::default();
                    while patch == ColumnPatch::default() {
                        if rng.chance(50) {
                            patch.type_name = Some(rng.pick(TYPES).to_string());
                        }
                        if rng.chance(35) {
                            patch.nullable = Some(rng.chance(50));
                        }
                        if rng.chance(35) {
                            patch.default = Some(random_default(rng));
                        }
                    }
                    alter(rng.pick(&columns), patch)
                }
                40..=72 => rename(rng.pick(&columns), rng.pick(NEW_NAMES)),
                73..=86 => {
                    let mut cols = vec![*rng.pick(&columns)];
                    if rng.chance(40) {
                        cols.push(rng.pick(&columns));
                    }
                    let name = if rng.chance(15) {
                        "log".to_string()
                    } else {
                        format!("ix{}", rng.below(1000))
                    };
                    add_index(&name, &cols, rng.chance(30))
                }
                87..=93 if !explicit.is_empty() => drop_index(rng.pick(&explicit)),
                _ => rename_table(rng.pick(TABLE_NAMES)),
            };
            ops.push(op);
        }
        ops
    }

    fn run_generated(
        seed: u64,
        rounds: usize,
        direct_only: bool,
    ) -> std::collections::BTreeMap<(String, Outcome), usize> {
        let mut rng = Rng(seed);
        let mut seen = std::collections::BTreeMap::new();
        for round in 0..rounds {
            let case = &CASES[round % CASES.len()];
            let c = open(case.script);
            let info = info_of(&c, case.schema, case.table);
            let ops = random_ops(&mut rng, &info, direct_only);
            let outcome =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(case, &ops)))
                    .unwrap_or_else(|_| {
                        panic!(
                            "seed {seed}, round {round}, table {:?}: {ops:?}",
                            case.table
                        )
                    });
            *seen
                .entry((case.table.escape_debug().to_string(), outcome))
                .or_default() += 1;
        }
        seen
    }

    fn totals(
        seen: &std::collections::BTreeMap<(String, Outcome), usize>,
    ) -> std::collections::BTreeMap<Outcome, usize> {
        let mut out = std::collections::BTreeMap::new();
        for ((_, o), n) in seen {
            *out.entry(*o).or_default() += n;
        }
        out
    }

    /// Random commits on every table of the corpus, through the oracle: every plan that
    /// runs keeps every row, rowid, value and type and every dependent; every plan that
    /// fails (only on the data) changes nothing.
    #[test]
    fn generated_commits_match_the_oracle() {
        let mut all = std::collections::BTreeMap::new();
        for seed in [1, 2, 3, 4] {
            for (k, n) in run_generated(seed, 150, false) {
                *all.entry(k).or_insert(0) += n;
            }
        }
        let t = totals(&all);
        eprintln!("generated commits: {t:?}\nper table: {all:?}");
        assert!(
            t.get(&Outcome::Rebuild).copied().unwrap_or(0) >= 60,
            "{t:?}"
        );
        assert!(t.get(&Outcome::Direct).copied().unwrap_or(0) >= 30, "{t:?}");
        assert!(
            t.get(&Outcome::FailedOnData).copied().unwrap_or(0) >= 5,
            "{t:?}"
        );
    }

    /// Changes SQLite's ALTER can make (literal defaults, renames, plain drops, indexes):
    /// no direct plan may fail (`check` only lets a UNIQUE index fail on duplicates).
    #[test]
    fn direct_plans_never_fail() {
        let mut all = std::collections::BTreeMap::new();
        for seed in [11, 12, 13] {
            for (k, n) in run_generated(seed, 150, true) {
                *all.entry(k).or_insert(0) += n;
            }
        }
        let t = totals(&all);
        eprintln!("direct commits: {t:?}");
        assert!(
            t.get(&Outcome::Direct).copied().unwrap_or(0) >= 150,
            "{t:?}"
        );
    }

    #[test]
    fn the_copy_never_drops_or_replaces_a_row() {
        // The table's own ON CONFLICT REPLACE / IGNORE would lose a row when a type change
        // makes '1' and '01' equal: OR ABORT makes the commit fail instead.
        for script in [
            "CREATE TABLE u (a TEXT UNIQUE ON CONFLICT REPLACE, b TEXT); INSERT INTO u VALUES ('1', 'x'), ('01', 'y');",
            "CREATE TABLE u (a TEXT PRIMARY KEY ON CONFLICT IGNORE, b TEXT) WITHOUT ROWID; INSERT INTO u VALUES ('1', 'x'), ('01', 'y');",
        ] {
            let u = adhoc(script, "main", "u");
            let ops = [retype("a", "INTEGER")];
            assert!(plan_case(&u, &ops).unwrap().rebuild, "{script}");
            assert_eq!(check(&u, &ops), Outcome::FailedOnData, "{script}");
        }
    }

    #[test]
    fn dependents_are_found_through_chains_of_views() {
        // A chain of 2,000 views on the table, a trigger at its end, and unrelated views:
        // the chain is dropped and recreated in order, the others are left alone, and the
        // closure stays linear in the number of objects.
        let mut script = String::from(
            "CREATE TABLE t (a INTEGER, b TEXT); CREATE TABLE other (x); CREATE TABLE log (x);
             CREATE VIEW v0 AS SELECT a, b FROM t;",
        );
        // SQLite (3.54) bounds how deep views may nest when one is read: a chain of 50,
        // then views on its links.
        for k in 1..2000 {
            let base = if k < 50 { k - 1 } else { k % 50 };
            script.push_str(&format!("CREATE VIEW v{k} AS SELECT a, b FROM v{base};"));
            script.push_str(&format!("CREATE VIEW u{k} AS SELECT x FROM other;"));
        }
        script.push_str(
            "CREATE TRIGGER at_end INSTEAD OF INSERT ON v1999 BEGIN INSERT INTO log VALUES (new.a); END;
             INSERT INTO t VALUES (1, 'x');",
        );
        let c = open(&script);
        let ctx = DdlContext {
            info: info_of(&c, "main", "t"),
            dialect: DialectContext::Sqlite(context_of(&c, "main", "t")),
        };
        let started = std::time::Instant::now();
        let plan = ddl::plan(&ctx, &[retype("b", "BLOB")]).unwrap();
        let took = started.elapsed();
        eprintln!("plan with 4,000 views in the schema: {took:?}");
        let drops = plan
            .statements
            .iter()
            .filter(|s| s.starts_with("DROP VIEW"))
            .count();
        assert_eq!(drops, 2000);
        assert!(
            plan.statements
                .iter()
                .any(|s| s == "DROP TRIGGER \"main\".\"at_end\"")
        );
        assert!(!plan.statements.iter().any(|s| s.contains("\"u1\"")));
        assert!(took.as_secs() < 10, "{took:?}");
        execute(&c, "main", &plan).unwrap();
        let n: i64 = c
            .query_row("SELECT count(*) FROM v1999", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
        c.execute("INSERT INTO v1999 (a) VALUES (5)", []).unwrap();
        let logged: i64 = c
            .query_row("SELECT count(*) FROM log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(
            logged, 1,
            "the INSTEAD OF trigger, recreated after its view, fires"
        );
    }
}
