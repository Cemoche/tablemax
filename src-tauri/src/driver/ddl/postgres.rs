//! PostgreSQL ALTER generation (spec §4). The plan holds only DDL: `apply_ddl`
//! (`driver/postgres.rs`) runs it in one transaction, after `LOCK TABLE … IN <mode> MODE`
//! ([`lock_of`]: the weakest mode that covers every statement) under `lock_timeout`
//! ([`super::ddl_lock_timeout_secs`]), and nothing in it refuses a transaction block (no
//! `CONCURRENTLY`). The notes say what may read or rewrite the whole table
//! (`DdlNote::TableRewrite`) and who waits meanwhile (`DdlNote::TableLocked`). Statements
//! come in a fixed order, whatever the order of the changes:
//!
//! 1. dropped indexes: `DROP INDEX "s"."i"`, or `ALTER TABLE … DROP CONSTRAINT "c"` (never
//!    `CASCADE`) for the index of a UNIQUE or EXCLUDE constraint `c` of the table
//!    (`IndexInfo::owner`, and listed in `PgContext::constraint_indexes`), with a
//!    `ConstraintDropped` note; the index of a primary key, one a foreign key or a parent
//!    index needs, or one the two reads disagree on is refused (`Invalid`, issue #639);
//! 2. dropped columns, in one `ALTER TABLE`, without `CASCADE` (a dependent view makes the
//!    commit fail with the server's message);
//! 3. one `ALTER TABLE … RENAME COLUMN` per renamed column (PostgreSQL combines a rename
//!    with no other action);
//! 4. one `ALTER TABLE` holding, under the new names and in table order, the type changes
//!    (never with `USING`, spec D7: the server's assignment cast refuses a value that does
//!    not fit instead of truncating it), nullability and default changes, then the added
//!    columns in the order they were added. A type change alone is `TYPE` alone: the server
//!    converts the current default with the same assignment cast as the values (and says so
//!    when it cannot). A type change that also sets or drops the default is `DROP DEFAULT`,
//!    `TYPE`, then the new default, as in the PostgreSQL documentation, so the old default
//!    is never cast. The current default is never written back: its text (`pg_get_expr`)
//!    depends on the settings of the session that read it;
//! 5. `COMMENT ON COLUMN` (`IS NULL` clears);
//! 6. `CREATE [UNIQUE] INDEX`, in the order they were added;
//! 7. the table rename, last.
//!
//! The changes arrive validated (`ddl::validate`, Task 2): the generator does not check them
//! again and never leaves one out, so a change that no longer applies fails on the server.
//! Identifiers go through `sql::quote_ident`, comments through `sql::quote_literal`; types
//! and defaults are the typed fragments, written byte for byte as `ddl::fragment` checked
//! them (never trimmed or rewritten: the check holds for that exact text only). Nothing
//! read from the server is written into a statement except identifiers, quoted.

use super::{
    AlterOp, ColumnDefault, ColumnPatch, DdlNote, DdlPlan, LockWaits, NewColumn, NewIndex,
    RewriteReason,
};
use crate::driver::meta::{IndexInfo, IndexOwnerKind, TableInfo};
use crate::driver::sql::{qualified, quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};

const PG: Dialect = Dialect::Postgres;

/// What the PostgreSQL generator needs beyond `TableInfo`, read by `Session::ddl_context`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgContext {
    /// Indexes owned by a primary key, unique or exclusion constraint of the table
    /// (`pg_constraint.conindid` with `contype` `p`, `u` or `x`): `DROP INDEX` refuses them,
    /// so [`statement_refusal`] refuses a `DROP INDEX` of one, and [`plan`] drops a UNIQUE
    /// or EXCLUDE one with its constraint.
    pub constraint_indexes: Vec<String>,
    /// How many partitions, at every level, the table has when it is partitioned (0 when it
    /// is not, or has none): its UNIQUE and EXCLUDE constraints have a copy on each, and
    /// `DROP CONSTRAINT` drops those with it (`ConstraintDropped::partitions`).
    pub partitions: u32,
    /// CHECK constraints of the table (`contype = 'c'`) with the columns each one uses
    /// (`conkey`): `DROP COLUMN` drops every one that uses the column, without `CASCADE`.
    pub checks: Vec<PgCheck>,
    /// Sequences owned by a column of the table through a serial default (`pg_depend`
    /// `deptype = 'a'`; an identity's sequence, `'i'`, follows its column's type).
    pub owned_sequences: Vec<PgOwnedSequence>,
    /// The tables that inherit from this one, at every level (inheritance children and
    /// partitions, `pg_inherits` followed down): the first [`CHILDREN_NAMED`], each
    /// `schema.name`, ordered by schema then name. `ALTER TABLE` without `ONLY` changes
    /// their columns too ([`DdlNote::ChildrenAffected`]).
    pub children: Vec<String>,
    /// How many such tables there are in all.
    pub children_count: u32,
}

/// How many descendant tables a `ChildrenAffected` note names; the rest are counted.
pub const CHILDREN_NAMED: usize = 20;

/// A CHECK constraint of the table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgCheck {
    pub name: String,
    /// The columns its expression uses, in `conkey` order.
    pub columns: Vec<String>,
}

/// A sequence a column owns (`serial`, `OWNED BY`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgOwnedSequence {
    pub column: String,
    /// The sequence's name (in its own schema, which is the table's for a serial).
    pub sequence: String,
    /// Its data type (`pg_sequence.seqtypid`): `integer` for `serial`.
    pub type_name: String,
}

/// The statements that apply `ops` (validated) to `info`, in the order of the module
/// documentation; one transaction, no rebuild. Notes what PostgreSQL changes without a
/// word: the indexes (`IndexesAffected`), foreign keys and CHECK constraints
/// (`ConstraintsAffected`) it drops along with a dropped column, and the sequence a serial
/// column keeps at its old type when the column's type changes (`SequenceTypeKept`), and the
/// descendant tables its column changes reach too (`ChildrenAffected`).
pub fn plan(info: &TableInfo, ctx: &PgContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    let mut dropped_indexes: Vec<&str> = Vec::new();
    let mut dropped_columns: Vec<&str> = Vec::new();
    let mut altered: Vec<(&str, &ColumnPatch)> = Vec::new();
    let mut added_columns: Vec<&NewColumn> = Vec::new();
    let mut added_indexes: Vec<&NewIndex> = Vec::new();
    let mut table_names: Vec<&str> = Vec::new();
    for op in ops {
        match op {
            AlterOp::DropIndex { name } => dropped_indexes.push(name.as_str()),
            AlterOp::DropColumn { name } => dropped_columns.push(name.as_str()),
            AlterOp::AlterColumn { name, patch } => altered.push((name.as_str(), patch)),
            AlterOp::AddColumn { column } => added_columns.push(column),
            AlterOp::AddIndex { index } => added_indexes.push(index),
            AlterOp::RenameTable { name } => table_names.push(name.as_str()),
        }
    }
    // Table order; the sorts are stable, so a name the table does not have (a change that
    // no longer applies) keeps its place after the others.
    let column_at = |name: &str| {
        info.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or(usize::MAX)
    };
    let index_at = |name: &str| {
        info.indexes
            .iter()
            .position(|i| i.name == name)
            .unwrap_or(usize::MAX)
    };
    dropped_indexes.sort_by_key(|name| index_at(name));
    dropped_columns.sort_by_key(|name| column_at(name));
    altered.sort_by_key(|(name, _)| column_at(name));

    let table = qualified(PG, &info.object);
    let mut statements = Vec::new();

    let mut constraint_drops: Vec<DdlNote> = Vec::new();
    for name in &dropped_indexes {
        // `ddl::validate` refused the others already; this holds even for a caller that
        // skips validation (the context and the table info are read together).
        let owner = info
            .indexes
            .iter()
            .find(|i| i.name == *name)
            .and_then(|i| i.owner.as_ref());
        let constraint_index = ctx.constraint_indexes.iter().any(|c| c == name);
        match owner {
            // The index of a UNIQUE or EXCLUDE constraint of the table: the constraint goes,
            // and its index with it (never CASCADE: a foreign key would be the owner).
            Some(o) if o.drops_with_constraint() && constraint_index => {
                statements.push(format!(
                    "ALTER TABLE {table} DROP CONSTRAINT {}",
                    quote_ident(PG, &o.name)
                ));
                constraint_drops.push(DdlNote::ConstraintDropped {
                    index: name.to_string(),
                    constraint: o.name.clone(),
                    exclusion: o.kind == IndexOwnerKind::Exclusion,
                    partitions: ctx.partitions,
                });
            }
            None if !constraint_index => {
                let index = ObjectRef {
                    schema: info.object.schema.clone(),
                    name: name.to_string(),
                };
                statements.push(format!("DROP INDEX {}", qualified(PG, &index)));
            }
            _ => {
                return Err(AppError::new(
                    ErrorKind::Invalid,
                    format!(
                        "index {} belongs to a constraint and cannot be dropped here",
                        super::shown(name)
                    ),
                ));
            }
        }
    }

    if !dropped_columns.is_empty() {
        let clauses: Vec<String> = dropped_columns
            .iter()
            .map(|name| format!("DROP COLUMN {}", quote_ident(PG, name)))
            .collect();
        statements.push(alter_table(&table, &clauses));
    }

    for (name, patch) in &altered {
        if let Some(new_name) = &patch.name {
            statements.push(format!(
                "ALTER TABLE {table} RENAME COLUMN {} TO {}",
                quote_ident(PG, name),
                quote_ident(PG, new_name)
            ));
        }
    }

    let mut clauses = Vec::new();
    for (name, patch) in &altered {
        let column = quote_ident(PG, final_name(name, patch));
        column_clauses(&column, patch, &mut clauses);
    }
    clauses.extend(
        added_columns
            .iter()
            .map(|column| format!("ADD COLUMN {}", column_definition(column))),
    );
    if !clauses.is_empty() {
        statements.push(alter_table(&table, &clauses));
    }

    for (name, patch) in &altered {
        if let Some(comment) = &patch.comment {
            statements.push(comment_on(&table, final_name(name, patch), comment));
        }
    }
    for column in &added_columns {
        if let Some(comment) = column.comment.as_deref().filter(|c| !c.is_empty()) {
            statements.push(comment_on(&table, &column.name, comment));
        }
    }

    for index in &added_indexes {
        let columns: Vec<String> = index.columns.iter().map(|c| quote_ident(PG, c)).collect();
        statements.push(format!(
            "CREATE {}INDEX {} ON {table} ({})",
            if index.unique { "UNIQUE " } else { "" },
            quote_ident(PG, &index.name),
            columns.join(", ")
        ));
    }

    let mut current = info.object.clone();
    for name in table_names {
        statements.push(format!(
            "ALTER TABLE {} RENAME TO {}",
            qualified(PG, &current),
            quote_ident(PG, name)
        ));
        current.name = name.to_string();
    }

    let affected: Vec<String> = info
        .indexes
        .iter()
        .filter(|index| !dropped_indexes.contains(&index.name.as_str()))
        .filter(|index| {
            dropped_columns
                .iter()
                .any(|column| index_uses_column(index, column))
        })
        .map(|index| index.name.clone())
        .collect();
    let mut notes = constraint_drops;
    if !affected.is_empty() {
        notes.push(DdlNote::IndexesAffected { names: affected });
    }
    let drops_one_of = |columns: &[String]| {
        dropped_columns
            .iter()
            .any(|dropped| columns.iter().any(|c| c == dropped))
    };
    let constraints: Vec<String> = info
        .foreign_keys
        .iter()
        .filter(|fk| drops_one_of(&fk.columns))
        .map(|fk| fk.name.clone())
        .chain(
            ctx.checks
                .iter()
                .filter(|check| drops_one_of(&check.columns))
                .map(|check| check.name.clone()),
        )
        .collect();
    if !constraints.is_empty() {
        notes.push(DdlNote::ConstraintsAffected { names: constraints });
    }
    let mut long = Vec::new();
    let columns_where = |pick: &dyn Fn(&ColumnPatch) -> bool| -> Vec<String> {
        altered
            .iter()
            .filter(|(_, patch)| pick(patch))
            .map(|(name, patch)| final_name(name, patch).to_string())
            .collect()
    };
    let retyped = columns_where(&|p| p.type_name.is_some());
    if !retyped.is_empty() {
        long.push((RewriteReason::TypeChange, retyped));
    }
    let not_null = columns_where(&|p| p.nullable == Some(false));
    if !not_null.is_empty() {
        long.push((RewriteReason::Nullability, not_null));
    }
    let computed: Vec<String> = added_columns
        .iter()
        .filter(|c| computed_for_every_row(c))
        .map(|c| c.name.clone())
        .collect();
    if !computed.is_empty() {
        long.push((RewriteReason::AddedDefault, computed));
    }
    if !added_indexes.is_empty() {
        let names = added_indexes.iter().map(|i| i.name.clone()).collect();
        long.push((RewriteReason::IndexBuild, names));
    }
    for (name, patch) in &altered {
        if patch.type_name.is_none() {
            continue;
        }
        for owned in ctx.owned_sequences.iter().filter(|s| s.column == *name) {
            notes.push(DdlNote::SequenceTypeKept {
                column: final_name(name, patch).to_string(),
                sequence: owned.sequence.clone(),
                type_name: owned.type_name.clone(),
            });
        }
    }
    // Who waits is said only with a long step: a lock held for a change of the catalog
    // alone ends as soon as it is granted (its wait bounded by the lock timeout).
    if !long.is_empty()
        && let Some(waits) = lock_of(&statements).waits()
    {
        notes.push(DdlNote::TableLocked { waits });
    }
    notes.extend(
        long.into_iter()
            .map(|(reason, names)| DdlNote::TableRewrite { reason, names }),
    );

    // Every column change but a comment recurses to the descendant tables (no `ONLY`).
    let columns_change = !dropped_columns.is_empty()
        || !added_columns.is_empty()
        || altered.iter().any(|(_, p)| {
            p.name.is_some() || p.type_name.is_some() || p.nullable.is_some() || p.default.is_some()
        });
    if columns_change && ctx.children_count > 0 {
        notes.push(DdlNote::ChildrenAffected {
            tables: ctx.children.iter().take(CHILDREN_NAMED).cloned().collect(),
            count: ctx.children_count,
        });
    }

    Ok(DdlPlan {
        statements,
        transactional: true,
        notes,
        rebuild: false,
    })
}

/// The table lock a PostgreSQL structure commit takes before its first statement: the
/// strongest one any statement of the plan needs, so that no statement upgrades a weaker
/// lock taken earlier (an upgrade can deadlock with a writer). The modes and what each
/// statement takes are those of the PostgreSQL documentation ("Table-Level Locks",
/// `ALTER TABLE`, `CREATE INDEX`, `DROP INDEX`, `COMMENT`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgLock {
    /// `COMMENT ON` only: other schema changes and `VACUUM` wait, reads and writes go on.
    ShareUpdateExclusive,
    /// `CREATE INDEX` (without `CONCURRENTLY`) only: writers wait, readers go on.
    Share,
    /// `CREATE INDEX` and `COMMENT ON` together: the weakest mode that conflicts with every
    /// mode either conflicts with (writers wait, readers go on), so neither needs more.
    ShareRowExclusive,
    /// Any `ALTER TABLE` action the editor writes, `DROP INDEX` (which locks its table
    /// `ACCESS EXCLUSIVE`), a truncate or a drop: nobody else reads or writes the table.
    AccessExclusive,
}

impl PgLock {
    /// The mode as `LOCK TABLE … IN <mode> MODE` names it.
    pub fn mode(self) -> &'static str {
        match self {
            PgLock::ShareUpdateExclusive => "SHARE UPDATE EXCLUSIVE",
            PgLock::Share => "SHARE",
            PgLock::ShareRowExclusive => "SHARE ROW EXCLUSIVE",
            PgLock::AccessExclusive => "ACCESS EXCLUSIVE",
        }
    }

    /// Who waits for the table while it is held (`None`: no read or write).
    pub fn waits(self) -> Option<LockWaits> {
        match self {
            PgLock::ShareUpdateExclusive => None,
            PgLock::Share | PgLock::ShareRowExclusive => Some(LockWaits::Writes),
            PgLock::AccessExclusive => Some(LockWaits::ReadsAndWrites),
        }
    }
}

/// [`PgLock`] of a plan's statements, read from the shapes the generator writes (the commit
/// checks every statement against them first, `statement_refusal`): `CREATE [UNIQUE] INDEX`
/// takes `SHARE`, `COMMENT ON COLUMN` `SHARE UPDATE EXCLUSIVE`, both together `SHARE ROW
/// EXCLUSIVE`; any other statement (or none) `ACCESS EXCLUSIVE`, which fails closed.
pub fn lock_of(statements: &[String]) -> PgLock {
    let (mut index, mut comment) = (false, false);
    for sql in statements {
        if sql.starts_with("CREATE INDEX ") || sql.starts_with("CREATE UNIQUE INDEX ") {
            index = true;
        } else if sql.starts_with("COMMENT ON COLUMN ") {
            comment = true;
        } else {
            return PgLock::AccessExclusive;
        }
    }
    match (index, comment) {
        (true, true) => PgLock::ShareRowExclusive,
        (true, false) => PgLock::Share,
        (false, true) => PgLock::ShareUpdateExclusive,
        (false, false) => PgLock::AccessExclusive,
    }
}

/// Whether the server computes an added column's default for every existing row, which
/// rewrites the table (`ALTER TABLE`, Notes): a serial type (its `nextval` default), or a
/// default that is not plainly a constant or one of the stable functions evaluated once for
/// the statement. The volatility of any other expression is not known here: it is noted
/// ("may"), never assumed away. A domain type with constraints also rewrites the table and
/// is not seen (the type is not resolved).
fn computed_for_every_row(column: &NewColumn) -> bool {
    let type_name = column.type_name.trim().to_ascii_lowercase();
    if matches!(
        type_name.as_str(),
        "serial" | "serial2" | "serial4" | "serial8" | "smallserial" | "bigserial"
    ) {
        return true;
    }
    match &column.default {
        ColumnDefault::None | ColumnDefault::Null => false,
        ColumnDefault::Expression(expr) => !constant_default(expr),
    }
}

/// A default the server evaluates once for the statement: `NULL`, `TRUE` / `FALSE`, a
/// number, a string (with a `::type` cast or not), or a call of a stable function of the
/// current time or role.
fn constant_default(expr: &str) -> bool {
    let e = expr.trim().to_ascii_lowercase();
    const ONCE: [&str; 14] = [
        "null",
        "true",
        "false",
        "now()",
        "current_timestamp",
        "current_date",
        "current_time",
        "localtimestamp",
        "localtime",
        "transaction_timestamp()",
        "statement_timestamp()",
        "current_user",
        "session_user",
        "current_role",
    ];
    if ONCE.contains(&e.as_str()) {
        return true;
    }
    let (value, cast) = match e.find("::") {
        Some(at) => (&e[..at], Some(&e[at + 2..])),
        None => (e.as_str(), None),
    };
    let value = value.trim();
    if cast.is_some_and(|c| {
        c.trim().is_empty()
            || !c
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || " _(),".contains(ch))
    }) {
        return false;
    }
    let is_string = value.len() >= 2
        && value.starts_with('\'')
        && value.ends_with('\'')
        && !value[1..value.len() - 1].replace("''", "").contains('\'');
    let digits = value.strip_prefix('-').unwrap_or(value);
    let is_number = !digits.is_empty()
        && digits.chars().all(|ch| ch.is_ascii_digit() || ch == '.')
        && digits.chars().filter(|ch| *ch == '.').count() <= 1
        && digits.chars().any(|ch| ch.is_ascii_digit());
    is_string || is_number
}

/// Why `sql` is not a statement [`plan`] writes for the table of `info` (`ctx` its context),
/// or `None` when it is one. `apply_ddl` checks every statement of a plan here before it
/// sends anything: the last guard between a plan and the server, so it accepts the
/// generator's shapes only, each naming the table `info.object` exactly (schema and name):
///
/// - `DROP INDEX "<schema>"."<an index of the table>"`, never one a constraint or a parent
///   index needs (`PgContext::constraint_indexes`, `IndexInfo::owner`: issue #639);
/// - `ALTER TABLE <table> DROP CONSTRAINT "<c>"`, only for a UNIQUE or EXCLUDE constraint
///   `c` that owns an index of the table listed in `PgContext::constraint_indexes`;
/// - `ALTER TABLE <table> RENAME COLUMN "<a column of the table>" TO "…"`, `… RENAME TO "…"`, or a list of
///   `DROP COLUMN "<a column of the table>"`, `ALTER COLUMN "…" DROP DEFAULT | SET NOT NULL
///   | DROP NOT NULL | SET DEFAULT <fragment> | TYPE <fragment>` and `ADD COLUMN "…"
///   <fragment>`, separated by commas;
/// - `COMMENT ON COLUMN <table>."…" IS <string> | NULL`;
/// - `CREATE [UNIQUE] INDEX "…" ON <table> ("…", …)`.
///
/// Keywords upper case, names quoted, as written here. A fragment (the typed type and
/// default, checked by `ddl::fragment`) is what is left of its clause, up to a comma outside
/// parentheses: never empty, parentheses balanced, and never the word `CASCADE` or
/// `RESTRICT` (nor `USING` in a type: spec D7). Anywhere outside a quoted name or a string:
/// no comment, no `;` and no NUL; never two string constants in a row (the server continues
/// one into the other across a line break) nor a name written `U&"…"`. Strings are read under both values of
/// `standard_conforming_strings` (the session's is not known here), and both readings must
/// accept the statement. Every other statement is refused: another table, another kind of
/// `ALTER TABLE` action (`OWNER TO`, `ENABLE …`), a `CASCADE`, `CONCURRENTLY`, transaction
/// control.
pub fn statement_refusal(info: &TableInfo, ctx: &PgContext, sql: &str) -> Option<&'static str> {
    for backslash_quotes in [false, true] {
        let tokens = match lex(sql, backslash_quotes) {
            Ok(tokens) => tokens,
            Err(reason) => return Some(reason),
        };
        let mut shape = Shape {
            info,
            ctx,
            tokens: &tokens,
            at: 0,
        };
        if let Err(reason) = shape.statement() {
            return Some(reason);
        }
    }
    None
}

/// A token of a statement as [`statement_refusal`] reads it.
#[derive(Debug, PartialEq)]
enum Lexed {
    /// A bare word (keyword or identifier), as written.
    Word(String),
    /// A quoted identifier, its `""` undone.
    Quoted(String),
    /// A string constant of any kind (`'…'`, `E'…'`, `B'…'`, `U&'…'`, `$tag$…$tag$`).
    Text,
    /// A number or a parameter.
    Number,
    Punct(char),
}

const NOT_GENERATED: &str = "not a statement the structure editor writes";

/// `sql` in tokens, or why it cannot be read: a comment, a `;`, an unterminated quote, a `$`
/// that starts nothing. `backslash_quotes`: a `\` escapes the next character of a plain
/// string (`standard_conforming_strings = off`).
fn lex(sql: &str, backslash_quotes: bool) -> Result<Vec<Lexed>, &'static str> {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    // The end of a quoted run starting after its opening quote at `from`: the index after
    // the closing quote. `escapes`: a backslash escapes the next character.
    let close = |from: usize, quote: char, escapes: bool| -> Result<usize, &'static str> {
        let mut j = from;
        while j < chars.len() {
            let c = chars[j];
            if escapes && c == '\\' {
                j += 2;
                continue;
            }
            if c == quote {
                if chars.get(j + 1) == Some(&quote) {
                    j += 2;
                    continue;
                }
                return Ok(j + 1);
            }
            j += 1;
        }
        Err("a quote is not closed")
    };
    let word_start = |c: char| c.is_ascii_alphabetic() || c == '_' || !c.is_ascii();
    let word_part = |c: char| word_start(c) || c.is_ascii_digit() || c == '$';
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' => i += 1,
            '-' if next == Some('-') => return Err("a comment"),
            '/' if next == Some('*') => return Err("a comment"),
            ';' => return Err("more than one statement"),
            '\0' => return Err("a NUL character"),
            '"' => {
                let end = close(i + 1, '"', false)?;
                let name: String = chars[i + 1..end - 1].iter().collect();
                out.push(Lexed::Quoted(name.replace("\"\"", "\"")));
                i = end;
            }
            '\'' => {
                i = close(i + 1, '\'', backslash_quotes)?;
                push_text(&mut out)?;
            }
            '$' if next.is_some_and(|d| d.is_ascii_digit()) => {
                i += 1;
                while chars.get(i).is_some_and(|d| d.is_ascii_digit()) {
                    i += 1;
                }
                out.push(Lexed::Number);
            }
            '$' => {
                // `$tag$…$tag$`, the tag empty or a word without `$`.
                let mut j = i + 1;
                if chars.get(j).is_some_and(|&d| word_start(d)) {
                    j += 1;
                    while chars.get(j).is_some_and(|&d| word_part(d) && d != '$') {
                        j += 1;
                    }
                }
                if chars.get(j) != Some(&'$') {
                    return Err("a $ outside a quoted text");
                }
                let tag = &chars[i..=j];
                let body = j + 1;
                let end = (body..=chars.len().saturating_sub(tag.len()))
                    .find(|&k| chars[k..k + tag.len()] == *tag)
                    .ok_or("a quote is not closed")?;
                push_text(&mut out)?;
                i = end + tag.len();
            }
            c if c.is_ascii_digit() || (c == '.' && next.is_some_and(|d| d.is_ascii_digit())) => {
                i += 1;
                while chars
                    .get(i)
                    .is_some_and(|&d| d.is_ascii_alphanumeric() || d == '_' || d == '.')
                {
                    i += 1;
                }
                out.push(Lexed::Number);
            }
            c if word_start(c) => {
                let start = i;
                while chars.get(i).is_some_and(|&d| word_part(d)) {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                let upper = word.to_ascii_uppercase();
                match (upper.as_str(), chars.get(i), chars.get(i + 1)) {
                    // `E'…'`: backslashes always escape.
                    ("E", Some('\''), _) => {
                        i = close(i + 1, '\'', true)?;
                        push_text(&mut out)?;
                    }
                    // Bit, hexadecimal and national strings: read like a plain one.
                    ("B" | "X" | "N", Some('\''), _) => {
                        i = close(i + 1, '\'', backslash_quotes)?;
                        push_text(&mut out)?;
                    }
                    // `U&'…'` (a backslash starts a code, never escapes the quote).
                    ("U", Some('&'), Some('\'')) => {
                        i = close(i + 2, '\'', false)?;
                        push_text(&mut out)?;
                    }
                    // `U&"…"`: the server decodes the name, the guard would compare it raw.
                    ("U", Some('&'), Some('"')) => {
                        return Err("a name written with Unicode escapes");
                    }
                    _ => out.push(Lexed::Word(word)),
                }
            }
            c => {
                out.push(Lexed::Punct(c));
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Pushes a string constant, refused right after another one: PostgreSQL continues a string
/// with the next one when only whitespace with a line break separates them (and an `E'…'`
/// keeps its escapes in the continued part), a reading that neither of the guard's two
/// follows. Two constants in a row are refused whatever separates them: the generator never
/// writes them, and `ddl::fragment` refuses the line break they need.
fn push_text(out: &mut Vec<Lexed>) -> Result<(), &'static str> {
    if out.last() == Some(&Lexed::Text) {
        return Err("two string constants in a row");
    }
    out.push(Lexed::Text);
    Ok(())
}

/// Reads tokens against the generator's shapes (see [`statement_refusal`]).
struct Shape<'a> {
    info: &'a TableInfo,
    ctx: &'a PgContext,
    tokens: &'a [Lexed],
    at: usize,
}

impl Shape<'_> {
    fn peek(&self) -> Option<&Lexed> {
        self.tokens.get(self.at)
    }

    fn is_word(&self, word: &str) -> bool {
        matches!(self.peek(), Some(Lexed::Word(w)) if w == word)
    }

    /// The keyword `word`, written in upper case.
    fn word(&mut self, word: &str) -> Result<(), &'static str> {
        if !self.is_word(word) {
            return Err(NOT_GENERATED);
        }
        self.at += 1;
        Ok(())
    }

    fn punct(&mut self, c: char) -> Result<(), &'static str> {
        if self.peek() != Some(&Lexed::Punct(c)) {
            return Err(NOT_GENERATED);
        }
        self.at += 1;
        Ok(())
    }

    /// A quoted name.
    fn quoted(&mut self) -> Result<String, &'static str> {
        match self.peek() {
            Some(Lexed::Quoted(name)) => {
                let name = name.clone();
                self.at += 1;
                Ok(name)
            }
            _ => Err(NOT_GENERATED),
        }
    }

    /// A quoted name among `names`.
    fn one_of<'n>(
        &mut self,
        mut names: impl Iterator<Item = &'n String>,
        reason: &'static str,
    ) -> Result<(), &'static str> {
        let name = self.quoted()?;
        if names.any(|n| *n == name) {
            Ok(())
        } else {
            Err(reason)
        }
    }

    /// `"<schema>"."<name>"` of the table, exactly.
    fn table(&mut self) -> Result<(), &'static str> {
        self.schema()?;
        self.punct('.')?;
        if self.quoted()? != self.info.object.name {
            return Err("names another table");
        }
        Ok(())
    }

    /// The table's schema, quoted.
    fn schema(&mut self) -> Result<(), &'static str> {
        let schema = self.quoted()?;
        if Some(&schema) != self.info.object.schema.as_ref() {
            return Err("names another schema");
        }
        Ok(())
    }

    fn end(&self) -> Result<(), &'static str> {
        if self.at == self.tokens.len() {
            Ok(())
        } else {
            Err(NOT_GENERATED)
        }
    }

    fn statement(&mut self) -> Result<(), &'static str> {
        let (info, ctx) = (self.info, self.ctx);
        if self.is_word("DROP") {
            self.word("DROP")?;
            self.word("INDEX")?;
            self.schema()?;
            self.punct('.')?;
            self.one_of(
                info.indexes.iter().map(|i| &i.name),
                "drops an index of another table",
            )?;
            let Some(Lexed::Quoted(name)) = self.tokens.get(self.at - 1) else {
                return Err(NOT_GENERATED);
            };
            if ctx.constraint_indexes.contains(name)
                || info.indexes.iter().any(|i| i.name == *name && i.owner.is_some())
            {
                return Err("drops the index of a constraint");
            }
            return self.end();
        }
        if self.is_word("COMMENT") {
            self.word("COMMENT")?;
            self.word("ON")?;
            self.word("COLUMN")?;
            self.table()?;
            self.punct('.')?;
            self.quoted()?;
            self.word("IS")?;
            match self.peek() {
                Some(Lexed::Text) => self.at += 1,
                _ => self.word("NULL")?,
            }
            return self.end();
        }
        if self.is_word("CREATE") {
            self.word("CREATE")?;
            if self.is_word("UNIQUE") {
                self.word("UNIQUE")?;
            }
            self.word("INDEX")?;
            self.quoted()?;
            self.word("ON")?;
            self.table()?;
            self.punct('(')?;
            self.quoted()?;
            while self.peek() == Some(&Lexed::Punct(',')) {
                self.punct(',')?;
                self.quoted()?;
            }
            self.punct(')')?;
            return self.end();
        }
        self.word("ALTER")?;
        self.word("TABLE")?;
        self.table()?;
        if self.is_word("RENAME") {
            self.word("RENAME")?;
            if self.is_word("COLUMN") {
                self.word("COLUMN")?;
                self.one_of(
                    info.columns.iter().map(|c| &c.name),
                    "renames a column the table does not have",
                )?;
            }
            self.word("TO")?;
            self.quoted()?;
            return self.end();
        }
        if self.is_word("DROP")
            && matches!(self.tokens.get(self.at + 1), Some(Lexed::Word(w)) if w == "CONSTRAINT")
        {
            self.word("DROP")?;
            self.word("CONSTRAINT")?;
            let droppable: Vec<&String> = info
                .indexes
                .iter()
                .filter(|i| ctx.constraint_indexes.contains(&i.name))
                .filter_map(|i| i.owner.as_ref())
                .filter(|o| o.drops_with_constraint())
                .map(|o| &o.name)
                .collect();
            self.one_of(
                droppable.into_iter(),
                "drops a constraint that is not a UNIQUE or EXCLUDE constraint of the table",
            )?;
            return self.end();
        }
        loop {
            self.clause()?;
            if self.at == self.tokens.len() {
                return Ok(());
            }
            self.punct(',')?;
        }
    }

    /// One action of an `ALTER TABLE` list.
    fn clause(&mut self) -> Result<(), &'static str> {
        let info = self.info;
        if self.is_word("DROP") {
            self.word("DROP")?;
            self.word("COLUMN")?;
            return self.one_of(
                info.columns.iter().map(|c| &c.name),
                "drops a column the table does not have",
            );
        }
        if self.is_word("ADD") {
            self.word("ADD")?;
            self.word("COLUMN")?;
            self.quoted()?;
            return self.fragment(false);
        }
        self.word("ALTER")?;
        self.word("COLUMN")?;
        self.quoted()?;
        if self.is_word("TYPE") {
            self.word("TYPE")?;
            return self.fragment(true);
        }
        if self.is_word("DROP") {
            self.word("DROP")?;
            if self.is_word("DEFAULT") {
                return self.word("DEFAULT");
            }
            self.word("NOT")?;
            return self.word("NULL");
        }
        self.word("SET")?;
        if self.is_word("DEFAULT") {
            self.word("DEFAULT")?;
            return self.fragment(false);
        }
        self.word("NOT")?;
        self.word("NULL")
    }

    /// A typed fragment: the tokens up to a comma outside parentheses, at least one.
    fn fragment(&mut self, is_type: bool) -> Result<(), &'static str> {
        let start = self.at;
        let mut depth = 0usize;
        while let Some(token) = self.peek() {
            match token {
                Lexed::Punct(',') if depth == 0 => break,
                Lexed::Punct('(' | '[') => depth += 1,
                Lexed::Punct(')' | ']') => {
                    depth = depth.checked_sub(1).ok_or(NOT_GENERATED)?;
                }
                Lexed::Word(w) => {
                    if let Some(reason) = fragment_word_refusal(w, is_type) {
                        return Err(reason);
                    }
                }
                _ => {}
            }
            self.at += 1;
        }
        if self.at == start || depth != 0 {
            return Err(NOT_GENERATED);
        }
        Ok(())
    }
}

/// Why a bare word of a typed fragment is refused, if it is: `CASCADE` or `RESTRICT`
/// anywhere (they would act on what depends on the column; the plan never writes them),
/// `USING` in a type (spec D7: a type change is the server's assignment cast, never a
/// user expression that runs over every row). The one rule of the commit's guard
/// ([`statement_refusal`]) and of the preview's fragment check ([`fragment_refusal`]).
fn fragment_word_refusal(word: &str, is_type: bool) -> Option<&'static str> {
    if word.eq_ignore_ascii_case("CASCADE") || word.eq_ignore_ascii_case("RESTRICT") {
        Some("CASCADE or RESTRICT")
    } else if is_type && word.eq_ignore_ascii_case("USING") {
        Some("a type change with USING")
    } else {
        None
    }
}

/// What [`statement_refusal`] would refuse in `text` as a typed fragment (`is_type`: a
/// type, else a default), read alone under both values of `standard_conforming_strings`:
/// `ddl::fragment` asks it, so a preview refuses what the commit would (#606). Every
/// fragment is checked as a type when `is_type`, whichever clause writes it (`ADD COLUMN`
/// included), which is stricter than the guard, never looser.
pub(crate) fn fragment_refusal(text: &str, is_type: bool) -> Option<&'static str> {
    for backslash_quotes in [false, true] {
        let tokens = match lex(text, backslash_quotes) {
            Ok(tokens) => tokens,
            Err(reason) => return Some(reason),
        };
        let refused = tokens.iter().find_map(|t| match t {
            Lexed::Word(w) => fragment_word_refusal(w, is_type),
            _ => None,
        });
        if refused.is_some() {
            return refused;
        }
    }
    None
}

/// The column's name once the renames have run.
fn final_name<'a>(name: &'a str, patch: &'a ColumnPatch) -> &'a str {
    patch.name.as_deref().unwrap_or(name)
}

/// One `ALTER TABLE` carrying several actions, one per line.
fn alter_table(table: &str, clauses: &[String]) -> String {
    format!("ALTER TABLE {table} {}", clauses.join(",\n  "))
}

/// The actions of step 4 for one existing column (`column`: its quoted final name).
fn column_clauses(column: &str, patch: &ColumnPatch, out: &mut Vec<String>) {
    let mut default = patch.default.as_ref();
    if let Some(type_name) = &patch.type_name {
        let retype = format!("ALTER COLUMN {column} TYPE {type_name}");
        match default.take() {
            // The server converts the current default along with the values.
            None => out.push(retype),
            // The old default goes first (DROP DEFAULT runs in the server's first pass
            // anyway), so it is never cast; harmless on a column without one.
            Some(new) => {
                out.push(format!("ALTER COLUMN {column} DROP DEFAULT"));
                out.push(retype);
                if *new != ColumnDefault::None {
                    out.push(default_clause(column, new));
                }
            }
        }
    }
    if let Some(nullable) = patch.nullable {
        let verb = if nullable { "DROP" } else { "SET" };
        out.push(format!("ALTER COLUMN {column} {verb} NOT NULL"));
    }
    if let Some(new) = default {
        out.push(default_clause(column, new));
    }
}

fn default_clause(column: &str, default: &ColumnDefault) -> String {
    match default {
        ColumnDefault::None => format!("ALTER COLUMN {column} DROP DEFAULT"),
        ColumnDefault::Null => format!("ALTER COLUMN {column} SET DEFAULT NULL"),
        ColumnDefault::Expression(expr) => format!("ALTER COLUMN {column} SET DEFAULT {expr}"),
    }
}

/// `"name" type [NOT NULL] [DEFAULT …]` of an added column.
fn column_definition(column: &NewColumn) -> String {
    let mut sql = format!("{} {}", quote_ident(PG, &column.name), column.type_name);
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    match &column.default {
        ColumnDefault::None => {}
        ColumnDefault::Null => sql.push_str(" DEFAULT NULL"),
        ColumnDefault::Expression(expr) => {
            sql.push_str(" DEFAULT ");
            sql.push_str(expr);
        }
    }
    sql
}

/// `COMMENT ON COLUMN`; an empty comment clears it (`IS NULL`).
fn comment_on(table: &str, column: &str, comment: &str) -> String {
    let text = if comment.is_empty() {
        "NULL".to_string()
    } else {
        // PostgreSQL ignores the backslash flag: `E'…'` when the text has a `\`.
        quote_literal(PG, comment, false)
    };
    format!(
        "COMMENT ON COLUMN {table}.{} IS {text}",
        quote_ident(PG, column)
    )
}

/// `DROP COLUMN` drops, without `CASCADE` and without a word, every index that uses the
/// column: as a key column, or in an expression, `INCLUDE` or the `WHERE` predicate of its
/// definition (`pg_get_indexdef`).
fn index_uses_column(index: &IndexInfo, column: &str) -> bool {
    index.columns.iter().any(|c| c == column)
        || index
            .definition
            .as_deref()
            .is_some_and(|definition| definition_names_column(definition, column))
}

/// Whether the part of an index definition after `USING <method>` names `column`, read as
/// `pg_get_indexdef` prints it: constants skipped, quoted identifiers unquoted, a bare
/// identifier always in lower case (its keywords are in upper case). Not a column: a
/// function name (before `(`), a part of a qualified name, a type (after `::`, and the
/// next words of a type such as `character varying` or `time with time zone`), a
/// collation, or an operator class (an identifier right after a column or `)`).
fn definition_names_column(definition: &str, column: &str) -> bool {
    let tokens = tokens(definition);
    let Some(using) = tokens
        .iter()
        .position(|t| matches!(t, Token::Word(w, false) if w == "USING"))
    else {
        return false;
    };
    let body = tokens.get(using + 2..).unwrap_or_default();
    body.iter().enumerate().any(|(i, token)| {
        let Token::Word(word, quoted) = token else {
            return false;
        };
        let names = word == column && is_identifier(word, *quoted);
        let before = i.checked_sub(1).and_then(|p| body.get(p));
        let after = body.get(i + 1);
        names
            && !matches!(before, Some(Token::Cast | Token::Punct('.' | ')')))
            && !matches!(before, Some(Token::Word(w, false)) if w == "COLLATE")
            && !matches!(before, Some(Token::Word(w, quoted)) if is_identifier(w, *quoted))
            && !matches!(after, Some(Token::Punct('(' | '.')))
    })
}

/// A word `pg_get_indexdef` prints as an identifier (or a type or function name), not as a
/// keyword: quoted, or bare and in lower case.
fn is_identifier(word: &str, quoted: bool) -> bool {
    quoted || !word.chars().any(char::is_uppercase)
}

/// A token of a definition printed by PostgreSQL.
#[derive(Debug, PartialEq)]
enum Token {
    /// An identifier or a keyword; `true` when it was quoted (its `""` undone).
    Word(String, bool),
    /// `::`
    Cast,
    /// A string or a number.
    Constant,
    Punct(char),
}

fn tokens(sql: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '\'' | '"' => {
                let mut text = String::new();
                while let Some(d) = chars.next() {
                    if d == c {
                        if chars.peek() != Some(&c) {
                            break;
                        }
                        chars.next();
                    }
                    text.push(d);
                }
                out.push(if c == '"' {
                    Token::Word(text, true)
                } else {
                    Token::Constant
                });
            }
            ':' if chars.peek() == Some(&':') => {
                chars.next();
                out.push(Token::Cast);
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut word = String::from(c);
                while let Some(&d) = chars.peek() {
                    if !(d.is_alphanumeric() || d == '_' || d == '$') {
                        break;
                    }
                    word.push(d);
                    chars.next();
                }
                out.push(Token::Word(word, false));
            }
            c if c.is_ascii_digit() => {
                while chars
                    .peek()
                    .is_some_and(|d| d.is_alphanumeric() || *d == '.' || *d == '_')
                {
                    chars.next();
                }
                out.push(Token::Constant);
            }
            c => out.push(Token::Punct(c)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ObjectKind;
    use crate::driver::ddl::fragment;
    use crate::driver::meta::{ColumnInfo, IndexOwner};

    fn column(name: &str, type_name: &str, nullable: bool, default: Option<&str>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: type_name.into(),
            base_type: type_name.into(),
            nullable,
            default: default.map(Into::into),
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        }
    }

    fn index(name: &str, columns: &[&str], unique: bool, definition: &str) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            primary: false,
            definition: Some(definition.into()),
            owner: None,
        }
    }

    /// `public.t`: a serial key, a varchar and a numeric with defaults, two nullable texts;
    /// the primary key and `t_email_key` (UNIQUE) are constraint indexes.
    fn table() -> TableInfo {
        let mut id = column(
            "id",
            "integer",
            false,
            Some("nextval('t_id_seq'::regclass)"),
        );
        id.auto_increment = true;
        let mut note = column("note", "text", true, None);
        note.comment = Some("old".into());
        let mut pkey = index(
            "t_pkey",
            &["id"],
            true,
            "CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)",
        );
        pkey.primary = true;
        pkey.owner = Some(IndexOwner {
            kind: IndexOwnerKind::PrimaryKey,
            name: "t_pkey".into(),
            table: None,
        });
        let mut email_key = index(
            "t_email_key",
            &["email"],
            true,
            "CREATE UNIQUE INDEX t_email_key ON public.t USING btree (email)",
        );
        email_key.owner = Some(IndexOwner {
            kind: IndexOwnerKind::Unique,
            name: "t_email_key".into(),
            table: None,
        });
        TableInfo {
            object: ObjectRef {
                schema: Some("public".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![
                id,
                column(
                    "name",
                    "character varying(10)",
                    false,
                    Some("'x'::character varying"),
                ),
                column("email", "text", true, None),
                column("price", "numeric(12,2)", true, Some("0")),
                note,
            ],
            primary_key: vec!["id".into()],
            indexes: vec![
                pkey,
                email_key,
                index(
                    "t_name_idx",
                    &["name"],
                    false,
                    "CREATE INDEX t_name_idx ON public.t USING btree (name)",
                ),
            ],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn ctx() -> PgContext {
        PgContext {
            constraint_indexes: vec!["t_pkey".into(), "t_email_key".into()],
            ..PgContext::default()
        }
    }

    fn statements_for(info: &TableInfo, ops: &[AlterOp]) -> Vec<String> {
        plan(info, &ctx(), ops).expect("plan").statements
    }

    fn statements(ops: &[AlterOp]) -> Vec<String> {
        statements_for(&table(), ops)
    }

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

    fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
        AlterOp::AlterColumn {
            name: name.into(),
            patch,
        }
    }

    fn expr(e: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Expression(e.into()))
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

    #[test]
    fn one_transaction_without_rebuild() {
        let plan = plan(
            &table(),
            &ctx(),
            &[
                AlterOp::DropIndex {
                    name: "t_name_idx".into(),
                },
                add_index("t_price_idx", &["price"], false),
            ],
        )
        .expect("plan");
        assert!(plan.transactional);
        assert!(!plan.rebuild);
        // Only the index build is said (with `DROP INDEX`, under ACCESS EXCLUSIVE).
        assert_eq!(
            plan.notes,
            [
                DdlNote::TableLocked {
                    waits: LockWaits::ReadsAndWrites
                },
                DdlNote::TableRewrite {
                    reason: RewriteReason::IndexBuild,
                    names: vec!["t_price_idx".into()],
                },
            ]
        );
        // Nothing that refuses to run inside a transaction block.
        assert!(plan.statements.iter().all(|s| !s.contains("CONCURRENTLY")));
    }

    #[test]
    fn add_column_with_type_null_default_and_comment() {
        let ops = [
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "qty".into(),
                    type_name: "integer".into(),
                    nullable: false,
                    default: ColumnDefault::Expression("0".into()),
                    comment: Some("units".into()),
                },
            },
            add("memo", "text", true, ColumnDefault::None),
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "flag".into(),
                    type_name: "boolean".into(),
                    nullable: true,
                    default: ColumnDefault::Null,
                    // Empty: no comment.
                    comment: Some(String::new()),
                },
            },
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"qty\" integer NOT NULL DEFAULT 0,\n  \
                 ADD COLUMN \"memo\" text,\n  \
                 ADD COLUMN \"flag\" boolean DEFAULT NULL",
                "COMMENT ON COLUMN \"public\".\"t\".\"qty\" IS 'units'",
            ]
        );

        // Added columns keep the order they were added in.
        let ops = [
            add("b", "text", true, ColumnDefault::None),
            AlterOp::DropColumn {
                name: "note".into(),
            },
            add("a", "text", true, ColumnDefault::None),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" DROP COLUMN \"note\"",
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"b\" text,\n  ADD COLUMN \"a\" text",
            ]
        );
    }

    #[test]
    fn renames_come_first_and_later_actions_use_the_new_name() {
        let ops = [
            alter(
                "email",
                ColumnPatch {
                    name: Some("mail".into()),
                    nullable: Some(false),
                    comment: Some("contact".into()),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "name",
                ColumnPatch {
                    name: Some("label".into()),
                    type_name: Some("text".into()),
                    ..ColumnPatch::default()
                },
            ),
            add_index("t_mail_idx", &["mail", "label"], false),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"name\" TO \"label\"",
                "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"email\" TO \"mail\"",
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"label\" TYPE text,\n  \
                 ALTER COLUMN \"mail\" SET NOT NULL",
                "COMMENT ON COLUMN \"public\".\"t\".\"mail\" IS 'contact'",
                "CREATE INDEX \"t_mail_idx\" ON \"public\".\"t\" (\"mail\", \"label\")",
            ]
        );

        // A rename alone is one statement.
        let ops = [alter(
            "note",
            ColumnPatch {
                name: Some("remark".into()),
                ..ColumnPatch::default()
            },
        )];
        assert_eq!(
            statements(&ops),
            ["ALTER TABLE \"public\".\"t\" RENAME COLUMN \"note\" TO \"remark\""]
        );
    }

    #[test]
    fn type_change_has_no_using_and_wraps_the_default() {
        let retype = |name: &str, type_name: &str, default: Option<ColumnDefault>| {
            alter(
                name,
                ColumnPatch {
                    type_name: Some(type_name.into()),
                    default,
                    ..ColumnPatch::default()
                },
            )
        };
        // A type change alone is TYPE alone, with or without a current default: the server
        // converts that default with the same assignment cast as the values.
        let ops = [
            retype("price", "numeric(14, 4)", None),
            retype("email", "varchar(320)", None),
            retype("id", "bigint", None),
        ];
        let alone = statements(&ops);
        assert_eq!(
            alone,
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"id\" TYPE bigint,\n  \
                 ALTER COLUMN \"email\" TYPE varchar(320),\n  \
                 ALTER COLUMN \"price\" TYPE numeric(14, 4)"
            ]
        );

        // With a default change: the old default is dropped first (never cast), then the
        // new one is set, or none (dropped once), or NULL; also on a column without one.
        let ops = [
            retype("price", "integer", Some(ColumnDefault::None)),
            retype("name", "text", Some(ColumnDefault::Null)),
            retype("email", "varchar(320)", expr("'none'")),
            retype("id", "bigint", expr("0")),
        ];
        let wrapped = statements(&ops);
        assert_eq!(
            wrapped,
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"id\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"id\" TYPE bigint,\n  \
                 ALTER COLUMN \"id\" SET DEFAULT 0,\n  \
                 ALTER COLUMN \"name\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"name\" TYPE text,\n  \
                 ALTER COLUMN \"name\" SET DEFAULT NULL,\n  \
                 ALTER COLUMN \"email\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"email\" TYPE varchar(320),\n  \
                 ALTER COLUMN \"email\" SET DEFAULT 'none',\n  \
                 ALTER COLUMN \"price\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"price\" TYPE integer"
            ]
        );

        for sql in alone.iter().chain(&wrapped) {
            // Never a USING (spec D7): the server's assignment cast refuses what would not fit.
            assert!(!sql.contains("USING"), "{sql}");
            // The current defaults (`pg_get_expr` text, which depends on the session that
            // read it) are never written back.
            assert!(!sql.contains("nextval("), "{sql}");
            assert!(!sql.contains("'x'::character varying"), "{sql}");
        }
    }

    #[test]
    fn typed_fragments_are_written_byte_for_byte() {
        // What `ddl::fragment` checked is what runs: no trimming, no rewriting.
        let type_name = "numeric( 12 ,  2 )";
        let default = "'  \u{e9}\u{a0}  '::text";
        let narrow = "character  varying(20)";
        for fragment in [type_name, default, narrow] {
            assert!(fragment::check_type(PG, fragment).is_ok(), "{fragment}");
            assert!(fragment::check_default(PG, fragment).is_ok(), "{fragment}");
        }
        let ops = [
            alter(
                "price",
                ColumnPatch {
                    type_name: Some(type_name.into()),
                    default: expr(default),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    type_name: Some(narrow.into()),
                    ..ColumnPatch::default()
                },
            ),
            add(
                "x",
                type_name,
                false,
                ColumnDefault::Expression(default.into()),
            ),
        ];
        let sql = statements(&ops);
        assert_eq!(
            sql,
            [format!(
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"price\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"price\" TYPE {type_name},\n  \
                 ALTER COLUMN \"price\" SET DEFAULT {default},\n  \
                 ALTER COLUMN \"note\" TYPE {narrow},\n  \
                 ADD COLUMN \"x\" {type_name} NOT NULL DEFAULT {default}"
            )]
        );
        // Each fragment appears as the exact bytes it was given.
        assert_eq!(sql[0].matches(type_name).count(), 2);
        assert_eq!(sql[0].matches(default).count(), 2);
    }

    #[test]
    fn nullability_and_default_in_one_alter_table() {
        let ops = [
            alter(
                "email",
                ColumnPatch {
                    nullable: Some(false),
                    default: expr("''"),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    default: Some(ColumnDefault::Null),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "name",
                ColumnPatch {
                    nullable: Some(true),
                    default: Some(ColumnDefault::None),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "price",
                ColumnPatch {
                    type_name: Some("numeric(14, 4)".into()),
                    nullable: Some(false),
                    ..ColumnPatch::default()
                },
            ),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" DROP NOT NULL,\n  \
              ALTER COLUMN \"name\" DROP DEFAULT,\n  \
              ALTER COLUMN \"email\" SET NOT NULL,\n  \
              ALTER COLUMN \"email\" SET DEFAULT '',\n  \
              ALTER COLUMN \"price\" TYPE numeric(14, 4),\n  \
              ALTER COLUMN \"price\" SET NOT NULL,\n  \
              ALTER COLUMN \"note\" SET DEFAULT NULL"
            ]
        );
    }

    #[test]
    fn drops_in_one_alter_without_cascade() {
        let ops = [
            AlterOp::DropColumn {
                name: "note".into(),
            },
            AlterOp::DropColumn {
                name: "price".into(),
            },
        ];
        let sql = statements(&ops);
        assert_eq!(
            sql,
            ["ALTER TABLE \"public\".\"t\" DROP COLUMN \"price\",\n  DROP COLUMN \"note\""]
        );
        assert!(!sql[0].contains("CASCADE"));
    }

    #[test]
    fn comment_set_and_cleared() {
        let comment = |name: &str, text: &str| {
            alter(
                name,
                ColumnPatch {
                    comment: Some(text.into()),
                    ..ColumnPatch::default()
                },
            )
        };
        let ops = [comment("note", ""), comment("email", "primary contact")];
        assert_eq!(
            statements(&ops),
            [
                "COMMENT ON COLUMN \"public\".\"t\".\"email\" IS 'primary contact'",
                "COMMENT ON COLUMN \"public\".\"t\".\"note\" IS NULL",
            ]
        );
    }

    #[test]
    fn index_create_and_drop_schema_qualified() {
        let mut info = table();
        info.object.schema = Some("sales".into());
        let ops = [
            add_index("t_email_name_key", &["email", "name"], true),
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            add_index("t_price_idx", &["price"], false),
        ];
        assert_eq!(
            statements_for(&info, &ops),
            [
                "DROP INDEX \"sales\".\"t_name_idx\"",
                "CREATE UNIQUE INDEX \"t_email_name_key\" ON \"sales\".\"t\" (\"email\", \"name\")",
                "CREATE INDEX \"t_price_idx\" ON \"sales\".\"t\" (\"price\")",
            ]
        );
    }

    /// Column changes on a table with descendants name them (issue #560, gate 4): every
    /// column change but a comment, the first `CHILDREN_NAMED` named and all counted.
    #[test]
    fn column_changes_name_the_children_they_reach() {
        let children: Vec<String> = (0..25).map(|i| format!("public.t_{i:02}")).collect();
        let parent = PgContext {
            children: children[..CHILDREN_NAMED].to_vec(),
            children_count: 25,
            ..ctx()
        };
        let note = DdlNote::ChildrenAffected {
            tables: children[..CHILDREN_NAMED].to_vec(),
            count: 25,
        };
        let patch = |p: ColumnPatch| AlterOp::AlterColumn {
            name: "price".into(),
            patch: p,
        };
        let reaching = [
            AlterOp::DropColumn {
                name: "note".into(),
            },
            patch(ColumnPatch {
                type_name: Some("bigint".into()),
                ..ColumnPatch::default()
            }),
            patch(ColumnPatch {
                name: Some("cost".into()),
                ..ColumnPatch::default()
            }),
            patch(ColumnPatch {
                nullable: Some(false),
                ..ColumnPatch::default()
            }),
            patch(ColumnPatch {
                default: Some(ColumnDefault::Null),
                ..ColumnPatch::default()
            }),
            add("x", "int", true, ColumnDefault::None),
        ];
        for op in &reaching {
            let p = plan(&table(), &parent, std::slice::from_ref(op)).expect("plan");
            assert!(p.notes.contains(&note), "{op:?}: {:?}", p.notes);
        }
        // A comment, an index or a table rename stays on the parent: no note.
        let staying = [
            patch(ColumnPatch {
                comment: Some("c".into()),
                ..ColumnPatch::default()
            }),
            AlterOp::RenameTable { name: "u".into() },
        ];
        for op in &staying {
            let p = plan(&table(), &parent, std::slice::from_ref(op)).expect("plan");
            assert!(p.notes.is_empty(), "{op:?}: {:?}", p.notes);
        }
        // No descendant: no note.
        for op in &reaching {
            let p = plan(&table(), &ctx(), std::slice::from_ref(op)).expect("plan");
            assert!(
                !p.notes.iter().any(|n| matches!(n, DdlNote::ChildrenAffected { .. })),
                "{op:?}: {:?}",
                p.notes
            );
        }
    }

    /// The index of a UNIQUE constraint is dropped as its constraint, with a note saying so.
    #[test]
    fn constraint_index_dropped_as_constraint() {
        let ops = [
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            AlterOp::DropIndex {
                name: "t_email_key".into(),
            },
        ];
        let p = plan(&table(), &ctx(), &ops).expect("plan");
        assert_eq!(
            p.statements,
            [
                "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\"",
                "DROP INDEX \"public\".\"t_name_idx\"",
            ]
        );
        assert_eq!(
            p.notes,
            [DdlNote::ConstraintDropped {
                index: "t_email_key".into(),
                constraint: "t_email_key".into(),
                exclusion: false,
                partitions: 0,
            }]
        );
        // A partitioned table: the note carries the number of partitions (issue #687).
        let partitioned = PgContext {
            partitions: 4,
            ..ctx()
        };
        let p = plan(&table(), &partitioned, &ops[1..]).expect("plan");
        assert_eq!(
            p.notes,
            [DdlNote::ConstraintDropped {
                index: "t_email_key".into(),
                constraint: "t_email_key".into(),
                exclusion: false,
                partitions: 4,
            }]
        );
    }

    /// Issue #639: the index of a primary key, one a foreign key or a parent index needs,
    /// and one the context and the table info disagree on are refused, even for a caller
    /// that skips `ddl::validate`. An EXCLUDE constraint is dropped by its own name.
    #[test]
    fn constraint_index_refusals_and_exclusion() {
        let refused = |info: &TableInfo, ctx: &PgContext, name: &str| {
            let e = plan(info, ctx, &[AlterOp::DropIndex { name: name.into() }]).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(
                e.message,
                format!("index \"{name}\" belongs to a constraint and cannot be dropped here")
            );
        };
        let mut info = table();
        info.indexes[0].primary = false;
        refused(&info, &ctx(), "t_pkey");
        // In the context but without an owner, or with an owner the context does not list.
        info.indexes[1].owner = None;
        refused(&info, &ctx(), "t_email_key");
        refused(&table(), &PgContext::default(), "t_email_key");
        for (kind, table) in [
            (IndexOwnerKind::ForeignKey, None),
            (
                IndexOwnerKind::ParentIndex,
                Some(ObjectRef {
                    schema: Some("public".into()),
                    name: "parent".into(),
                }),
            ),
            (
                IndexOwnerKind::Unique,
                Some(ObjectRef {
                    schema: Some("public".into()),
                    name: "other".into(),
                }),
            ),
        ] {
            let mut info = table_with_owner(kind, table);
            refused(&info, &ctx_name_idx(), "t_name_idx");
            info.indexes[2].owner = None;
            refused(&info, &ctx_name_idx(), "t_name_idx");
        }
        let info = table_with_owner(IndexOwnerKind::Exclusion, None);
        let p = plan(&info, &ctx_name_idx(), &[AlterOp::DropIndex { name: "t_name_idx".into() }])
            .expect("plan");
        assert_eq!(
            p.statements,
            ["ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_name_excl\""]
        );
        assert_eq!(
            p.notes,
            [DdlNote::ConstraintDropped {
                index: "t_name_idx".into(),
                constraint: "t_name_excl".into(),
                exclusion: true,
                partitions: 0,
            }]
        );
        for sql in &p.statements {
            assert_eq!(statement_refusal(&info, &ctx_name_idx(), sql), None, "{sql}");
        }
    }

    /// `t_name_idx` owned by `t_name_excl` (`kind`, `table`).
    fn table_with_owner(kind: IndexOwnerKind, table_of: Option<ObjectRef>) -> TableInfo {
        let mut info = table();
        info.indexes[2].owner = Some(IndexOwner {
            kind,
            name: "t_name_excl".into(),
            table: table_of,
        });
        info
    }

    /// The context with `t_name_idx` listed as a constraint index too.
    fn ctx_name_idx() -> PgContext {
        let mut c = ctx();
        c.constraint_indexes.push("t_name_idx".into());
        c
    }

    #[test]
    fn table_rename_comes_last() {
        let ops = [
            AlterOp::RenameTable {
                name: "items".into(),
            },
            add("x", "integer", true, ColumnDefault::None),
            alter(
                "email",
                ColumnPatch {
                    comment: Some("e".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            add_index("t_x_idx", &["x"], false),
        ];
        assert_eq!(
            statements(&ops),
            [
                "DROP INDEX \"public\".\"t_name_idx\"",
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" integer",
                "COMMENT ON COLUMN \"public\".\"t\".\"email\" IS 'e'",
                "CREATE INDEX \"t_x_idx\" ON \"public\".\"t\" (\"x\")",
                "ALTER TABLE \"public\".\"t\" RENAME TO \"items\"",
            ]
        );
    }

    #[test]
    fn order_does_not_depend_on_op_order() {
        let ops = vec![
            AlterOp::RenameTable {
                name: "items".into(),
            },
            add_index("t_label_idx", &["label"], false),
            alter(
                "price",
                ColumnPatch {
                    comment: Some("p".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropColumn {
                name: "note".into(),
            },
            add("qty", "integer", true, ColumnDefault::None),
            alter(
                "name",
                ColumnPatch {
                    name: Some("label".into()),
                    nullable: Some(true),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "email",
                ColumnPatch {
                    type_name: Some("varchar(320)".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropIndex {
                name: "t_email_key".into(),
            },
        ];
        let expected = [
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\"",
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"note\"",
            "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"name\" TO \"label\"",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"label\" DROP NOT NULL,\n  \
             ALTER COLUMN \"email\" TYPE varchar(320),\n  \
             ADD COLUMN \"qty\" integer",
            "COMMENT ON COLUMN \"public\".\"t\".\"price\" IS 'p'",
            "CREATE INDEX \"t_label_idx\" ON \"public\".\"t\" (\"label\")",
            "ALTER TABLE \"public\".\"t\" RENAME TO \"items\"",
        ];
        let reference = plan(&table(), &ctx(), &ops).expect("plan");
        assert_eq!(reference.statements, expected);

        let mut reversed = ops.clone();
        reversed.reverse();
        let mut rotated = ops.clone();
        rotated.rotate_left(3);
        for permutation in [reversed, rotated] {
            assert_eq!(
                plan(&table(), &ctx(), &permutation).expect("plan"),
                reference
            );
        }
    }

    #[test]
    fn identifiers_and_literals_are_quoted() {
        let mut info = table();
        info.object = ObjectRef {
            schema: Some("my\"schema".into()),
            name: "we\"ird".into(),
        };
        info.columns.push(column("we\"ird", "text", true, None));
        info.indexes.push(index(
            "old\"idx",
            &["we\"ird"],
            false,
            "CREATE INDEX \"old\"\"idx\" ON \"my\"\"schema\".\"we\"\"ird\" USING btree (\"we\"\"ird\")",
        ));
        let ops = [
            alter(
                "we\"ird",
                ColumnPatch {
                    name: Some("new\"name".into()),
                    comment: Some("it's \\ ok".into()),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    comment: Some("it's".into()),
                    ..ColumnPatch::default()
                },
            ),
            add_index("i\"x", &["new\"name"], false),
            AlterOp::DropIndex {
                name: "old\"idx".into(),
            },
            AlterOp::RenameTable {
                name: "t\"2".into(),
            },
        ];
        assert_eq!(
            statements_for(&info, &ops),
            [
                "DROP INDEX \"my\"\"schema\".\"old\"\"idx\"",
                "ALTER TABLE \"my\"\"schema\".\"we\"\"ird\" RENAME COLUMN \"we\"\"ird\" TO \"new\"\"name\"",
                "COMMENT ON COLUMN \"my\"\"schema\".\"we\"\"ird\".\"note\" IS 'it''s'",
                "COMMENT ON COLUMN \"my\"\"schema\".\"we\"\"ird\".\"new\"\"name\" IS E'it''s \\\\ ok'",
                "CREATE INDEX \"i\"\"x\" ON \"my\"\"schema\".\"we\"\"ird\" (\"new\"\"name\")",
                "ALTER TABLE \"my\"\"schema\".\"we\"\"ird\" RENAME TO \"t\"\"2\"",
            ]
        );
    }

    #[test]
    fn dropped_column_indexes_are_noted() {
        let mut info = table();
        info.columns.push(column("Mixed", "text", true, None));
        info.indexes.extend([
            index(
                "t_fn_idx",
                &["public.email(name)"],
                false,
                "CREATE INDEX t_fn_idx ON public.t USING btree (public.email(name))",
            ),
            index(
                "t_lower_email_idx",
                &["lower(email)"],
                false,
                "CREATE INDEX t_lower_email_idx ON public.t USING btree (lower(email))",
            ),
            index(
                "t_mixed_idx",
                &["Mixed"],
                false,
                "CREATE INDEX t_mixed_idx ON public.t USING btree (\"Mixed\" DESC NULLS LAST)",
            ),
            index(
                "t_name_email_idx",
                &["name", "email"],
                false,
                "CREATE INDEX t_name_email_idx ON public.t USING btree (name, email)",
            ),
            index(
                "t_price_cast_idx",
                &["((price)::email)"],
                false,
                "CREATE INDEX t_price_cast_idx ON public.t USING btree (((price)::email))",
            ),
            index(
                "t_price_incl_idx",
                &["price"],
                false,
                "CREATE INDEX t_price_incl_idx ON public.t USING btree (price) INCLUDE (email)",
            ),
            index(
                "t_note_partial_idx",
                &["price"],
                false,
                "CREATE INDEX t_note_partial_idx ON public.t USING btree (price) \
                 WHERE (note <> 'email'::text)",
            ),
            index(
                "t_price_partial_idx",
                &["price"],
                false,
                "CREATE INDEX t_price_partial_idx ON public.t USING btree (price) \
                 WHERE (email IS NOT NULL)",
            ),
            index(
                "t_types_idx",
                &[
                    "((name)::character varying)",
                    "((name)::timestamp with time zone)",
                ],
                false,
                "CREATE INDEX t_types_idx ON public.t USING btree \
                 (((name)::character varying), ((name)::timestamp with time zone))",
            ),
            index(
                "t_ops_idx",
                &["name", "lower((name)::text)"],
                false,
                "CREATE INDEX t_ops_idx ON public.t USING btree \
                 (name varchar_pattern_ops, lower((name)::text) text_pattern_ops DESC)",
            ),
        ]);
        for name in [
            "spare",
            "varying",
            "time",
            "zone",
            "varchar_pattern_ops",
            "text_pattern_ops",
        ] {
            info.columns.push(column(name, "text", true, None));
        }
        let notes = |ops: &[AlterOp]| plan(&info, &ctx(), ops).expect("plan").notes;
        let drop_email = AlterOp::DropColumn {
            name: "email".into(),
        };

        // Key, expression, INCLUDE and predicate uses; not a function, a type or a string
        // of the same name.
        assert_eq!(
            notes(std::slice::from_ref(&drop_email)),
            [DdlNote::IndexesAffected {
                names: vec![
                    "t_email_key".into(),
                    "t_lower_email_idx".into(),
                    "t_name_email_idx".into(),
                    "t_price_incl_idx".into(),
                    "t_price_partial_idx".into(),
                ],
            }]
        );
        // An index dropped by the commit itself is not noted again.
        assert_eq!(
            notes(&[
                drop_email.clone(),
                AlterOp::DropIndex {
                    name: "t_lower_email_idx".into(),
                },
                AlterOp::DropIndex {
                    name: "t_name_email_idx".into(),
                },
            ]),
            [DdlNote::IndexesAffected {
                names: vec![
                    "t_email_key".into(),
                    "t_price_incl_idx".into(),
                    "t_price_partial_idx".into(),
                ],
            }]
        );
        // A quoted column name, among keywords of the definition.
        assert_eq!(
            notes(&[AlterOp::DropColumn {
                name: "Mixed".into(),
            }]),
            [DdlNote::IndexesAffected {
                names: vec!["t_mixed_idx".into()],
            }]
        );
        // A predicate use alone.
        assert_eq!(
            notes(&[AlterOp::DropColumn {
                name: "note".into(),
            }]),
            [DdlNote::IndexesAffected {
                names: vec!["t_note_partial_idx".into()],
            }]
        );
        // No index uses the column, or no column dropped: no note. The words of a type
        // after `::` and the operator classes are not columns.
        for name in [
            "spare",
            "varying",
            "time",
            "zone",
            "varchar_pattern_ops",
            "text_pattern_ops",
        ] {
            assert!(
                notes(&[AlterOp::DropColumn { name: name.into() }]).is_empty(),
                "{name}"
            );
        }
        assert!(
            notes(&[alter(
                "email",
                ColumnPatch {
                    name: Some("mail".into()),
                    ..ColumnPatch::default()
                },
            )])
            .is_empty()
        );
    }

    /// `DROP COLUMN` (without `CASCADE`) drops the table's foreign keys and CHECK
    /// constraints that use the column: noted, after the indexes, foreign keys first.
    #[test]
    fn dropped_column_constraints_are_noted() {
        use crate::driver::meta::ForeignKeyInfo;
        let mut info = table();
        info.columns.push(column("owner_id", "integer", true, None));
        info.foreign_keys = vec![
            ForeignKeyInfo {
                name: "t_owner_fkey".into(),
                columns: vec!["owner_id".into()],
                ref_schema: Some("public".into()),
                ref_table: "owners".into(),
                ref_columns: vec!["id".into()],
                on_update: "NO ACTION".into(),
                on_delete: "NO ACTION".into(),
            },
            ForeignKeyInfo {
                name: "t_pair_fkey".into(),
                columns: vec!["name".into(), "email".into()],
                ref_schema: Some("public".into()),
                ref_table: "pairs".into(),
                ref_columns: vec!["a".into(), "b".into()],
                on_update: "NO ACTION".into(),
                on_delete: "CASCADE".into(),
            },
        ];
        let ctx = PgContext {
            checks: vec![
                PgCheck {
                    name: "t_price_check".into(),
                    columns: vec!["price".into()],
                },
                PgCheck {
                    name: "t_price_owner_check".into(),
                    columns: vec!["price".into(), "owner_id".into()],
                },
            ],
            ..ctx()
        };
        let notes = |ops: &[AlterOp]| plan(&info, &ctx, ops).expect("plan").notes;
        let drop = |name: &str| AlterOp::DropColumn { name: name.into() };
        assert_eq!(
            notes(&[drop("owner_id")]),
            [DdlNote::ConstraintsAffected {
                names: vec!["t_owner_fkey".into(), "t_price_owner_check".into()],
            }]
        );
        // One column of a two-column key drops the whole key.
        assert_eq!(
            notes(&[drop("email")]),
            [
                DdlNote::IndexesAffected {
                    names: vec!["t_email_key".into()],
                },
                DdlNote::ConstraintsAffected {
                    names: vec!["t_pair_fkey".into()],
                },
            ]
        );
        // Two dropped columns: each constraint once.
        assert_eq!(
            notes(&[drop("price"), drop("owner_id")]),
            [DdlNote::ConstraintsAffected {
                names: vec![
                    "t_owner_fkey".into(),
                    "t_price_check".into(),
                    "t_price_owner_check".into(),
                ],
            }]
        );
        // Renamed or retyped, a column keeps its constraints.
        let retype = alter(
            "owner_id",
            ColumnPatch {
                name: Some("holder_id".into()),
                type_name: Some("bigint".into()),
                ..ColumnPatch::default()
            },
        );
        // (Only the rewrite of the type change is said.)
        assert!(
            notes(&[retype])
                .iter()
                .all(|n| matches!(n, DdlNote::TableRewrite { .. } | DdlNote::TableLocked { .. })),
        );
    }

    /// A serial column's sequence keeps its type when the column's changes (an identity's
    /// follows it, and owns no `deptype = 'a'` sequence): noted under the final name.
    #[test]
    fn serial_type_change_notes_the_sequence_type() {
        let ctx = PgContext {
            owned_sequences: vec![PgOwnedSequence {
                column: "id".into(),
                sequence: "t_id_seq".into(),
                type_name: "integer".into(),
            }],
            ..ctx()
        };
        let notes = |ops: &[AlterOp]| plan(&table(), &ctx, ops).expect("plan").notes;
        let retype = |name: Option<&str>| {
            alter(
                "id",
                ColumnPatch {
                    name: name.map(Into::into),
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
            )
        };
        let kept = |column: &str| DdlNote::SequenceTypeKept {
            column: column.into(),
            sequence: "t_id_seq".into(),
            type_name: "integer".into(),
        };
        // The sequence note, then the rewrite's (`long_steps_are_noted_with_who_waits`).
        let sequence_notes =
            |ops: &[AlterOp]| -> Vec<DdlNote> { notes(ops).into_iter().take(1).collect() };
        assert_eq!(sequence_notes(&[retype(None)]), [kept("id")]);
        assert_eq!(sequence_notes(&[retype(Some("key"))]), [kept("key")]);
        assert_eq!(notes(&[retype(None)]).len(), 3);
        // No type change, or another column: nothing to say.
        let comment = alter(
            "id",
            ColumnPatch {
                comment: Some("key".into()),
                ..ColumnPatch::default()
            },
        );
        assert!(notes(&[comment]).is_empty());
        let other = alter(
            "price",
            ColumnPatch {
                type_name: Some("numeric(14,2)".into()),
                ..ColumnPatch::default()
            },
        );
        assert!(
            !notes(&[other])
                .iter()
                .any(|n| matches!(n, DdlNote::SequenceTypeKept { .. }))
        );
    }

    // ---- statement_refusal: the guard of apply_ddl ----

    /// Every statement the generator writes, whatever the changes, names, comments and
    /// typed fragments, passes the guard (under both readings of a plain string).
    #[test]
    fn every_generated_statement_passes_the_guard() {
        let mut info = table();
        info.columns.push(column("we\"ird", "text", true, None));
        info.object.schema = Some("my \"schema\"".into());
        let commits: Vec<Vec<AlterOp>> = vec![
            vec![
                AlterOp::DropIndex {
                    name: "t_name_idx".into(),
                },
                AlterOp::DropIndex {
                    name: "t_email_key".into(),
                },
                AlterOp::DropColumn {
                    name: "note".into(),
                },
                AlterOp::DropColumn {
                    name: "we\"ird".into(),
                },
                alter(
                    "name",
                    ColumnPatch {
                        name: Some("na\"me".into()),
                        type_name: Some("numeric(14, 2)".into()),
                        nullable: Some(false),
                        default: expr("'a, b'"),
                        comment: Some("it's \\ ok".into()),
                    },
                ),
                alter(
                    "price",
                    ColumnPatch {
                        default: Some(ColumnDefault::Null),
                        nullable: Some(true),
                        comment: Some(String::new()),
                        ..ColumnPatch::default()
                    },
                ),
                alter(
                    "email",
                    ColumnPatch {
                        type_name: Some("character varying(40)".into()),
                        default: Some(ColumnDefault::None),
                        ..ColumnPatch::default()
                    },
                ),
                AlterOp::AddColumn {
                    column: NewColumn {
                        name: "qty".into(),
                        type_name: "integer[]".into(),
                        nullable: false,
                        default: ColumnDefault::Expression("ARRAY[1, 2]".into()),
                        comment: Some("units".into()),
                    },
                },
                add(
                    "at",
                    "timestamp with time zone",
                    true,
                    ColumnDefault::Expression("now()".into()),
                ),
                add(
                    "v",
                    "text",
                    true,
                    ColumnDefault::Expression("pg_catalog.version()".into()),
                ),
                add(
                    "d",
                    "text",
                    true,
                    ColumnDefault::Expression("$$x, y$$".into()),
                ),
                add(
                    "e",
                    "text",
                    true,
                    ColumnDefault::Expression("$a$it's$a$ || 'b'".into()),
                ),
                add("f", "text", true, ColumnDefault::Null),
                add_index("t_qty_at_key", &["qty", "at"], true),
                add_index("t_v_idx", &["v"], false),
                AlterOp::RenameTable {
                    name: "t\"2".into(),
                },
            ],
            vec![alter(
                "id",
                ColumnPatch {
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
            )],
        ];
        for ops in commits {
            let plan = plan(&info, &ctx(), &ops).expect("plan");
            assert!(!plan.statements.is_empty());
            for sql in &plan.statements {
                assert_eq!(statement_refusal(&info, &ctx(), sql), None, "{sql}");
            }
        }
    }

    /// What the generator never writes is refused, the table named exactly or not.
    #[test]
    fn foreign_statements_fail_the_guard() {
        let refused = [
            // Another table, another schema, another table's index.
            "CREATE INDEX \"x_idx\" ON \"public\".\"victim\" (\"id\")",
            "COMMENT ON COLUMN \"public\".\"victim\".\"id\" IS 'pwned'",
            "DROP INDEX \"public\".\"victim_v_idx\"",
            "DROP INDEX \"other\".\"t_name_idx\"",
            "ALTER TABLE \"public\".\"victim\" DROP COLUMN \"name\"",
            "ALTER TABLE \"other\".\"t\" DROP COLUMN \"name\"",
            "ALTER TABLE public.t DROP COLUMN \"name\"",
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"ghost\"",
            "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"ghost\" TO \"g\"",
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_name_idx\"",
            // The index of a constraint by `DROP INDEX`; a primary key's constraint (#639).
            "DROP INDEX \"public\".\"t_email_key\"",
            "DROP INDEX \"public\".\"t_pkey\"",
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_pkey\"",
            // Other actions on the table.
            "ALTER TABLE \"public\".\"t\" OWNER TO CURRENT_USER",
            "ALTER TABLE \"public\".\"t\" ENABLE ROW LEVEL SECURITY",
            "ALTER TABLE \"public\".\"t\" DISABLE TRIGGER ALL",
            "ALTER TABLE \"public\".\"t\" SET SCHEMA \"other\"",
            "ALTER TABLE \"public\".\"t\" ADD CONSTRAINT \"c\" CHECK (false)",
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"name\", OWNER TO CURRENT_USER",
            "ALTER TABLE \"public\".\"t\" RENAME TO \"t2\" CASCADE",
            // CASCADE, USING, comments, a second statement.
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"name\" CASCADE",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" TYPE int cascade",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" TYPE int USING 0",
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\" CASCADE",
            "ALTER TABLE \"public\".\"t\" /* c */ ADD COLUMN \"x\" int DEFAULT pg_catalog.version()",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int -- c\n",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int; DROP TABLE \"public\".\"victim\"",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int DEFAULT 'a\\'; DROP TABLE x; --'",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int DEFAULT (1",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\"",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int,",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int DEFAULT $$a",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int DEFAULT $ 1",
            // Another statement, written with the table's name.
            "CREATE INDEX CONCURRENTLY \"i\" ON \"public\".\"t\" (\"name\")",
            "CREATE INDEX \"i\" ON \"public\".\"t\" USING gin (\"name\")",
            "CREATE INDEX \"i\" ON \"public\".\"t\" (\"name\") WHERE true",
            "DROP INDEX CONCURRENTLY \"public\".\"t_name_idx\"",
            "DROP INDEX \"public\".\"t_name_idx\" CASCADE",
            "DROP TABLE \"public\".\"t\"",
            "COMMENT ON TABLE \"public\".\"t\" IS 'x'",
            "COMMENT ON COLUMN \"public\".\"t\".\"name\" IS 'a' 'b'",
            // A string continued across a line break: the server reads `E'a'⏎'\' '` as one
            // escape string, then `'\'`, then a second clause and a comment.
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"note\" SET DEFAULT E'a'\n'\\' ' || \
             '\\', DROP COLUMN \"id\" CASCADE --'",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"note\" SET DEFAULT E'a'\n'\\' ' || \
             '\\', OWNER TO CURRENT_USER --'",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"note\" SET DEFAULT 'a'\n'b'",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"note\" SET DEFAULT $$a$$ 'b'",
            // A name the server decodes and the guard would compare raw.
            "ALTER TABLE \"public\".U&\"t\" DROP COLUMN \"name\"",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN U&\"x\" int",
            "alter table \"public\".\"t\" drop column \"name\"",
            "COMMIT",
            "",
        ];
        for sql in refused {
            assert!(
                statement_refusal(&table(), &ctx(), sql).is_some(),
                "accepted: {sql}"
            );
        }
        // The same table, as the generator writes it: accepted.
        for sql in [
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"name\"",
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\"",
            "DROP INDEX \"public\".\"t_name_idx\"",
            "COMMENT ON COLUMN \"public\".\"t\".\"name\" IS E'a\\\\b'",
            "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" int DEFAULT pg_catalog.version()",
        ] {
            assert_eq!(statement_refusal(&table(), &ctx(), sql), None, "{sql}");
        }
    }

    /// A plain string with a backslash reads differently under the two values of
    /// `standard_conforming_strings`: a statement is accepted only when both readings are.
    #[test]
    fn both_string_readings_must_accept() {
        let one = "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" SET DEFAULT 'C:\\temp'";
        assert_eq!(statement_refusal(&table(), &ctx(), one), None);
        // `'a\'` closes under one reading only.
        let open = "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" SET DEFAULT 'a\\'";
        assert!(statement_refusal(&table(), &ctx(), open).is_some());
        // Under the other reading the comma ends the clause and `OWNER TO` follows.
        let hidden = "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" SET DEFAULT \
                      'a\\', OWNER TO CURRENT_USER, ALTER COLUMN \"name\" SET DEFAULT 'b'";
        assert!(statement_refusal(&table(), &ctx(), hidden).is_some());
    }

    /// Gate 1 of #560: each plan takes the weakest lock its statements need, never weaker.
    #[test]
    fn each_plan_takes_the_weakest_lock_it_needs() {
        let comment = alter(
            "note",
            ColumnPatch {
                comment: Some("c".into()),
                ..ColumnPatch::default()
            },
        );
        let index = add_index("t_price_idx", &["price"], false);
        let unique = add_index("t_note_key", &["note"], true);
        let lock = |ops: &[AlterOp]| lock_of(&statements(ops));
        assert_eq!(lock(std::slice::from_ref(&index)), PgLock::Share);
        assert_eq!(lock(&[index.clone(), unique.clone()]), PgLock::Share);
        assert_eq!(
            lock(std::slice::from_ref(&comment)),
            PgLock::ShareUpdateExclusive
        );
        assert_eq!(
            lock(&[comment.clone(), index.clone()]),
            PgLock::ShareRowExclusive
        );
        // Every ALTER TABLE action, DROP INDEX and a rename: nobody else reads or writes.
        for op in [
            add("c", "int", true, ColumnDefault::None),
            AlterOp::DropColumn {
                name: "email".into(),
            },
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            AlterOp::DropIndex {
                name: "t_email_key".into(),
            },
            AlterOp::RenameTable { name: "t2".into() },
            alter(
                "price",
                ColumnPatch {
                    default: expr("1"),
                    ..ColumnPatch::default()
                },
            ),
        ] {
            assert_eq!(
                lock(&[op.clone(), index.clone(), comment.clone()]),
                PgLock::AccessExclusive,
                "{op:?}"
            );
        }
        // Anything else fails closed.
        assert_eq!(lock_of(&[]), PgLock::AccessExclusive);
        assert_eq!(
            lock_of(&["TRUNCATE \"public\".\"t\"".into()]),
            PgLock::AccessExclusive
        );
        assert_eq!(PgLock::Share.mode(), "SHARE");
        assert_eq!(PgLock::ShareRowExclusive.mode(), "SHARE ROW EXCLUSIVE");
        assert_eq!(PgLock::ShareUpdateExclusive.mode(), "SHARE UPDATE EXCLUSIVE");
        assert_eq!(PgLock::AccessExclusive.mode(), "ACCESS EXCLUSIVE");
    }

    /// Gate 1 of #560: a step that reads or rewrites the whole table is noted, with who
    /// waits for it; a change of the catalog alone is not.
    #[test]
    fn long_steps_are_noted_with_who_waits() {
        let notes = |ops: &[AlterOp]| plan(&table(), &ctx(), ops).expect("plan").notes;
        let rewrite = |reason, names: &[&str]| DdlNote::TableRewrite {
            reason,
            names: names.iter().map(|n| n.to_string()).collect(),
        };
        let everyone = DdlNote::TableLocked {
            waits: LockWaits::ReadsAndWrites,
        };
        let writers = DdlNote::TableLocked {
            waits: LockWaits::Writes,
        };
        let retype = |name: &str, new_name: Option<&str>| {
            alter(
                name,
                ColumnPatch {
                    name: new_name.map(Into::into),
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
            )
        };
        assert_eq!(
            notes(&[retype("price", Some("cost"))]),
            [everyone.clone(), rewrite(RewriteReason::TypeChange, &["cost"])]
        );
        let not_null = |nullable| {
            alter(
                "email",
                ColumnPatch {
                    nullable: Some(nullable),
                    ..ColumnPatch::default()
                },
            )
        };
        assert_eq!(
            notes(&[not_null(false)]),
            [everyone.clone(), rewrite(RewriteReason::Nullability, &["email"])]
        );
        // DROP NOT NULL changes the catalog only.
        assert!(notes(&[not_null(true)]).is_empty());
        assert_eq!(
            notes(&[add_index("t_price_idx", &["price"], false)]),
            [writers.clone(), rewrite(RewriteReason::IndexBuild, &["t_price_idx"])]
        );
        // With a comment: still only writers wait.
        assert_eq!(
            notes(&[
                add_index("t_price_idx", &["price"], false),
                alter(
                    "note",
                    ColumnPatch {
                        comment: Some("c".into()),
                        ..ColumnPatch::default()
                    },
                ),
            ]),
            [writers, rewrite(RewriteReason::IndexBuild, &["t_price_idx"])]
        );
        // With an ALTER TABLE, the index is built under ACCESS EXCLUSIVE.
        assert_eq!(
            notes(&[
                add_index("t_price_idx", &["price"], false),
                AlterOp::RenameTable { name: "t2".into() },
            ]),
            [everyone.clone(), rewrite(RewriteReason::IndexBuild, &["t_price_idx"])]
        );
        // Added columns: a constant default or a stable function is stored once; anything
        // else, or a serial type, may be computed for every row.
        for constant in [
            "0", "-1.5", "'x'", "'it''s'::text", "'a'::character varying(10)", "NULL",
            "true", "now()", "CURRENT_TIMESTAMP", " current_date ",
        ] {
            let op = add("c", "text", true, ColumnDefault::Expression(constant.into()));
            assert!(notes(&[op]).is_empty(), "{constant}");
        }
        assert!(notes(&[add("c", "int", true, ColumnDefault::Null)]).is_empty());
        for volatile in ["clock_timestamp()", "random()", "gen_random_uuid()", "1e3", "'a' || 'b'"] {
            let op = add("c", "text", true, ColumnDefault::Expression(volatile.into()));
            assert_eq!(
                notes(&[op]),
                [everyone.clone(), rewrite(RewriteReason::AddedDefault, &["c"])],
                "{volatile}"
            );
        }
        assert_eq!(
            notes(&[add("c", "BigSerial", false, ColumnDefault::None)]),
            [everyone.clone(), rewrite(RewriteReason::AddedDefault, &["c"])]
        );
        // Catalog-only changes: no note.
        for op in [
            AlterOp::DropColumn {
                name: "note".into(),
            },
            AlterOp::RenameTable { name: "t2".into() },
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            add("c", "int", true, ColumnDefault::None),
        ] {
            assert!(notes(std::slice::from_ref(&op)).is_empty(), "{op:?}");
        }
        // All of them at once: one lock note, then each reason in a fixed order.
        assert_eq!(
            notes(&[
                add_index("t_price_idx", &["price"], false),
                add("c", "int", true, ColumnDefault::Expression("random()".into())),
                not_null(false),
                retype("price", None),
            ]),
            [
                everyone,
                rewrite(RewriteReason::TypeChange, &["price"]),
                rewrite(RewriteReason::Nullability, &["email"]),
                rewrite(RewriteReason::AddedDefault, &["c"]),
                rewrite(RewriteReason::IndexBuild, &["t_price_idx"]),
            ]
        );
    }
}
