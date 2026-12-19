//! Structure editing on SQLite: `Session::ddl_context` and `Session::apply_ddl` (plan
//! `2026-12-08-tablemax-structure-editing-01.md`, Task 10). The SQL is written by
//! `ddl::sqlite`, whose module documentation fixes the "Execution protocol" run here.
//!
//! **The context** ([`context_of`]) is the table's `TableInfo` (the code of `table_info`,
//! its identity the schema cookie bound to the file, #790 / #791) and a `SqliteContext`
//! read from `"<schema>".sqlite_schema` (in rowid order: every name, the table's `CREATE`
//! text, its indexes, every view and trigger of the schema), `pragma_table_list`,
//! `sqlite_sequence` and `pragma_foreign_key_list` of every other table, all on one hold
//! of the connection.
//!
//! **The commit** ([`apply`]) runs on one hold of the connection, nothing else on it:
//! 1. checks before anything is sent (`Invalid`): a SQLite context of a table, a
//!    transactional plan with statements, each of a shape the generator writes for this
//!    table and this kind of plan ([`Allowed`], each naming the table, #560: a direct plan
//!    only `ALTER TABLE` of the table, `DROP INDEX` of one of its indexes and `CREATE INDEX
//!    … ON` it; a rebuild also the re-creation of a dependent of the context exactly as the
//!    generator writes it and the drop of a view or trigger re-created in the same plan,
//!    its temporary table, the `sqlite_sequence` copy of its row and `DROP TABLE` of the
//!    table itself — never a pragma, transaction control, `ATTACH`, `VACUUM` or another
//!    table), or exactly the plan of a truncate or drop of the table
//!    (`ddl::table_action::action_of_plan`); no transaction open on the session ([`DDL_TX_OPEN`]);
//!    `writable_schema` off;
//! 2. the pragmas read (`foreign_keys`, `legacy_alter_table`, `busy_timeout`); a rebuild
//!    with foreign keys on turns them off and reads them back (0, or nothing starts);
//!    `legacy_alter_table` off; `busy_timeout` = `ddl::ddl_lock_timeout_secs` (the wait for
//!    another connection's write lock is bounded);
//! 3. `BEGIN IMMEDIATE` (the database's write lock: no other connection changes the schema
//!    until the end), then the file identity of the session's path is read (a `stat`, never
//!    an open: #790; read only now, since another program may replace the file while we
//!    wait for its lock) and the context is read again; both must equal what the plan was
//!    written from (`ddl::plan` is a pure function of the context): otherwise
//!    [`STRUCTURE_CHANGED`], rolled back, nothing run. The AUTOINCREMENT counter is left
//!    out of that comparison (writers move it; the plan copies the `sqlite_sequence` row in
//!    SQL and never reads it). A rebuild is also refused while a TEMP trigger of this
//!    connection is on the table (`temp.sqlite_schema`): the `DROP TABLE` would drop it
//!    without a word, and it is not in the context;
//! 4. each statement prepared alone (`prepare` refuses a second statement), none may
//!    return a row; the first refusal is the outcome `{ applied: false, failed_index }`
//!    (a `RENAME` that fails on a view or trigger that was already broken says so);
//! 5. a rebuild: `PRAGMA "<schema>".foreign_key_check("<t>")` of the table under its
//!    final name (its own keys, self-references included) and of each table whose keys
//!    reference it (`SqliteContext::referenced_by`, checked under the lock): any row fails
//!    the commit, the message naming up to five of them. Targeted, not the whole schema:
//!    an old orphan of an unrelated table does not block the commit, and the check does not
//!    scan every child of the schema under the write lock. A violation that was already
//!    there between these tables does fail it (fails closed);
//! 6. `COMMIT`;
//! 7. on every path: `ROLLBACK` while a transaction is open, then `busy_timeout`,
//!    `legacy_alter_table` and `foreign_keys` set back to what step 2 read (never a fixed
//!    value), each sent again when a late interrupt stops it ([`until_through`], the rule
//!    of `retry`); when one still does not get through the connection is closed (which
//!    rolls back) rather than handed back with other settings: the session is then lost.
//!
//! An interrupt (`canceller()`, `changes_cancel`) stops the running statement: everything
//! is rolled back and the result is `Cancelled`. The user's Cancel (`StatementCancel`) is
//! also checked before `BEGIN`, before each statement, before the foreign key check and
//! before `COMMIT`, since an interrupt that comes while no statement runs stops nothing. Once `COMMIT` went through, the result
//! is the applied outcome whatever came after.
//!
//! A rebuild drops and re-creates every trigger that names the table, those of other
//! tables included: SQLite fires the triggers of one event in an order of its own (the most
//! recently created first, in practice), so the relative order of a re-created trigger
//! and one left in place may change.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension};

use super::{file_identity, map_err, table_info_of};
use crate::driver::cancel::StatementCancel;
use crate::driver::dml;
use crate::driver::retry::{INTERRUPTED_BOUND, INTERRUPTED_PAUSE, OTHER_FAILURES};
use crate::driver::ddl::sqlite::{
    DependentKind, SqliteContext, SqliteDependent, SqliteReference,
};
use crate::driver::ddl::{
    self, DDL_TX_OPEN, DdlContext, DdlPlan, DialectContext, STRUCTURE_CHANGED, StructureOutcome,
};
use crate::driver::sql::{quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};

/// How many rows of `foreign_key_check` a failed rebuild names.
const VIOLATIONS_SHOWN: usize = 5;


fn q(name: &str) -> String {
    quote_ident(Dialect::Sqlite, name)
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// The structure editing context of `schema`.`name` on `c` (see the module docs); `server`:
/// the file identity its `TableInfo::identity` is bound to.
pub(super) fn context_of(
    c: &Connection,
    schema: &str,
    name: &str,
    server: Option<&str>,
) -> AppResult<DdlContext> {
    // SQLite's own tables (`sqlite_schema`, `sqlite_sequence`, `sqlite_stat1`…) are never
    // edited, truncated or dropped (issue #560, gate 5); the generators refuse them too.
    // The `temp` schema is always this connection's own: SQLite has no other session's.
    if name.len() >= 7 && name.as_bytes()[..7].eq_ignore_ascii_case(b"sqlite_") {
        return Err(invalid(format!(
            "{} is an internal table of SQLite: its structure cannot be changed",
            ddl::shown(name)
        )));
    }
    let mut info = table_info_of(c, schema, name)?;
    info.identity = info.identity.map(|t| dml::bind_server(server, &t));
    let s = q(schema);
    type Row = (String, String, String, Option<String>);
    let rows: Vec<Row> = c
        .prepare(&format!(
            "SELECT type, name, tbl_name, sql FROM {s}.sqlite_schema ORDER BY rowid"
        ))
        .map_err(map_err)?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(map_err)?
        .collect::<Result<_, _>>()
        .map_err(map_err)?;
    let mut lite = SqliteContext {
        schema: schema.to_string(),
        ..SqliteContext::default()
    };
    for (ty, n, tbl, sql) in &rows {
        lite.names.push(n.clone());
        match ty.as_str() {
            "table" if n == name => lite.create_sql = sql.clone().unwrap_or_default(),
            "index" if tbl.eq_ignore_ascii_case(name) => lite.dependents.push(SqliteDependent {
                kind: DependentKind::Index,
                name: n.clone(),
                sql: sql.clone(),
            }),
            "view" | "trigger" => lite.dependents.push(SqliteDependent {
                kind: if ty == "view" {
                    DependentKind::View
                } else {
                    DependentKind::Trigger
                },
                name: n.clone(),
                sql: sql.clone(),
            }),
            _ => {}
        }
    }
    lite.table_type = c
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema = ?1 AND name = ?2",
            [schema, name],
            |r| r.get(0),
        )
        .optional()
        .map_err(map_err)?
        .unwrap_or_default();
    lite.virtual_table = lite.table_type == "virtual";
    if rows.iter().any(|r| r.0 == "table" && r.1 == "sqlite_sequence") {
        lite.autoincrement_seq = c
            .query_row(
                &format!("SELECT seq FROM {s}.sqlite_sequence WHERE name = ?1"),
                [name],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_err)?;
    }
    let mut keys = c
        .prepare(
            "SELECT id, \"table\", \"to\" FROM pragma_foreign_key_list(?1, ?2) ORDER BY id, seq",
        )
        .map_err(map_err)?;
    for (ty, n, _, sql) in &rows {
        // A virtual table has no foreign key, and reading it may need its module.
        let virtual_table = sql
            .as_deref()
            .is_some_and(|s| s.trim_start().get(..14).is_some_and(|h| h.eq_ignore_ascii_case("CREATE VIRTUAL")));
        if ty != "table" || virtual_table {
            continue;
        }
        let found: Vec<(i64, String, Option<String>)> = keys
            .query_map([n.as_str(), schema], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(map_err)?
            .collect::<Result<_, _>>()
            .map_err(map_err)?;
        let mut last = None;
        for (id, parent, to) in found {
            if !parent.eq_ignore_ascii_case(name) {
                continue;
            }
            if last != Some(id) {
                last = Some(id);
                lite.referenced_by.push(SqliteReference {
                    table: n.clone(),
                    columns: Vec::new(),
                });
            }
            if let (Some(to), Some(key)) = (to, lite.referenced_by.last_mut()) {
                key.columns.push(to);
            }
        }
    }
    Ok(DdlContext {
        info,
        dialect: DialectContext::Sqlite(lite),
    })
}

/// The checks of step 1 that need no connection.
fn check_plan(ctx: &DdlContext, plan: &DdlPlan) -> AppResult<()> {
    if !matches!(ctx.dialect, DialectContext::Sqlite(_)) {
        return Err(ddl::not_available());
    }
    if ctx.info.kind != ObjectKind::Table {
        return Err(invalid("only the structure of a table can be changed"));
    }
    if !plan.transactional {
        return Err(invalid("a SQLite structure commit is one transaction"));
    }
    if plan.statements.is_empty() {
        return Err(invalid("nothing to change"));
    }
    // A truncate or a drop of this very table (Task 11): accepted only as the exact plan
    // the generator writes for this context, its own allow-list.
    if ddl::table_action::action_of_plan(ctx, plan).is_some() {
        return Ok(());
    }
    let DialectContext::Sqlite(lite) = &ctx.dialect else {
        return Err(ddl::not_available());
    };
    let allowed = Allowed::of(ctx, lite, plan);
    for (i, sql) in plan.statements.iter().enumerate() {
        if let Some(why) = allowed.refusal(sql, plan.rebuild) {
            return Err(invalid(format!("statement {i}: {why}")));
        }
    }
    Ok(())
}

/// The statements `ddl::sqlite::plan` writes for the table of a context, each naming that
/// table (#560 gate 7): the allow-list [`Allowed::refusal`] checks a plan against before
/// anything is sent. Keywords and quoting as the generator writes them.
struct Allowed {
    /// `"<schema>".` of every object name.
    s: String,
    /// `"<schema>"."<table>"`.
    target: String,
    /// `"<table>"`, as `CREATE INDEX … ON` names it.
    bare: String,
    /// `"<schema>"."<the rebuild's temporary table>"` (`ddl::sqlite::temp_name`).
    tmp: String,
    /// The two `sqlite_sequence` statements of a rebuild of an AUTOINCREMENT table.
    seq_delete: String,
    seq_insert: String,
    /// `DROP INDEX` of each index of the table.
    drop_indexes: Vec<String>,
    /// Each dependent re-created by this very plan (its stored SQL, schema-qualified as
    /// the generator writes it), with its `DROP` (views and triggers).
    recreated: Vec<String>,
    drops: Vec<String>,
}

impl Allowed {
    fn of(ctx: &DdlContext, lite: &SqliteContext, plan: &DdlPlan) -> Self {
        let schema = ctx.info.object.schema.as_deref().unwrap_or("main");
        let table = ctx.info.object.name.as_str();
        let s = format!("{}.", q(schema));
        let temp = ddl::sqlite::temp_name(table, &lite.names);
        let sequence = format!("{s}\"sqlite_sequence\"");
        let literal = |text: &str| quote_literal(Dialect::Sqlite, text, false);
        let mut recreated = Vec::new();
        let mut drops = Vec::new();
        for d in &lite.dependents {
            let Some(stored) = d.sql.as_deref() else {
                continue;
            };
            let Ok(text) = ddl::sqlite::recreate(stored, d.kind, &d.name, schema) else {
                continue;
            };
            if !plan.statements.contains(&text) {
                continue;
            }
            match d.kind {
                DependentKind::Trigger => drops.push(format!("DROP TRIGGER {s}{}", q(&d.name))),
                DependentKind::View => drops.push(format!("DROP VIEW {s}{}", q(&d.name))),
                DependentKind::Index => {}
            }
            recreated.push(text);
        }
        Allowed {
            target: format!("{s}{}", q(table)),
            bare: q(table),
            tmp: format!("{s}{}", q(&temp)),
            seq_delete: format!("DELETE FROM {sequence} WHERE name = {}", literal(&temp)),
            seq_insert: format!(
                "INSERT INTO {sequence} (name, seq) SELECT {}, seq FROM {sequence} WHERE name = {}",
                literal(&temp),
                literal(table)
            ),
            drop_indexes: ctx
                .info
                .indexes
                .iter()
                .map(|ix| format!("DROP INDEX {s}{}", q(&ix.name)))
                .collect(),
            recreated,
            drops,
            s,
        }
    }

    /// Why `sql` is not a statement of a plan (`rebuild` or not) for this table; `None`
    /// when it is one.
    fn refusal(&self, sql: &str, rebuild: bool) -> Option<&'static str> {
        let target = &self.target;
        let either = sql.starts_with(&format!("ALTER TABLE {target} "))
            || self.drop_indexes.iter().any(|d| d == sql)
            || self.creates_an_index(sql);
        if either {
            return None;
        }
        if !rebuild {
            return Some("not a statement of a structure commit of this table without rebuild");
        }
        let tmp = &self.tmp;
        let new_table = sql
            .strip_prefix(&format!("CREATE TABLE {tmp}"))
            .is_some_and(|rest| rest.starts_with([' ', '(']));
        let copy = sql.starts_with(&format!("INSERT OR ABORT INTO {tmp} ("))
            && sql.ends_with(&format!(" FROM {target}"));
        let rebuild_only = new_table
            || copy
            || sql == format!("ALTER TABLE {tmp} RENAME TO {}", self.bare)
            || sql == format!("DROP TABLE {target}")
            || sql == self.seq_delete
            || sql == self.seq_insert
            || self.drops.iter().any(|d| d == sql)
            || self.recreated.iter().any(|r| r == sql);
        if rebuild_only {
            None
        } else {
            Some("not a statement of a rebuild of this table")
        }
    }

    /// `CREATE [UNIQUE] INDEX "<schema>"."<name>" ON "<table>" (`…: a new index of this
    /// table (the rest is checked by the server: one statement, columns of the table).
    fn creates_an_index(&self, sql: &str) -> bool {
        let rest = sql
            .strip_prefix("CREATE UNIQUE INDEX ")
            .or_else(|| sql.strip_prefix("CREATE INDEX "));
        let Some(rest) = rest.and_then(|r| r.strip_prefix(self.s.as_str())) else {
            return false;
        };
        let Some(after) = quoted_prefix(rest) else {
            return false;
        };
        after.starts_with(&format!(" ON {} (", self.bare))
    }
}

/// What follows the double-quoted name at the start of `text` (`""` inside it), if it
/// starts with one.
fn quoted_prefix(text: &str) -> Option<&str> {
    text.strip_prefix('"')?;
    let bytes = text.as_bytes();
    let mut i = 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            if bytes.get(i + 1) == Some(&b'"') {
                i += 2;
                continue;
            }
            return Some(&text[i + 1..]);
        }
        i += 1;
    }
    None
}

/// The name the table has once `plan` ran: the target of its last `ALTER TABLE <table>
/// RENAME TO "<name>"`, else its name now.
fn final_name(plan: &DdlPlan, schema: &str, table: &str) -> String {
    let prefix = format!("ALTER TABLE {}.{} RENAME TO ", q(schema), q(table));
    plan.statements
        .iter()
        .rev()
        .find_map(|sql| sql.strip_prefix(&prefix))
        .and_then(unquote)
        .unwrap_or_else(|| table.to_string())
}

/// `"a""b"` → `a"b`; `None` for anything else.
fn unquote(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let name = inner.replace("\"\"", "\"");
    (q(&name) == quoted).then_some(name)
}

fn pragma(c: &Connection, name: &str) -> AppResult<i64> {
    c.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
        .map_err(map_err)
}

/// Runs one statement of the plan: one statement only, and no row may come back.
fn run_one(c: &Connection, sql: &str) -> AppResult<()> {
    let mut stmt = c.prepare(sql).map_err(map_err)?;
    let mut rows = stmt.raw_query();
    match rows.next().map_err(map_err)? {
        Some(_) => Err(AppError::new(
            ErrorKind::Query,
            "the statement returned rows",
        )),
        None => Ok(()),
    }
}

/// `PRAGMA "<schema>".foreign_key_check("<t>")` of each of `tables` (ASCII case ignored,
/// once each): up to [`VIOLATIONS_SHOWN`] rows written out, and how many there are.
fn foreign_key_violations(
    c: &Connection,
    schema: &str,
    tables: &[String],
) -> AppResult<(Vec<String>, usize)> {
    let mut seen: Vec<String> = Vec::new();
    let (mut shown, mut count) = (Vec::new(), 0usize);
    for table in tables {
        if seen.iter().any(|t| t.eq_ignore_ascii_case(table)) {
            continue;
        }
        seen.push(table.clone());
        check_one(c, schema, table, &mut shown, &mut count)?;
    }
    Ok((shown, count))
}

fn check_one(
    c: &Connection,
    schema: &str,
    table: &str,
    shown: &mut Vec<String>,
    count: &mut usize,
) -> AppResult<()> {
    let mut stmt = c
        .prepare(&format!("PRAGMA {}.foreign_key_check({})", q(schema), q(table)))
        .map_err(map_err)?;
    let mut rows = stmt.query([]).map_err(map_err)?;
    while let Some(r) = rows.next().map_err(map_err)? {
        *count += 1;
        if shown.len() < VIOLATIONS_SHOWN {
            let table: String = r.get(0).map_err(map_err)?;
            let rowid: Option<i64> = r.get(1).map_err(map_err)?;
            let parent: String = r.get(2).map_err(map_err)?;
            let row = rowid.map_or_else(|| "a row".to_string(), |id| format!("rowid {id}"));
            shown.push(format!(
                "{} {row} references a missing row of {}",
                ddl::shown(&table),
                ddl::shown(&parent)
            ));
        }
    }
    Ok(())
}

fn not_applied(failed_index: Option<usize>, error: AppError) -> StructureOutcome {
    StructureOutcome {
        applied: false,
        failed_index,
        error: Some(error),
        committed: 0,
    }
}

fn commit_cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "commit cancelled")
}

/// A failure inside the transaction: a cancel stays `Err(Cancelled)` (everything is rolled
/// back by the caller), anything else is an outcome that is not applied.
fn failed(failed_index: Option<usize>, e: AppError) -> AppResult<StructureOutcome> {
    if e.kind == ErrorKind::Cancelled {
        Err(commit_cancelled())
    } else {
        Ok(not_applied(failed_index, e))
    }
}

/// The refusal of a rebuild of a table that a TEMP trigger of this connection is on.
const TEMP_TRIGGER: &str = "a TEMP trigger of this connection is on the table: rebuilding it would drop that trigger; drop it first";

/// Whether a TEMP trigger of this connection is on a table named `table` (its
/// `temp.sqlite_schema.tbl_name` does not say the schema: any one counts).
fn temp_trigger_on(c: &Connection, table: &str) -> AppResult<bool> {
    c.query_row(
        "SELECT EXISTS (SELECT 1 FROM temp.sqlite_schema \
         WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE)",
        [table],
        |r| r.get(0),
    )
    .map_err(map_err)
}

/// A failed `ALTER TABLE … RENAME` that SQLite blames on a view or trigger (SQLite checks
/// every view and trigger of the schema when a table or column is renamed): says that the
/// object was broken before this commit, which is what usually happened.
fn explain_rename_failure(sql: &str, e: AppError) -> AppError {
    let rename = sql.starts_with("ALTER TABLE ") && sql.contains(" RENAME ");
    let blamed = e.message.contains("error in view") || e.message.contains("error in trigger");
    if e.kind == ErrorKind::Query && rename && blamed {
        AppError {
            message: format!(
                "{}\nThat view or trigger is already broken (it names something that no longer exists): fix or drop it, then commit again.",
                e.message
            ),
            ..e
        }
    } else {
        e
    }
}

/// The settings a commit changes, as it found them (step 2).
struct Saved {
    foreign_keys: bool,
    legacy_alter_table: bool,
    busy_timeout: i64,
}

/// `Session::apply_ddl` on `c` (see the module docs). `file`: the path the session opened,
/// whose identity is read again under the write lock. `true` in the second place: the
/// connection must be closed (a transaction or a setting could not be put back).
pub(super) fn apply(
    c: &Connection,
    ctx: &DdlContext,
    plan: &DdlPlan,
    file: &Path,
    cancel: &StatementCancel,
) -> (AppResult<StructureOutcome>, bool) {
    if let Err(e) = check_plan(ctx, plan) {
        return (Err(e), false);
    }
    if cancel.is_requested() {
        return (Err(commit_cancelled()), false);
    }
    if !c.is_autocommit() {
        return (Err(invalid(DDL_TX_OPEN)), false);
    }
    let saved = match read_settings(c) {
        Ok(saved) => saved,
        Err(e) => return (Err(e), false),
    };
    let result = set_and_run(c, ctx, plan, file, &saved, cancel);
    let rolled_back = until_through(|| {
        if !c.is_autocommit() {
            c.execute_batch("ROLLBACK").map_err(map_err)?;
        }
        Ok(())
    });
    // Still inside the transaction, or settings not back: the caller closes the connection
    // (which rolls back) rather than hand the session back as it is.
    let close = rolled_back.is_err() || until_through(|| restore(c, &saved)).is_err();
    (result, close)
}

/// `f` until it succeeds, as `retry::until_through` does for the other engines: an
/// interrupt aimed at the statement before (a late cancel) may stop it, so it is run again
/// for up to [`INTERRUPTED_BOUND`] after the first such refusal; another failure is tried
/// [`OTHER_FAILURES`] times. `Err`: it did not get through.
fn until_through(mut f: impl FnMut() -> AppResult<()>) -> AppResult<()> {
    let mut since: Option<Instant> = None;
    let mut others = 0;
    loop {
        let Err(e) = f() else { return Ok(()) };
        if e.kind == ErrorKind::Cancelled {
            let first = *since.get_or_insert_with(Instant::now);
            if first.elapsed() >= INTERRUPTED_BOUND {
                return Err(e);
            }
            std::thread::sleep(INTERRUPTED_PAUSE);
        } else {
            others += 1;
            if others >= OTHER_FAILURES {
                return Err(e);
            }
        }
    }
}

fn read_settings(c: &Connection) -> AppResult<Saved> {
    if pragma(c, "writable_schema")? != 0 {
        return Err(invalid(
            "writable_schema is on for this connection: turn it off to change a structure",
        ));
    }
    Ok(Saved {
        foreign_keys: pragma(c, "foreign_keys")? != 0,
        legacy_alter_table: pragma(c, "legacy_alter_table")? != 0,
        busy_timeout: pragma(c, "busy_timeout")?,
    })
}

/// Puts back every setting [`set_and_run`] may have changed, the transaction ended.
fn restore(c: &Connection, saved: &Saved) -> AppResult<()> {
    let on = |b: bool| if b { "ON" } else { "OFF" };
    c.execute_batch(&format!(
        "PRAGMA busy_timeout = {}; PRAGMA legacy_alter_table = {}; PRAGMA foreign_keys = {}",
        saved.busy_timeout,
        on(saved.legacy_alter_table),
        on(saved.foreign_keys)
    ))
    .map_err(map_err)?;
    let back = (pragma(c, "foreign_keys")? != 0) == saved.foreign_keys
        && (pragma(c, "legacy_alter_table")? != 0) == saved.legacy_alter_table
        && pragma(c, "busy_timeout")? == saved.busy_timeout;
    if back {
        Ok(())
    } else {
        Err(AppError::new(ErrorKind::Query, "settings not restored"))
    }
}

/// Steps 2 to 6; the caller rolls back and restores.
fn set_and_run(
    c: &Connection,
    ctx: &DdlContext,
    plan: &DdlPlan,
    file: &Path,
    saved: &Saved,
    cancel: &StatementCancel,
) -> AppResult<StructureOutcome> {
    // The user's Cancel, seen between two steps: an interrupt that came while no statement
    // ran stopped nothing. The caller rolls back.
    let stop = || -> AppResult<()> {
        if cancel.is_requested() {
            Err(commit_cancelled())
        } else {
            Ok(())
        }
    };
    if plan.rebuild && saved.foreign_keys {
        c.execute_batch("PRAGMA foreign_keys = OFF").map_err(map_err)?;
        if pragma(c, "foreign_keys")? != 0 {
            return Err(invalid("foreign keys could not be turned off for the rebuild"));
        }
    }
    if saved.legacy_alter_table {
        c.execute_batch("PRAGMA legacy_alter_table = OFF")
            .map_err(map_err)?;
    }
    let wait = Duration::from_secs(ddl::ddl_lock_timeout_secs());
    c.execute_batch(&format!("PRAGMA busy_timeout = {}", wait.as_millis()))
        .map_err(map_err)?;
    stop()?;
    if let Err(e) = c.execute_batch("BEGIN IMMEDIATE").map_err(map_err) {
        let e = if e.code == Some(5) {
            // SQLITE_BUSY: another connection holds the write lock.
            AppError::new(
                ErrorKind::Query,
                format!(
                    "{}\nAnother connection is writing to the database: its lock was not released within {} s.",
                    e.message,
                    wait.as_secs()
                ),
            )
        } else {
            e
        };
        return failed(None, e);
    }
    let schema = ctx.info.object.schema.as_deref().unwrap_or("main");
    let name = ctx.info.object.name.as_str();
    // Under the write lock: a file replaced at the path while we waited for it is seen.
    let server = file_identity(file);
    let mut now = match context_of(c, schema, name, server.as_deref()) {
        Ok(now) => now,
        Err(e) if e.kind == ErrorKind::NotFound => return Err(invalid(STRUCTURE_CHANGED)),
        Err(e) => return failed(None, e),
    };
    if let (DialectContext::Sqlite(now), DialectContext::Sqlite(then)) =
        (&mut now.dialect, &ctx.dialect)
    {
        now.autoincrement_seq = then.autoincrement_seq;
    }
    if now != *ctx {
        return Err(invalid(STRUCTURE_CHANGED));
    }
    if plan.rebuild && schema != "temp" {
        match temp_trigger_on(c, name) {
            Ok(false) => {}
            Ok(true) => return Err(invalid(TEMP_TRIGGER)),
            Err(e) => return failed(None, e),
        }
    }
    for (i, sql) in plan.statements.iter().enumerate() {
        stop()?;
        if let Err(e) = run_one(c, sql) {
            return failed(Some(i), explain_rename_failure(sql, e));
        }
    }
    stop()?;
    if plan.rebuild {
        let DialectContext::Sqlite(lite) = &ctx.dialect else {
            return Err(ddl::not_available());
        };
        let mut tables = vec![final_name(plan, schema, name)];
        tables.extend(
            lite.referenced_by
                .iter()
                .filter(|r| !r.table.eq_ignore_ascii_case(name))
                .map(|r| r.table.clone()),
        );
        let (shown, count) = match foreign_key_violations(c, schema, &tables) {
            Ok(found) => found,
            Err(e) => return failed(None, e),
        };
        if count > 0 {
            let more = count - shown.len();
            let mut message = format!(
                "FOREIGN KEY check failed, nothing was changed: {}",
                shown.join("; ")
            );
            if more > 0 {
                message.push_str(&format!(" (and {more} more)"));
            }
            return Ok(not_applied(None, AppError::new(ErrorKind::Query, message)));
        }
    }
    stop()?;
    match c.execute_batch("COMMIT").map_err(map_err) {
        Ok(()) => Ok(StructureOutcome {
            applied: true,
            failed_index: None,
            error: None,
            committed: 0,
        }),
        // A COMMIT that fails leaves nothing committed (rolled back by the caller).
        Err(e) => failed(None, e),
    }
}
