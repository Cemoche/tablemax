//! Metrics board widget queries (spec `2026-12-08-tablemax-metrics-boards-design.md`,
//! decisions M4 and M7): the read-only barrier below the manager's classifier, as
//! functions on any `&dyn Session` (no trait change).
//!
//! [`run`] does not rely on its caller nor on anything done to the session before. For
//! every query it:
//!
//! 1. **checks the text before anything is sent**: one statement whose first word is a
//!    read of its engine (PostgreSQL `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW`,
//!    `EXPLAIN`; MySQL / MariaDB the same and `DESCRIBE`, `DESC`; SQLite `SELECT`, `WITH`,
//!    `VALUES`), under every reading of the text that `safety::classify` knows (its lexer,
//!    reused: string syntaxes per server setting, PostgreSQL nested comments and dollar
//!    quotes, MySQL executable comments read as code and as comments). Only `;` may
//!    follow a `;`. On MySQL / MariaDB, executable comments and optimizer hints (`/*!`,
//!    `/*M!`, `/*+`, anywhere in the text) and `INTO OUTFILE` / `INTO DUMPFILE` are
//!    refused as well. This stops what a read-only transaction does not: MariaDB
//!    `BEGIN NOT ATOMIC … END` and `IF … END IF` blocks and `CALL` (which can commit and
//!    start a read-write transaction of their own), `DO`, `SET`, `FLUSH`, `HANDLER`,
//!    `SET STATEMENT … FOR`, PostgreSQL `COPY … TO` (a file or a program), `CHECKPOINT`,
//!    `PREPARE`, and SQLite pragmas, `VACUUM INTO` and `ATTACH`. It also keeps SQLite
//!    from compiling a second statement: rusqlite compiles it before refusing it, and some
//!    pragmas act while compiled (`locking_mode`, `hard_heap_limit`, `query_only`).
//! 2. **takes the session's turn**: one sequence at a time per session (a lock keyed by
//!    the session), so two calls never interleave their statements (on PostgreSQL the
//!    driver pipelines concurrent calls, and a query could land after another call's
//!    `ROLLBACK`, outside any transaction).
//! 3. **sends its settings around the query**, and nothing else when one is refused:
//!    - PostgreSQL: `BEGIN READ ONLY`, then one `SELECT set_config(…, true)` that sets the
//!      time limit (`statement_timeout`) and an idle limit
//!      (`idle_in_transaction_session_timeout`, at least [`IDLE_LIMIT_FLOOR`]) for this
//!      transaction only, then the query, then `ROLLBACK`. Nothing is set at session
//!      level: behind a transaction-pooling proxy (PgBouncer, Supavisor) a session
//!      setting would reach other clients. The `SELECT` takes the transaction's first
//!      snapshot, after which PostgreSQL refuses to make it read-write.
//!    - MySQL / MariaDB: `SET SESSION max_execution_time` (MariaDB `max_statement_time`)
//!      and `SET SESSION TRANSACTION READ ONLY`, then `START TRANSACTION READ ONLY`, the
//!      query and `ROLLBACK AND NO CHAIN NO RELEASE` ([`MYSQL_ROLLBACK`]: neither a new
//!      transaction nor a closed session, whatever the session's `completion_type`).
//!      `ROLLBACK` does not undo session variables and a stored function can set them, so
//!      they are sent before every query.
//!    - SQLite: `PRAGMA query_only = ON` (it stops data writes), then the query.
//! 4. **always ends the transaction**: `ROLLBACK` after a success, an error, a cancel or a
//!    failed `BEGIN`. A `ROLLBACK` that a late cancel refused is sent again for up to
//!    [`ROLLBACK_BOUND`] (another failure: once more); if it still fails, or the whole of
//!    it gets no reply within [`ROLLBACK_TIMEOUT`] (a stalled link), the session is closed
//!    (within the same bound) and the call returns `ConnectionLost`. [`run_marked`] tells
//!    its caller when the query has returned, so the caller's cancel is no longer sent at
//!    the `ROLLBACK`.
//!
//! Known limits (the manager classifies every widget query with `safety::classify` before
//! it gets here, and its list of built-in functions with side effects,
//! `safety/side_effects.rs`, covers most of them; it is not reused here on purpose: this
//! layer stays a barrier that is tested on its own against the databases):
//! - locks that outlive `ROLLBACK`: PostgreSQL session advisory locks
//!   (`pg_advisory_lock`), MySQL / MariaDB `GET_LOCK`;
//! - PostgreSQL functions that act outside the transaction and are allowed in a read-only
//!   one: `pg_logical_emit_message(false, …)`, `pg_reload_conf()`, `pg_stat_reset()`,
//!   `pg_terminate_backend()`…, and reading server files (`pg_read_file`, with the rights);
//! - user-defined functions: their data writes fail in the read-only transaction, but on
//!   MySQL / MariaDB they can change session variables (sent again before the next query);
//! - a MySQL / MariaDB proxy that multiplexes connections could send the two `SET SESSION`
//!   and the query to different servers (not verified);
//! - a dropped [`run`] future leaves its transaction open: PostgreSQL ends the session at
//!   the idle limit; MySQL / MariaDB keep it until the next query (whose
//!   `START TRANSACTION` ends it) or the server's `wait_timeout`; SQLite opens none;
//! - SQLite has no server-side time limit (the manager's backstop cancels), and a long
//!   read in rollback-journal mode holds a lock that blocks other connections' writes.
//!
//! Every text sent besides the query is built from integers, never from the interface.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use super::{Dialect, Session, StatementOutcome};
use crate::boards::{MAX_WIDGET_ROWS, NOT_A_READ, WIDGET_TIMEOUT_SECS};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::safety;

/// Server-side time limit of a widget query (`boards::WIDGET_TIMEOUT_SECS`).
pub const WIDGET_TIMEOUT: Duration = Duration::from_secs(WIDGET_TIMEOUT_SECS);

/// Shortest PostgreSQL idle-in-transaction limit: a slow client between two of `run`'s
/// own statements must never trip it.
pub const IDLE_LIMIT_FLOOR: Duration = Duration::from_secs(5);

/// MySQL / MariaDB: a widget query holding an executable comment or an optimizer hint.
pub const NO_EXECUTABLE_COMMENTS: &str =
    "a widget query cannot hold executable comments or optimizer hints (/*! */, /*+ */)";

/// An engine this module has no read-only rules for.
pub const ENGINE_NOT_SUPPORTED: &str = "widget queries are not supported on this engine";

/// How long the `ROLLBACK` that ends a run may go without a reply before the session is
/// given up (and how long its close may take then): the manager's cancel timeout. A
/// `ROLLBACK` of a read-only transaction answers at once on a working link, like a cancel;
/// the widget's time limit is for the query, and would let a stalled link hold the board
/// session's turn (and every other widget of the board behind it) as long again (#821).
pub const ROLLBACK_TIMEOUT: Duration = crate::manager::CANCEL_TIMEOUT;

/// Start of the error of a run whose transaction could not be ended.
const ROLLBACK_FAILED: &str = "the read-only transaction could not be rolled back";

/// How long [`rollback`] keeps sending `ROLLBACK` while the server refuses it as
/// cancelled. A cancel signal that reaches the backend while it waits for the next
/// command is discarded; a `ROLLBACK` is refused (PostgreSQL 57014, MySQL / MariaDB 1317)
/// only when the signal is delivered while that `ROLLBACK` runs, and the transaction then
/// stays open on a link that works. Cancels aimed at the query can do that several times
/// in a row (#676, #688): up to PostgreSQL 17 one cancel request signals the backend
/// twice (its pid, then its process group), requests sent just before the query returned
/// are still on their way, and the user may press Stop again. A time bound, not a count:
/// what refuses a `ROLLBACK` is requests in flight, which a pause lets arrive and die.
pub const ROLLBACK_BOUND: Duration = Duration::from_secs(2);

/// Pause after a `ROLLBACK` refused as cancelled, before the next one.
const ROLLBACK_PAUSE: Duration = Duration::from_millis(10);

/// Other failures of `ROLLBACK` (the link still up) tried before the session is closed.
const ROLLBACK_OTHER_FAILURES: usize = 2;

/// MySQL / MariaDB: a plain `ROLLBACK` follows the session's `completion_type`, which can
/// open a new transaction at once (`CHAIN`) or close the session (`RELEASE`); this one
/// does neither, whatever the session says (#820).
pub const MYSQL_ROLLBACK: &str = "ROLLBACK AND NO CHAIN NO RELEASE";

/// What `run` sends around a widget query on one engine.
struct Guard {
    /// First, outside any transaction (session settings).
    session: Vec<String>,
    /// Opens the read-only transaction; `None`: no transaction (SQLite).
    begin: Option<&'static str>,
    /// Right after `begin`, inside the transaction.
    local: Vec<String>,
    /// Ends the transaction (unused without `begin`).
    end: &'static str,
}

fn guard(s: &dyn Session, timeout: Duration) -> AppResult<Guard> {
    let ms = limit_ms(timeout);
    Ok(match s.dialect() {
        Dialect::Postgres => Guard {
            session: vec![],
            begin: Some("BEGIN READ ONLY"),
            local: vec![format!(
                "SELECT set_config('statement_timeout', '{ms}ms', true), \
                 set_config('idle_in_transaction_session_timeout', '{}ms', true)",
                limit_ms(timeout.max(IDLE_LIMIT_FLOOR))
            )],
            end: "ROLLBACK",
        },
        Dialect::MySql => {
            let limit = if s.server_version().contains("MariaDB") {
                format!("SET SESSION max_statement_time = {}", seconds(ms))
            } else {
                format!("SET SESSION max_execution_time = {ms}")
            };
            Guard {
                session: vec![limit, "SET SESSION TRANSACTION READ ONLY".into()],
                begin: Some("START TRANSACTION READ ONLY"),
                local: vec![],
                end: MYSQL_ROLLBACK,
            }
        }
        Dialect::Sqlite => Guard {
            session: vec!["PRAGMA query_only = ON".into()],
            begin: None,
            local: vec![],
            end: "",
        },
        Dialect::SqlServer | Dialect::ClickHouse => {
            return Err(AppError::new(ErrorKind::Invalid, ENGINE_NOT_SUPPORTED));
        }
    })
}

/// Milliseconds, never 0 (which every engine reads as "no limit"), at most what each
/// engine accepts.
fn limit_ms(timeout: Duration) -> u128 {
    timeout.as_millis().clamp(1, i32::MAX as u128)
}

/// `ms` as decimal seconds without trailing zeros: `30`, `1.5`, `0.001`.
fn seconds(ms: u128) -> String {
    let (whole, frac) = (ms / 1000, ms % 1000);
    if frac == 0 {
        whole.to_string()
    } else {
        let frac = format!("{frac:03}");
        format!("{whole}.{}", frac.trim_end_matches('0'))
    }
}

/// First words of a widget statement, per engine (see the module docs).
fn first_keywords(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => &["SELECT", "WITH", "VALUES", "TABLE", "SHOW", "EXPLAIN"],
        Dialect::MySql => &[
            "SELECT", "WITH", "VALUES", "TABLE", "SHOW", "EXPLAIN", "DESCRIBE", "DESC",
        ],
        Dialect::Sqlite => &["SELECT", "WITH", "VALUES"],
        Dialect::SqlServer | Dialect::ClickHouse => &[],
    }
}

/// Words that make a read write a file on the server (MySQL `SELECT … INTO OUTFILE`).
fn banned_words(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::MySql => &["OUTFILE", "DUMPFILE"],
        Dialect::Postgres | Dialect::Sqlite => &[],
        // No widget statement runs there ([`first_keywords`] is empty): the task that adds
        // one lists its file-writing words here (ClickHouse has `INTO OUTFILE`).
        Dialect::SqlServer | Dialect::ClickHouse => &[],
    }
}

/// Step 1 of [`run`]: `Invalid` when `sql` is not one read statement of its engine. Also
/// part of `boards::widget_sql_problem`, so a board save refuses what `run` would.
pub(crate) fn check_statement(dialect: Dialect, sql: &str) -> AppResult<()> {
    if dialect == Dialect::MySql
        && ["/*!", "/*M!", "/*m!", "/*+"]
            .iter()
            .any(|code| sql.contains(code))
    {
        return Err(AppError::new(ErrorKind::Invalid, NO_EXECUTABLE_COMMENTS));
    }
    if safety::one_statement_starting_with(
        dialect,
        sql,
        first_keywords(dialect),
        banned_words(dialect),
    ) {
        Ok(())
    } else {
        Err(AppError::new(ErrorKind::Invalid, NOT_A_READ))
    }
}

type TurnLock = Arc<tokio::sync::Mutex<()>>;

/// One lock per live session, keyed by its address; an entry is dropped when its last
/// user lets go.
static TURNS: LazyLock<Mutex<HashMap<usize, TurnLock>>> = LazyLock::new(Default::default);

fn turn_key(s: &dyn Session) -> usize {
    std::ptr::from_ref(s).cast::<()>() as usize
}

/// The session's turn, held from the first statement of a sequence to its `ROLLBACK`.
struct Turn {
    key: usize,
    lock: Option<TurnLock>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl Turn {
    async fn take(s: &dyn Session) -> Turn {
        let key = turn_key(s);
        let lock = TURNS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key)
            .or_default()
            .clone();
        let guard = lock.clone().lock_owned().await;
        Turn {
            key,
            lock: Some(lock),
            guard: Some(guard),
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.guard.take();
        let mut turns = TURNS.lock().unwrap_or_else(|e| e.into_inner());
        // Nobody else holds or waits for it: only the map's reference and ours are left.
        if self.lock.take().is_some_and(|l| Arc::strong_count(&l) == 2) {
            turns.remove(&self.key);
        }
    }
}

/// Checks, once, that the session accepts every setting `run` sends (all of it but the
/// query), so a board session fails when it opens rather than at its first widget. `run`
/// does not depend on it.
pub async fn prepare(s: &dyn Session, timeout: Duration) -> AppResult<()> {
    let plan = guard(s, timeout)?;
    let _turn = Turn::take(s).await;
    sequence(s, &plan, None, &AtomicBool::new(true))
        .await
        .map(|_| ())
}

/// Runs one widget query under the read-only rules of its engine (see the module docs),
/// with `timeout` as the server-side limit. The rows are cut at `MAX_WIDGET_ROWS`
/// (`truncated`); a widget never reports `rows_affected`.
pub async fn run(s: &dyn Session, sql: &str, timeout: Duration) -> AppResult<StatementOutcome> {
    run_marked(s, sql, timeout, &AtomicBool::new(true)).await
}

/// [`run`], clearing `running` once the query has returned and before the `ROLLBACK`
/// (whatever the query did): the caller's flag for "a statement runs that a cancel may
/// target". A cancel sent after that could only reach the `ROLLBACK` and refuse it, so
/// the manager stops re-sending its cancel there (#688).
pub async fn run_marked(
    s: &dyn Session,
    sql: &str,
    timeout: Duration,
    running: &AtomicBool,
) -> AppResult<StatementOutcome> {
    let plan = guard(s, timeout)?;
    check_statement(s.dialect(), sql)?;
    let _turn = Turn::take(s).await;
    match sequence(s, &plan, Some(sql), running).await? {
        Some(out) => Ok(widget_outcome(out)),
        None => Err(AppError::new(ErrorKind::Query, "no outcome")),
    }
}

async fn sequence(
    s: &dyn Session,
    plan: &Guard,
    sql: Option<&str>,
    running: &AtomicBool,
) -> AppResult<Option<StatementOutcome>> {
    for text in &plan.session {
        s.execute(text).await?;
    }
    let Some(begin) = plan.begin else {
        return query(s, sql).await;
    };
    let out = in_transaction(s, begin, &plan.local, sql).await;
    running.store(false, Ordering::SeqCst);
    // Also after a failed BEGIN: the server may have opened the transaction anyway.
    let ended = tokio::time::timeout(ROLLBACK_TIMEOUT, rollback(s, plan.end))
        .await
        .unwrap_or_else(|_| {
            Err(AppError::new(
                ErrorKind::ConnectionLost,
                format!(
                    "{ROLLBACK_FAILED}: no reply within {} s",
                    ROLLBACK_TIMEOUT.as_secs()
                ),
            ))
        });
    if let Err(e) = ended {
        // Never kept in an unknown transaction state: the server rolls back on disconnect,
        // and `ConnectionLost` makes the board open a new session. The link that held the `ROLLBACK` can hold the close too (MySQL waits for the
        // server to read its quit): bounded the same way. A driver marks its session lost
        // as its close starts, so a close given up still leaves the session lost.
        let _ = tokio::time::timeout(ROLLBACK_TIMEOUT, s.close()).await;
        return Err(e);
    }
    out
}

async fn in_transaction(
    s: &dyn Session,
    begin: &str,
    local: &[String],
    sql: Option<&str>,
) -> AppResult<Option<StatementOutcome>> {
    s.execute(begin).await?;
    for text in local {
        s.execute(text).await?;
    }
    query(s, sql).await
}

async fn query(s: &dyn Session, sql: Option<&str>) -> AppResult<Option<StatementOutcome>> {
    match sql {
        Some(sql) => s.execute(sql).await.map(Some),
        None => Ok(None),
    }
}

/// Ends the transaction. A `ROLLBACK` refused as cancelled left it open on a working link:
/// sent again after [`ROLLBACK_PAUSE`] until it gets through, for up to
/// [`ROLLBACK_BOUND`]. Any other failure is tried [`ROLLBACK_OTHER_FAILURES`] times; a lost
/// link is not retried. `ConnectionLost` when the transaction could not be ended: the
/// caller then closes the session. An answered `ROLLBACK` always ends the transaction
/// (PostgreSQL answers it with ReadyForQuery `I`, MySQL / MariaDB clear
/// `SERVER_STATUS_IN_TRANS`), so nothing more is checked after it.
async fn rollback(s: &dyn Session, end: &str) -> AppResult<()> {
    let deadline = tokio::time::Instant::now() + ROLLBACK_BOUND;
    let mut failures = 0;
    let last = loop {
        let e = match s.execute(end).await {
            Ok(_) => return Ok(()),
            Err(e) => e,
        };
        match e.kind {
            ErrorKind::ConnectionLost => break e,
            ErrorKind::Cancelled if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(ROLLBACK_PAUSE).await;
            }
            ErrorKind::Cancelled => break e,
            _ => {
                failures += 1;
                if failures == ROLLBACK_OTHER_FAILURES {
                    break e;
                }
            }
        }
    };
    Err(AppError::new(
        ErrorKind::ConnectionLost,
        format!("{ROLLBACK_FAILED}: {}", last.message),
    ))
}

/// A widget gets exactly one result set: the first. Its allow-list already refuses
/// `CALL`, the one statement that sends several (#36); nothing past `result` is kept.
fn widget_outcome(mut out: StatementOutcome) -> StatementOutcome {
    if let Some(set) = out.result.as_mut()
        && set.rows.len() > MAX_WIDGET_ROWS
    {
        set.rows.truncate(MAX_WIDGET_ROWS);
        set.truncated = true;
    }
    out.rows_affected = None;
    out.more.clear();
    out.sets_dropped = 0;
    out
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;

    use super::*;
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::meta::TableInfo;
    use crate::driver::query::Statement;
    use crate::driver::{
        Canceller, ColumnMeta, DbObject, ObjectRef, ResultSet, RowCount, SessionBase,
    };
    use crate::value::CellValue;

    type Reply = Box<dyn Fn(&str) -> AppResult<StatementOutcome> + Send + Sync>;

    /// Records every text sent to `execute` (and `close` as `"<close>"`); answers through
    /// `reply`, which sees each text in turn. Every call yields first, as a real driver
    /// does, so concurrent callers interleave unless something keeps them apart.
    struct Recorder {
        dialect: Dialect,
        version: &'static str,
        log: Mutex<Vec<String>>,
        reply: Reply,
        /// Texts that never get a reply, as on a stalled link (`"<close>"`: `close`).
        stalls: Vec<&'static str>,
    }

    impl Recorder {
        fn new(dialect: Dialect, version: &'static str) -> Self {
            Self::replying(dialect, version, |_| Ok(no_rows()))
        }

        fn replying(
            dialect: Dialect,
            version: &'static str,
            reply: impl Fn(&str) -> AppResult<StatementOutcome> + Send + Sync + 'static,
        ) -> Self {
            Self {
                dialect,
                version,
                log: Mutex::new(Vec::new()),
                reply: Box::new(reply),
                stalls: Vec::new(),
            }
        }

        /// Answers `query` with `rows(n)`, everything else with no rows.
        fn answering(engine: (Dialect, &'static str), query: &'static str, n: usize) -> Self {
            Self::replying(engine.0, engine.1, move |sql| {
                Ok(if sql == query {
                    rows(n, false)
                } else {
                    no_rows()
                })
            })
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    fn no_rows() -> StatementOutcome {
        StatementOutcome {
            result: None,
            rows_affected: Some(0),
            elapsed_ms: 1,
            ..Default::default()
        }
    }

    fn rows(n: usize, truncated: bool) -> StatementOutcome {
        StatementOutcome {
            result: Some(ResultSet {
                columns: vec![ColumnMeta {
                    name: "n".into(),
                    type_name: "int".into(),
                }],
                rows: (0..n).map(|i| vec![CellValue::Int(i as i64)]).collect(),
                truncated,
            }),
            rows_affected: None,
            elapsed_ms: 7,
            ..Default::default()
        }
    }

    fn err(kind: ErrorKind) -> AppError {
        AppError::new(kind, "boom")
    }

    struct NoCancel;

    #[async_trait]
    impl Canceller for NoCancel {
        async fn cancel(&self) -> AppResult<()> {
            Ok(())
        }
    }

    fn stub() -> AppError {
        AppError::new(ErrorKind::Invalid, "stub")
    }

    #[async_trait]
    impl SessionBase for Recorder {
        fn server_version(&self) -> String {
            self.version.into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Err(stub())
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Err(stub())
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Err(stub())
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NoCancel)
        }
        async fn close(&self) -> AppResult<()> {
            self.log.lock().unwrap().push("<close>".into());
            if self.stalls.contains(&"<close>") {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Err(stub())
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Err(stub())
        }
    }

    #[async_trait]
    impl Session for Recorder {
        fn dialect(&self) -> Dialect {
            self.dialect
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(stub())
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(stub())
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(stub())
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            Err(stub())
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            Err(stub())
        }
        async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
            tokio::task::yield_now().await;
            self.log.lock().unwrap().push(sql.to_string());
            if self.stalls.contains(&sql) {
                std::future::pending::<()>().await;
            }
            (self.reply)(sql)
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Err(stub())
        }
    }

    const PG: (Dialect, &str) = (Dialect::Postgres, "PostgreSQL 17.2");
    const MYSQL: (Dialect, &str) = (Dialect::MySql, "8.4.3");
    const MARIADB: (Dialect, &str) = (Dialect::MySql, "11.4.4-MariaDB-ubu2404");
    const SQLITE: (Dialect, &str) = (Dialect::Sqlite, "3.46.0");

    const PG_LOCAL_30S: &str = "SELECT set_config('statement_timeout', '30000ms', true), \
                                set_config('idle_in_transaction_session_timeout', '30000ms', true)";

    /// Everything `run` sends before the query, per engine, for `WIDGET_TIMEOUT`.
    fn before_query(engine: (Dialect, &str)) -> Vec<&'static str> {
        match engine {
            PG => vec!["BEGIN READ ONLY", PG_LOCAL_30S],
            MYSQL => vec![
                "SET SESSION max_execution_time = 30000",
                "SET SESSION TRANSACTION READ ONLY",
                "START TRANSACTION READ ONLY",
            ],
            MARIADB => vec![
                "SET SESSION max_statement_time = 30",
                "SET SESSION TRANSACTION READ ONLY",
                "START TRANSACTION READ ONLY",
            ],
            _ => vec!["PRAGMA query_only = ON"],
        }
    }

    /// What ends the transaction: MySQL / MariaDB whatever the session's
    /// `completion_type` (#820); PostgreSQL has no such setting.
    fn end(engine: (Dialect, &str)) -> &'static str {
        match engine {
            PG => "ROLLBACK",
            _ => "ROLLBACK AND NO CHAIN NO RELEASE",
        }
    }

    /// The whole log of a run of `q` that reached its end.
    fn full_run(engine: (Dialect, &str), q: &'static str) -> Vec<&'static str> {
        let mut log = before_query(engine);
        log.push(q);
        if engine != SQLITE {
            log.push(end(engine));
        }
        log
    }

    #[test]
    fn widget_timeout_is_the_shared_limit() {
        assert_eq!(WIDGET_TIMEOUT, Duration::from_secs(30));
    }

    /// `prepare` sends what `run` sends, without a query.
    #[tokio::test]
    async fn prepare_statements_per_dialect() {
        for engine in [PG, MYSQL, MARIADB, SQLITE] {
            let s = Recorder::new(engine.0, engine.1);
            prepare(&s, WIDGET_TIMEOUT).await.unwrap();
            let mut expected = before_query(engine);
            if engine != SQLITE {
                expected.push(end(engine));
            }
            assert_eq!(s.log(), expected, "{}", engine.1);
        }
        // 1.5 s: milliseconds, MariaDB seconds with a fraction, PostgreSQL's idle limit
        // never under its floor.
        let cases: [((Dialect, &str), &str); 3] = [
            (
                PG,
                "SELECT set_config('statement_timeout', '1500ms', true), \
                 set_config('idle_in_transaction_session_timeout', '5000ms', true)",
            ),
            (MYSQL, "SET SESSION max_execution_time = 1500"),
            (MARIADB, "SET SESSION max_statement_time = 1.5"),
        ];
        for (engine, limit) in cases {
            let s = Recorder::new(engine.0, engine.1);
            prepare(&s, Duration::from_millis(1500)).await.unwrap();
            assert!(s.log().iter().any(|t| t == limit), "{:?}", s.log());
        }
    }

    /// Every engine reads a zero limit as "no limit": the shortest one sent is 1 ms.
    #[tokio::test]
    async fn prepare_never_sends_a_zero_limit() {
        let s = Recorder::new(PG.0, PG.1);
        prepare(&s, Duration::from_micros(10)).await.unwrap();
        assert!(s.log()[1].contains("'statement_timeout', '1ms'"), "{:?}", s.log());
        let s = Recorder::new(MARIADB.0, MARIADB.1);
        prepare(&s, Duration::ZERO).await.unwrap();
        assert_eq!(s.log()[0], "SET SESSION max_statement_time = 0.001");
    }

    /// No session setting is ever sent on PostgreSQL: everything is local to the
    /// transaction (`set_config(…, true)`), so nothing outlives it on a pooled connection.
    #[tokio::test]
    async fn postgres_sets_nothing_at_session_level() {
        let s = Recorder::answering(PG, "SELECT 1", 1);
        run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
        let log = s.log();
        assert_eq!(log, full_run(PG, "SELECT 1"));
        assert!(!log.iter().any(|t| t.starts_with("SET")), "{log:?}");
    }

    #[tokio::test]
    async fn run_wraps_in_a_read_only_transaction_and_always_rolls_back() {
        for engine in [PG, MYSQL, MARIADB] {
            let q = "SELECT count(*) FROM t";
            let s = Recorder::answering(engine, q, 1);
            let out = run(&s, q, WIDGET_TIMEOUT).await.unwrap();
            assert_eq!(s.log(), full_run(engine, q), "{}", engine.1);
            assert_eq!(out.result.unwrap().rows.len(), 1);
            assert_eq!(out.rows_affected, None);
            assert_eq!(out.elapsed_ms, 7, "the query's own time");

            // The query fails (a writing function, a division by zero) or is cancelled
            // (user cancel, server time limit): rolled back all the same, error kept.
            for kind in [ErrorKind::Query, ErrorKind::Cancelled] {
                let s = Recorder::replying(engine.0, engine.1, move |sql| {
                    if sql == q {
                        Err(err(kind))
                    } else {
                        Ok(no_rows())
                    }
                });
                let e = run(&s, q, WIDGET_TIMEOUT).await.unwrap_err();
                assert_eq!(e.kind, kind, "{}", engine.1);
                assert_eq!(s.log(), full_run(engine, q), "{} {kind:?}", engine.1);
            }
        }
    }

    /// The settings go with every query, not once per session: whatever changed them in
    /// between (a stored function, another statement) is overridden.
    #[tokio::test]
    async fn settings_are_sent_before_every_query() {
        for engine in [PG, MYSQL, MARIADB, SQLITE] {
            let s = Recorder::answering(engine, "SELECT 1", 1);
            for _ in 0..2 {
                run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
            }
            let once = full_run(engine, "SELECT 1");
            assert_eq!(s.log(), [once.clone(), once].concat(), "{}", engine.1);
        }
    }

    /// Two calls on one session never interleave their statements: on PostgreSQL the
    /// second call's query could otherwise land after the first call's `ROLLBACK`.
    #[tokio::test]
    async fn concurrent_runs_do_not_interleave() {
        for engine in [PG, MYSQL, MARIADB, SQLITE] {
            let s = Recorder::new(engine.0, engine.1);
            let (a, b) = tokio::join!(
                run(&s, "SELECT 1", WIDGET_TIMEOUT),
                run(&s, "SELECT 2", WIDGET_TIMEOUT),
            );
            a.unwrap();
            b.unwrap();
            let log = s.log();
            let one = full_run(engine, "SELECT 1");
            let two = full_run(engine, "SELECT 2");
            let in_order = [one.clone(), two.clone()].concat();
            let reversed = [two, one].concat();
            assert!(log == in_order || log == reversed, "{}: {log:?}", engine.1);
        }
    }

    /// The lock of a session is forgotten once nobody holds it.
    /// Whatever a session answers, a widget gets one result set (#36).
    #[tokio::test]
    async fn a_widget_gets_only_the_first_result_set() {
        let q = "SELECT 1";
        let s = Recorder::replying(MYSQL.0, MYSQL.1, move |sql| {
            Ok(if sql == q {
                StatementOutcome {
                    more: vec![rows(2, false).result.unwrap()],
                    sets_dropped: 3,
                    ..rows(1, false)
                }
            } else {
                no_rows()
            })
        });
        let out = run(&s, q, WIDGET_TIMEOUT).await.unwrap();
        assert_eq!(out.result.unwrap().rows.len(), 1);
        assert!(out.more.is_empty());
        assert_eq!(out.sets_dropped, 0);
    }

    #[tokio::test]
    async fn turns_are_forgotten_after_use() {
        let s = Recorder::new(SQLITE.0, SQLITE.1);
        run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
        let key = turn_key(&s);
        assert!(!TURNS.lock().unwrap().contains_key(&key));
    }

    /// A session that was never prepared gets the same rules: `run` needs nothing else.
    #[tokio::test]
    async fn run_does_not_need_prepare() {
        for engine in [PG, MYSQL, MARIADB, SQLITE] {
            let s = Recorder::answering(engine, "SELECT 1", 1);
            run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
            assert_eq!(s.log(), full_run(engine, "SELECT 1"), "{}", engine.1);
        }
    }

    /// A setting refused: the query is not sent. Outside a transaction nothing else is
    /// sent; inside one, `ROLLBACK` still is.
    #[tokio::test]
    async fn refused_setting_never_sends_the_query() {
        for engine in [MYSQL, SQLITE] {
            let first = before_query(engine)[0];
            let s = Recorder::replying(engine.0, engine.1, move |sql| {
                if sql == first {
                    Err(err(ErrorKind::Query))
                } else {
                    Ok(no_rows())
                }
            });
            let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Query);
            assert_eq!(s.log(), [first], "{}", engine.1);
        }
        let s = Recorder::replying(PG.0, PG.1, |sql| {
            if sql.starts_with("SELECT set_config") {
                Err(err(ErrorKind::Query))
            } else {
                Ok(no_rows())
            }
        });
        run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(s.log(), ["BEGIN READ ONLY", PG_LOCAL_30S, "ROLLBACK"]);
    }

    /// No transaction, no query: the widget's SQL never runs outside a read-only
    /// transaction. `ROLLBACK` is still sent in case the server half-opened one.
    #[tokio::test]
    async fn failed_begin_never_sends_the_query() {
        for engine in [PG, MYSQL] {
            let s = Recorder::replying(engine.0, engine.1, |sql| {
                if sql.ends_with("READ ONLY") && !sql.starts_with("SET") {
                    Err(err(ErrorKind::Cancelled))
                } else {
                    Ok(no_rows())
                }
            });
            let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            let log = s.log();
            assert!(!log.iter().any(|t| t == "SELECT 1"), "{log:?}");
            assert_eq!(log.last().map(String::as_str), Some(end(engine)));
        }
    }

    /// SQLite: `query_only` is turned on again before every query, which runs alone.
    #[tokio::test]
    async fn sqlite_turns_query_only_on_before_every_query() {
        let s = Recorder::answering(SQLITE, "SELECT 1", 2);
        let out = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
        assert_eq!(s.log(), ["PRAGMA query_only = ON", "SELECT 1"]);
        assert_eq!(out.result.unwrap().rows.len(), 2);
        assert_eq!(out.rows_affected, None);
    }

    /// What reaches no engine at all: refused before the lock, the settings or the query.
    fn refused_everywhere() -> Vec<&'static str> {
        vec![
            "",
            "-- only a comment",
            "/* unterminated SELECT 1",
            "(SELECT 1)",
            "SELECTX 1",
            "INSERT INTO t VALUES (1)",
            "UPDATE t SET a = 1",
            "DELETE FROM t",
            "CREATE TABLE x (a int)",
            "DROP TABLE t",
            "CALL p()",
            "SET x = 1",
            "BEGIN",
            "COMMIT",
            "SELECT 1; SELECT 2",
            "SELECT 1; DELETE FROM t",
            "SELECT 1 /* ; */ ; -- x\n DELETE FROM t",
            "SELECT 1\0",
        ]
    }

    #[tokio::test]
    async fn statements_are_checked_before_anything_is_sent() {
        let refused: [((Dialect, &str), Vec<&str>); 4] = [
            (
                PG,
                vec![
                    "COPY (SELECT 1) TO '/tmp/f'",
                    "COPY t TO PROGRAM 'cat > /tmp/f'",
                    "CHECKPOINT",
                    "PREPARE q AS SELECT 1",
                    "PREPARE TRANSACTION 'x'",
                    "DO $$ BEGIN END $$",
                    "SET TRANSACTION READ WRITE",
                    "LISTEN x",
                    "VACUUM",
                    "LOCK TABLE t",
                    "/* /* */ SELECT 1 */ CALL p()",
                    "SELECT $$;$$; CALL p()",
                ],
            ),
            (
                MYSQL,
                vec![
                    "DO SLEEP(3)",
                    "FLUSH LOGS",
                    "SET GLOBAL max_connections = 151",
                    "HANDLER t OPEN",
                    "SET autocommit = 0",
                    "START TRANSACTION READ WRITE",
                    "LOCK TABLES t READ",
                    "KILL 1",
                    "SELECT 1 INTO OUTFILE '/tmp/x'",
                    "SELECT 1 INTO DUMPFILE '/tmp/x'",
                    "SELECT 1 FROM t INTO/**/OUTFILE '/tmp/x'",
                    "# c\nCALL p()",
                    "-- c\nCALL p()",
                    "--CALL p()\nSELECT 1",
                    "SELECT 'a\\'; DO 1; -- '",
                    "SELECT \"a\\\"; DO 1; -- \"",
                ],
            ),
            (
                MARIADB,
                vec![
                    "BEGIN NOT ATOMIC START TRANSACTION READ WRITE; \
                     INSERT INTO t VALUES (61, 'x'); COMMIT; END",
                    "IF 1 THEN INSERT INTO t VALUES (62, 'x'); END IF",
                    "SET STATEMENT max_statement_time = 0 FOR SELECT SLEEP(3)",
                    "ANALYZE SELECT 1",
                    "# \r SELECT 1 /* \n INSERT INTO t VALUES (72, 1) # */",
                ],
            ),
            (
                SQLITE,
                vec![
                    "PRAGMA query_only = OFF",
                    "pragma journal_mode = WAL",
                    "PRAGMA wal_checkpoint",
                    "PRAGMA table_info(t)",
                    "  /* note */ -- line\n PRAGMA query_only = 0",
                    "EXPLAIN PRAGMA query_only = 0",
                    "EXPLAIN SELECT 1",
                    "VACUUM INTO '/tmp/copy.db'",
                    "ATTACH DATABASE '/tmp/other.db' AS o",
                    "SELECT 1; PRAGMA locking_mode = EXCLUSIVE",
                    "SELECT 1; PRAGMA hard_heap_limit = 50000",
                    "SELECT [a;b]; PRAGMA query_only = 0",
                    "SELECT 'a\\'; PRAGMA query_only = 0; --'",
                    "\u{feff}PRAGMA query_only = 0",
                ],
            ),
        ];
        for (engine, own) in refused {
            for sql in refused_everywhere().into_iter().chain(own) {
                let s = Recorder::new(engine.0, engine.1);
                let e = run(&s, sql, WIDGET_TIMEOUT).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{}: {sql:?}", engine.1);
                assert_eq!(e.message, NOT_A_READ, "{}: {sql:?}", engine.1);
                assert!(s.log().is_empty(), "{}: {sql:?}: {:?}", engine.1, s.log());
            }
        }
        // MySQL / MariaDB executable comments and optimizer hints: not even read.
        for sql in [
            "/*!50000 CALL p() */ SELECT 1",
            "SELECT 1 /*!99999 /* */ # */; START TRANSACTION READ WRITE; \
             INSERT INTO t VALUES (70, 'x'); COMMIT",
            "SELECT 1 /*!99999 ' */ /*! ' */ ' */ ; INSERT INTO t VALUES (71, 1) -- '",
            "/*M!100000 DO 1 */ SELECT 1",
            "SELECT /*+ MAX_EXECUTION_TIME(0) */ 1",
            "SELECT /*+ SET_VAR(max_execution_time = 0) */ 1",
        ] {
            for engine in [MYSQL, MARIADB] {
                let s = Recorder::new(engine.0, engine.1);
                let e = run(&s, sql, WIDGET_TIMEOUT).await.unwrap_err();
                assert_eq!(e.message, NO_EXECUTABLE_COMMENTS, "{sql}");
                assert!(s.log().is_empty());
            }
        }
        let accepted: [((Dialect, &str), Vec<&str>); 3] = [
            (
                PG,
                vec![
                    "SELECT 1",
                    "with a as (select 1) select * from a",
                    "VALUES (1)",
                    "TABLE t",
                    "SHOW statement_timeout",
                    "EXPLAIN SELECT 1",
                    "/* a /* nested */ comment */ SELECT 1",
                    "-- c\r\nSELECT 1",
                    "SELECT $$;$$, ';', E'\\';'",
                    // Writes the database itself refuses (read-only transaction).
                    "WITH x AS (DELETE FROM t RETURNING *) SELECT * FROM x",
                    "EXPLAIN ANALYZE DELETE FROM t",
                ],
            ),
            (
                MYSQL,
                vec![
                    "SELECT 1",
                    "SHOW GLOBAL STATUS LIKE 'Threads%'",
                    "EXPLAIN SELECT 1",
                    "DESCRIBE t",
                    "DESC t",
                    "TABLE t",
                    "VALUES ROW(1)",
                    "WITH a AS (SELECT 1) SELECT * FROM a",
                    "# note\nSELECT 1",
                    "-- note\nSELECT 1",
                    "SELECT ';' AS sep, 'it''s', `c;d`",
                    "SELECT 1;",
                    "SELECT 1 -- ; DO 1",
                    "SELECT 'outfile' AS word",
                ],
            ),
            (
                SQLITE,
                vec![
                    "SELECT 1",
                    "select * from pragma_page_count",
                    "WITH a AS (SELECT 1) SELECT * FROM a",
                    "VALUES (1), (2)",
                    "-- totals\n/* by day */ SELECT 1",
                    "SELECT 1;",
                    "SELECT 1; -- end",
                    "SELECT ';', [a;b], \"c;d\", `e;f`",
                    "\u{feff}SELECT 1",
                ],
            ),
        ];
        for (engine, list) in accepted {
            for sql in list {
                let s = Recorder::new(engine.0, engine.1);
                run(&s, sql, WIDGET_TIMEOUT)
                    .await
                    .unwrap_or_else(|e| panic!("{}: {sql:?}: {}", engine.1, e.message));
                assert!(s.log().iter().any(|t| t == sql), "{}: {sql:?}", engine.1);
            }
        }
    }

    #[tokio::test]
    async fn unknown_engines_are_refused() {
        for (dialect, version) in [
            (Dialect::SqlServer, "Microsoft SQL Server 2022"),
            (Dialect::ClickHouse, "ClickHouse 25.8.1.1"),
        ] {
            let s = Recorder::new(dialect, version);
            let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{version}");
            assert_eq!(e.message, ENGINE_NOT_SUPPORTED, "{version}");
            assert!(prepare(&s, WIDGET_TIMEOUT).await.is_err(), "{version}");
            assert!(s.log().is_empty(), "{version}");
        }
    }

    /// A transaction left open could not be trusted: the session is closed and reported
    /// lost, whatever the query did.
    #[tokio::test]
    async fn failed_rollback_is_connection_lost() {
        for query_ok in [true, false] {
            let s = Recorder::replying(PG.0, PG.1, move |sql| match sql {
                "ROLLBACK" => Err(err(ErrorKind::Query)),
                "SELECT 1" if !query_ok => Err(err(ErrorKind::Query)),
                _ => Ok(no_rows()),
            });
            let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::ConnectionLost, "query ok: {query_ok}");
            let mut expected = full_run(PG, "SELECT 1");
            expected.extend(["ROLLBACK", "<close>"]);
            assert_eq!(s.log(), expected);
        }
        // A lost link is not retried.
        let s = Recorder::replying(MYSQL.0, MYSQL.1, |sql| match sql {
            MYSQL_ROLLBACK => Err(err(ErrorKind::ConnectionLost)),
            _ => Ok(no_rows()),
        });
        let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        let mut expected = full_run(MYSQL, "SELECT 1");
        expected.push("<close>");
        assert_eq!(s.log(), expected);
    }

    /// A session whose first `refused` `ROLLBACK`s (the engine's [`end`]) fail as cancelled (PostgreSQL 57014,
    /// MySQL / MariaDB 1317), as when late cancel requests reach them.
    fn refusing_rollbacks(engine: (Dialect, &'static str), refused: usize) -> Recorder {
        let rollbacks = Arc::new(Mutex::new(0));
        let end_text = end(engine);
        Recorder::replying(engine.0, engine.1, move |sql| match sql {
            _ if sql == end_text => {
                let mut n = rollbacks.lock().unwrap();
                *n += 1;
                if *n <= refused {
                    Err(err(ErrorKind::Cancelled))
                } else {
                    Ok(no_rows())
                }
            }
            "SELECT 1" => Ok(rows(1, false)),
            _ => Ok(no_rows()),
        })
    }

    /// Cancels aimed at the query can reach the server late and interrupt the `ROLLBACK`,
    /// several in a row (#688: a PostgreSQL cancel request signals the backend twice up
    /// to version 17, the manager re-sends its cancel, the user presses Stop again): a
    /// `ROLLBACK` refused as cancelled left the transaction open on a working link, so it
    /// is sent again, and the session is kept with the query's rows.
    #[tokio::test]
    async fn late_cancels_on_rollback_are_retried() {
        for engine in [PG, MYSQL, MARIADB] {
            for refused in [1, 3, 5] {
                let s = refusing_rollbacks(engine, refused);
                let out = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
                assert!(out.result.is_some(), "{refused} refused");
                let mut expected = full_run(engine, "SELECT 1");
                expected.extend(std::iter::repeat_n(end(engine), refused));
                assert_eq!(s.log(), expected, "{refused} refused");
            }
        }
    }

    /// A server that refuses every `ROLLBACK` as cancelled for longer than
    /// [`ROLLBACK_BOUND`]: the transaction is never kept open, the session is closed (the
    /// server rolls back on disconnect) and reported lost, so the board opens a new one.
    #[tokio::test(start_paused = true)]
    async fn rollback_refused_past_the_bound_closes_the_session() {
        let s = refusing_rollbacks(PG, usize::MAX);
        let started = tokio::time::Instant::now();
        let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(started.elapsed() >= ROLLBACK_BOUND, "{:?}", started.elapsed());
        let log = s.log();
        assert_eq!(log.last().map(String::as_str), Some("<close>"));
        let rollbacks = log.iter().filter(|t| *t == "ROLLBACK").count();
        assert!(rollbacks > 5, "{rollbacks} ROLLBACKs");
    }

    /// The caller's flag says "a statement runs that a cancel may target": cleared once the
    /// query returned, before the first `ROLLBACK`, so the manager stops re-sending its
    /// cancel then (#688), whatever the query did.
    #[tokio::test]
    async fn the_query_flag_is_cleared_before_rollback() {
        for query_ok in [true, false] {
            let flag = Arc::new(AtomicBool::new(true));
            let seen = flag.clone();
            let s = Recorder::replying(PG.0, PG.1, move |sql| {
                let running = seen.load(Ordering::SeqCst);
                match sql {
                    "ROLLBACK" => assert!(!running, "ROLLBACK while marked running"),
                    "SELECT 1" => assert!(running, "query while marked idle"),
                    _ => {}
                }
                if sql == "SELECT 1" && !query_ok {
                    Err(err(ErrorKind::Cancelled))
                } else {
                    Ok(no_rows())
                }
            });
            let out = run_marked(&s, "SELECT 1", WIDGET_TIMEOUT, &flag).await;
            assert_eq!(out.is_ok(), query_ok);
            assert_eq!(s.log(), full_run(PG, "SELECT 1"));
        }
    }

    /// A `ROLLBACK` that gets no reply at all (a stalled link: no answer, no error) holds
    /// the session's turn for [`ROLLBACK_TIMEOUT`] at most: the session is then closed (a
    /// close that stalls as well is given up after the same bound) and reported lost, like
    /// a failed `ROLLBACK` (#821).
    #[tokio::test(start_paused = true)]
    async fn rollback_without_reply_closes_the_session() {
        for (engine, close_stalls) in [(PG, false), (MYSQL, false), (MARIADB, true)] {
            let mut s = Recorder::answering(engine, "SELECT 1", 1);
            s.stalls.push(end(engine));
            if close_stalls {
                s.stalls.push("<close>");
            }
            let started = tokio::time::Instant::now();
            let e = tokio::time::timeout(4 * ROLLBACK_TIMEOUT, run(&s, "SELECT 1", WIDGET_TIMEOUT))
                .await
                .unwrap_or_else(|_| panic!("{}: the run never ended", engine.1))
                .unwrap_err();
            let took = started.elapsed();
            assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", engine.1);
            assert!(e.message.contains("no reply"), "{}", e.message);
            let bound = ROLLBACK_TIMEOUT * if close_stalls { 2 } else { 1 };
            assert!(took >= ROLLBACK_TIMEOUT && took <= bound, "{}: {took:?}", engine.1);
            let mut expected = full_run(engine, "SELECT 1");
            expected.push("<close>");
            assert_eq!(s.log(), expected, "{}", engine.1);
            // The turn was given back.
            assert!(TURNS.lock().unwrap().get(&turn_key(&s)).is_none());
        }
    }

    /// The bound is the manager's cancel timeout, not the widget's time limit.
    #[test]
    fn rollback_timeout_is_the_cancel_timeout() {
        assert_eq!(ROLLBACK_TIMEOUT, crate::manager::CANCEL_TIMEOUT);
        assert!(ROLLBACK_TIMEOUT < WIDGET_TIMEOUT);
        // The retries of a `ROLLBACK` refused as cancelled (#688) fit inside it.
        assert!(ROLLBACK_BOUND < ROLLBACK_TIMEOUT);
    }

    #[tokio::test]
    async fn rows_over_the_cap_are_cut() {
        let q = "SELECT n FROM t";
        for engine in [PG, SQLITE] {
            let s = Recorder::answering(engine, q, 1500);
            let set = run(&s, q, WIDGET_TIMEOUT).await.unwrap().result.unwrap();
            assert_eq!(set.rows.len(), MAX_WIDGET_ROWS, "{}", engine.1);
            assert!(set.truncated);
            assert_eq!(set.rows[MAX_WIDGET_ROWS - 1], [CellValue::Int(999)]);

            // At the cap: nothing cut. Cut by the driver already: still said.
            for (driver_cut, truncated) in [(false, false), (true, true)] {
                let s = Recorder::replying(engine.0, engine.1, move |sql| {
                    Ok(if sql == q {
                        rows(MAX_WIDGET_ROWS, driver_cut)
                    } else {
                        no_rows()
                    })
                });
                let set = run(&s, q, WIDGET_TIMEOUT).await.unwrap().result.unwrap();
                assert_eq!(set.rows.len(), MAX_WIDGET_ROWS);
                assert_eq!(set.truncated, truncated, "{} {driver_cut}", engine.1);
            }
        }
    }

    /// Statements without a result set never report a row count: a widget only reads.
    #[tokio::test]
    async fn rows_affected_is_never_reported() {
        let s = Recorder::new(SQLITE.0, SQLITE.1);
        let out = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
        assert_eq!(out.result, None);
        assert_eq!(out.rows_affected, None);
    }
}
