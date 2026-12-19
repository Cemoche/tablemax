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
//!    transactional plan with statements, each statement starting with a keyword the
//!    generator writes (`CREATE`, `DROP`, `ALTER`, `INSERT`, `DELETE`: never a pragma,
//!    transaction control, `ATTACH` or `VACUUM`); no transaction open on the session
//!    ([`DDL_TX_OPEN`]); `writable_schema` off;
//! 2. the pragmas read (`foreign_keys`, `legacy_alter_table`, `busy_timeout`); a rebuild
//!    with foreign keys on turns them off and reads them back (0, or nothing starts);
//!    `legacy_alter_table` off; `busy_timeout` = `ddl::ddl_lock_timeout_secs` (the wait for
//!    another connection's write lock is bounded);
//! 3. `BEGIN IMMEDIATE` (the database's write lock: no other connection changes the schema
//!    until the end), then the context is read again, the file identity included, and must
//!    equal the one the plan was written from (`ddl::plan` is a pure function of it):
//!    otherwise [`STRUCTURE_CHANGED`], rolled back, nothing run. The AUTOINCREMENT counter
//!    is left out of that comparison (writers move it; the plan copies the
//!    `sqlite_sequence` row in SQL and never reads it);
//! 4. each statement prepared alone (`prepare` refuses a second statement), none may
//!    return a row; the first refusal is the outcome `{ applied: false, failed_index }`;
//! 5. a rebuild: `PRAGMA "<schema>".foreign_key_check`, any row (in any table of the
//!    schema) fails the commit, the message naming up to five of them;
//! 6. `COMMIT`;
//! 7. on every path: `ROLLBACK` while a transaction is open, then `busy_timeout`,
//!    `legacy_alter_table` and `foreign_keys` set back to what step 2 read (never a fixed
//!    value), each sent again when a late interrupt stops it ([`until_through`], the rule
//!    of `retry`); when one still does not get through the connection is closed (which
//!    rolls back) rather than handed back with other settings: the session is then lost.
//!
//! An interrupt (`canceller()`, `changes_cancel`) stops the running statement: everything
//! is rolled back and the result is `Cancelled`. Once `COMMIT` went through, the result
//! is the applied outcome whatever came after.

use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension};

use super::{map_err, table_info_of};
use crate::driver::dml;
use crate::driver::retry::{INTERRUPTED_BOUND, INTERRUPTED_PAUSE, OTHER_FAILURES};
use crate::driver::ddl::sqlite::{
    DependentKind, SqliteContext, SqliteDependent, SqliteReference,
};
use crate::driver::ddl::{
    self, DDL_TX_OPEN, DdlContext, DdlPlan, DialectContext, STRUCTURE_CHANGED, StructureOutcome,
};
use crate::driver::sql::quote_ident;
use crate::driver::{Dialect, ObjectKind};
use crate::error::{AppError, AppResult, ErrorKind};

/// How many rows of `foreign_key_check` a failed rebuild names.
const VIOLATIONS_SHOWN: usize = 5;

/// The first keywords of the statements `ddl::sqlite::plan` writes.
const PLAN_KEYWORDS: [&str; 5] = ["CREATE", "DROP", "ALTER", "INSERT", "DELETE"];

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
    for (i, sql) in plan.statements.iter().enumerate() {
        let word: String = sql
            .trim_start()
            .chars()
            .take_while(char::is_ascii_alphabetic)
            .collect::<String>()
            .to_ascii_uppercase();
        if !PLAN_KEYWORDS.contains(&word.as_str()) {
            return Err(invalid(format!(
                "statement {i}: not a statement of a structure commit"
            )));
        }
    }
    Ok(())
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

/// `PRAGMA "<schema>".foreign_key_check`: up to [`VIOLATIONS_SHOWN`] rows written out,
/// and how many there are.
fn foreign_key_violations(c: &Connection, schema: &str) -> AppResult<(Vec<String>, usize)> {
    let mut stmt = c
        .prepare(&format!("PRAGMA {}.foreign_key_check", q(schema)))
        .map_err(map_err)?;
    let mut rows = stmt.query([]).map_err(map_err)?;
    let (mut shown, mut count) = (Vec::new(), 0usize);
    while let Some(r) = rows.next().map_err(map_err)? {
        count += 1;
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
    Ok((shown, count))
}

fn not_applied(failed_index: Option<usize>, error: AppError) -> StructureOutcome {
    StructureOutcome {
        applied: false,
        failed_index,
        error: Some(error),
        committed: 0,
    }
}

/// A failure inside the transaction: a cancel stays `Err(Cancelled)` (everything is rolled
/// back by the caller), anything else is an outcome that is not applied.
fn failed(failed_index: Option<usize>, e: AppError) -> AppResult<StructureOutcome> {
    if e.kind == ErrorKind::Cancelled {
        Err(AppError::new(ErrorKind::Cancelled, "commit cancelled"))
    } else {
        Ok(not_applied(failed_index, e))
    }
}

/// The settings a commit changes, as it found them (step 2).
struct Saved {
    foreign_keys: bool,
    legacy_alter_table: bool,
    busy_timeout: i64,
}

/// `Session::apply_ddl` on `c` (see the module docs). `server`: the file identity read
/// again now. `Ok(true)` in the second place: the connection must be closed (a transaction
/// or a setting could not be put back).
pub(super) fn apply(
    c: &Connection,
    ctx: &DdlContext,
    plan: &DdlPlan,
    server: Option<&str>,
) -> (AppResult<StructureOutcome>, bool) {
    if let Err(e) = check_plan(ctx, plan) {
        return (Err(e), false);
    }
    if !c.is_autocommit() {
        return (Err(invalid(DDL_TX_OPEN)), false);
    }
    let saved = match read_settings(c) {
        Ok(saved) => saved,
        Err(e) => return (Err(e), false),
    };
    let result = set_and_run(c, ctx, plan, server, &saved);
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
    server: Option<&str>,
    saved: &Saved,
) -> AppResult<StructureOutcome> {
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
    let mut now = match context_of(c, schema, &ctx.info.object.name, server) {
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
    for (i, sql) in plan.statements.iter().enumerate() {
        if let Err(e) = run_one(c, sql) {
            return failed(Some(i), e);
        }
    }
    if plan.rebuild {
        let (shown, count) = match foreign_key_violations(c, schema) {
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
