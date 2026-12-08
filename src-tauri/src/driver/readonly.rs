//! Metrics board widget queries (spec `2026-12-08-tablemax-metrics-boards-design.md`,
//! decisions M4 and M7): the database-side read-only barrier, as functions on any
//! `&dyn Session` (no trait or driver change).
//!
//! [`run`] does not rely on anything done to the session before: it sends its settings
//! around every query, so a session that was never prepared, or whose settings something
//! changed since, is held to the same rules. When a setting is refused the query is not
//! sent.
//!
//! - PostgreSQL: `BEGIN READ ONLY`, then one `SELECT set_config(…, true)` that sets the
//!   time limit (`statement_timeout`) and an idle limit (`idle_in_transaction_session_timeout`)
//!   for this transaction only, then the query, then `ROLLBACK`. Nothing is set at session
//!   level: behind a transaction-pooling proxy (PgBouncer, Supavisor) a session setting
//!   would land on a pooled server connection and reach other clients. The `SELECT` also
//!   takes the transaction's first snapshot, after which PostgreSQL refuses to switch it to
//!   read-write (`SET TRANSACTION READ WRITE`, `set_config('transaction_read_only', …)`).
//!   The idle limit ends a transaction whose `ROLLBACK` never comes (a dropped future).
//! - MySQL / MariaDB: `SET SESSION max_execution_time` (MariaDB `max_statement_time`) and
//!   `SET SESSION TRANSACTION READ ONLY`, then `START TRANSACTION READ ONLY`, the query and
//!   `ROLLBACK`. `ROLLBACK` does not undo session variables, and a stored function can set
//!   them, so they are sent again before every query. Read-only as the session default
//!   matters because both servers commit implicitly before DDL, which ends the read-only
//!   transaction before the statement runs.
//! - SQLite: `PRAGMA query_only = ON` before every query (it stops data writes), and only
//!   `SELECT`, `WITH` or `VALUES` statements: `query_only` does not stop every pragma
//!   (`journal_mode = WAL` rewrites the file header; flag pragmas act while the statement
//!   is compiled, even under `EXPLAIN`), nor `VACUUM INTO` or `ATTACH`, which create files.
//!   Pragma values stay readable through their `pragma_<name>` table-valued functions,
//!   which SQLite offers only without side effects. A second statement after a `SELECT`
//!   is refused by rusqlite, which compiles it first: a flag pragma there can still flip a
//!   connection flag (`query_only` included, turned back on by the next run), never write.
//!
//! `ROLLBACK` is sent after a success, an error or a cancel, and also after a failed
//! `BEGIN`. A `ROLLBACK` that fails twice leaves the session in an unknown state: it is
//! closed and the call returns `ConnectionLost`.
//!
//! What this layer does not stop: statements that change server or session state without
//! writing data (MySQL `SET GLOBAL`, `KILL`, advisory locks…) and a MySQL query that
//! raises its own limit with an optimizer hint. The manager classifies every widget query
//! before it gets here (`safety::classify`, which refuses `SET`) and bounds its time.
//! Every text sent here is built from integers, never from the interface.

use std::time::Duration;

use super::{Dialect, Session, StatementOutcome};
use crate::boards::{MAX_WIDGET_ROWS, WIDGET_TIMEOUT_SECS};
use crate::error::{AppError, AppResult, ErrorKind};

/// Server-side time limit of a widget query (`boards::WIDGET_TIMEOUT_SECS`).
pub const WIDGET_TIMEOUT: Duration = Duration::from_secs(WIDGET_TIMEOUT_SECS);

/// Shortest PostgreSQL idle-in-transaction limit: a slow client between two of `run`'s
/// own statements must never trip it.
pub const IDLE_LIMIT_FLOOR: Duration = Duration::from_secs(5);

/// `run` on SQLite with anything but a `SELECT`, `WITH` or `VALUES` statement.
pub const SQLITE_READS_ONLY: &str = "on SQLite a widget runs one SELECT, WITH or VALUES \
     statement (read a pragma with its pragma_<name> table-valued function)";

/// An engine this module has no read-only rules for.
pub const ENGINE_NOT_SUPPORTED: &str = "widget queries are not supported on this engine";

/// A cancel aimed at the query may land on the first `ROLLBACK` (see [`rollback`]).
const ROLLBACK_ATTEMPTS: usize = 2;

/// What `run` sends around a widget query on one engine.
struct Guard {
    /// First, outside any transaction (session settings).
    session: Vec<String>,
    /// Opens the read-only transaction; `None`: no transaction (SQLite).
    begin: Option<&'static str>,
    /// Right after `begin`, inside the transaction.
    local: Vec<String>,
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
            }
        }
        Dialect::Sqlite => Guard {
            session: vec!["PRAGMA query_only = ON".into()],
            begin: None,
            local: vec![],
        },
        Dialect::SqlServer => {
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

/// Checks, once, that the session accepts every setting `run` sends (all of it but the
/// query), so a board session fails when it opens rather than at its first widget. `run`
/// does not depend on it.
pub async fn prepare(s: &dyn Session, timeout: Duration) -> AppResult<()> {
    guarded(s, None, timeout).await.map(|_| ())
}

/// Runs one widget query under the read-only rules of its engine (see the module docs),
/// with `timeout` as the server-side limit. The rows are cut at `MAX_WIDGET_ROWS`
/// (`truncated`); a widget never reports `rows_affected`.
pub async fn run(s: &dyn Session, sql: &str, timeout: Duration) -> AppResult<StatementOutcome> {
    if s.dialect() == Dialect::Sqlite && !sqlite_statement_allowed(sql) {
        return Err(AppError::new(ErrorKind::Invalid, SQLITE_READS_ONLY));
    }
    match guarded(s, Some(sql), timeout).await? {
        Some(out) => Ok(widget_outcome(out)),
        None => Err(AppError::new(ErrorKind::Query, "no outcome")),
    }
}

async fn guarded(
    s: &dyn Session,
    sql: Option<&str>,
    timeout: Duration,
) -> AppResult<Option<StatementOutcome>> {
    let plan = guard(s, timeout)?;
    for text in &plan.session {
        s.execute(text).await?;
    }
    let Some(begin) = plan.begin else {
        return query(s, sql).await;
    };
    let out = in_transaction(s, begin, &plan.local, sql).await;
    // Also after a failed BEGIN: the server may have opened the transaction anyway.
    if let Err(e) = rollback(s).await {
        let _ = s.close().await;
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

/// `ROLLBACK`, sent once more when the first attempt fails while the link is up: a cancel
/// aimed at the query can reach the server late (MySQL `KILL QUERY` over a new connection,
/// the manager's re-sent cancels) and interrupt it.
async fn rollback(s: &dyn Session) -> AppResult<()> {
    let mut last = None;
    for _ in 0..ROLLBACK_ATTEMPTS {
        match s.execute("ROLLBACK").await {
            Ok(_) => return Ok(()),
            Err(e) => {
                let lost = e.kind == ErrorKind::ConnectionLost;
                last = Some(e);
                if lost {
                    break;
                }
            }
        }
    }
    let cause = last.map(|e| e.message).unwrap_or_default();
    Err(AppError::new(
        ErrorKind::ConnectionLost,
        format!("the read-only transaction could not be rolled back: {cause}"),
    ))
}

/// SQLite: the first keyword after whitespace and comments is `SELECT`, `WITH` or
/// `VALUES`. Anything unclear (an unterminated comment, no keyword) is refused. The driver
/// runs one statement only (rusqlite refuses a second one), so the first keyword decides.
fn sqlite_statement_allowed(sql: &str) -> bool {
    matches!(
        first_keyword(sql).as_deref(),
        Some("SELECT" | "WITH" | "VALUES")
    )
}

fn first_keyword(sql: &str) -> Option<String> {
    let mut rest = sql;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, next)| next);
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/")?.1;
        } else {
            break;
        }
    }
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect();
    (!word.is_empty()).then(|| word.to_ascii_uppercase())
}

fn widget_outcome(mut out: StatementOutcome) -> StatementOutcome {
    if let Some(set) = out.result.as_mut()
        && set.rows.len() > MAX_WIDGET_ROWS
    {
        set.rows.truncate(MAX_WIDGET_ROWS);
        set.truncated = true;
    }
    out.rows_affected = None;
    out
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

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
    /// `reply`, which sees each text in turn.
    struct Recorder {
        dialect: Dialect,
        version: &'static str,
        log: Mutex<Vec<String>>,
        reply: Reply,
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
            self.log.lock().unwrap().push(sql.to_string());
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

    /// The whole log of a run of `q` that reached its end.
    fn full_run(engine: (Dialect, &str), q: &'static str) -> Vec<&'static str> {
        let mut log = before_query(engine);
        log.push(q);
        if engine != SQLITE {
            log.push("ROLLBACK");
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
                expected.push("ROLLBACK");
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
            assert_eq!(log.last().map(String::as_str), Some("ROLLBACK"));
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

    /// SQLite: only SELECT, WITH and VALUES reach the database, nothing at all otherwise.
    #[tokio::test]
    async fn sqlite_runs_only_select_with_and_values() {
        for sql in [
            "PRAGMA query_only = OFF",
            "pragma journal_mode = WAL",
            "PRAGMA wal_checkpoint",
            "PRAGMA table_info(t)",
            "  /* note */ -- line\n PRAGMA query_only = 0",
            "EXPLAIN PRAGMA query_only = 0",
            "EXPLAIN SELECT 1",
            "VACUUM INTO '/tmp/copy.db'",
            "ATTACH DATABASE '/tmp/other.db' AS o",
            "INSERT INTO t VALUES (1)",
            "/* unterminated SELECT 1",
            "-- only a comment",
            "",
            "(SELECT 1)",
        ] {
            let s = Recorder::new(SQLITE.0, SQLITE.1);
            let e = run(&s, sql, WIDGET_TIMEOUT).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
            assert_eq!(e.message, SQLITE_READS_ONLY);
            assert!(s.log().is_empty(), "{sql}: {:?}", s.log());
        }
        for sql in [
            "SELECT 1",
            "select * from pragma_page_count",
            "WITH a AS (SELECT 1) SELECT * FROM a",
            "VALUES (1), (2)",
            "-- totals\n/* by day */ SELECT 1",
        ] {
            let s = Recorder::new(SQLITE.0, SQLITE.1);
            run(&s, sql, WIDGET_TIMEOUT).await.unwrap();
            assert_eq!(s.log(), ["PRAGMA query_only = ON", sql]);
        }
    }

    /// Other engines keep their own statement rules (the classifier, the transaction).
    #[tokio::test]
    async fn statement_kinds_are_not_filtered_on_other_engines() {
        let s = Recorder::new(MYSQL.0, MYSQL.1);
        run(&s, "SHOW GLOBAL STATUS", WIDGET_TIMEOUT).await.unwrap();
        assert!(s.log().iter().any(|t| t == "SHOW GLOBAL STATUS"));
    }

    #[tokio::test]
    async fn unknown_engines_are_refused() {
        let s = Recorder::new(Dialect::SqlServer, "Microsoft SQL Server 2022");
        let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, ENGINE_NOT_SUPPORTED);
        assert!(prepare(&s, WIDGET_TIMEOUT).await.is_err());
        assert!(s.log().is_empty());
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
            "ROLLBACK" => Err(err(ErrorKind::ConnectionLost)),
            _ => Ok(no_rows()),
        });
        let e = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        let mut expected = full_run(MYSQL, "SELECT 1");
        expected.push("<close>");
        assert_eq!(s.log(), expected);
    }

    /// A cancel aimed at the query can reach the server late and interrupt the
    /// `ROLLBACK` (MySQL `KILL QUERY` over a new connection, the manager's re-sent
    /// cancels): the `ROLLBACK` is sent once more.
    #[tokio::test]
    async fn late_cancel_on_rollback_is_retried_once() {
        let rollbacks = Arc::new(Mutex::new(0));
        let seen = rollbacks.clone();
        let s = Recorder::replying(MYSQL.0, MYSQL.1, move |sql| match sql {
            "ROLLBACK" => {
                let mut n = seen.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    Err(err(ErrorKind::Cancelled))
                } else {
                    Ok(no_rows())
                }
            }
            "SELECT 1" => Ok(rows(1, false)),
            _ => Ok(no_rows()),
        });
        let out = run(&s, "SELECT 1", WIDGET_TIMEOUT).await.unwrap();
        assert!(out.result.is_some());
        let mut expected = full_run(MYSQL, "SELECT 1");
        expected.push("ROLLBACK");
        assert_eq!(s.log(), expected);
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
