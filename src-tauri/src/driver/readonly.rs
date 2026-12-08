//! Metrics board widget queries (spec `2026-12-08-tablemax-metrics-boards-design.md`,
//! decisions M4 and M7): the database-side read-only barrier, as functions on any
//! `&dyn Session` (no trait or driver change).
//!
//! - [`prepare`] readies a dedicated board session once: a server-side time limit
//!   (PostgreSQL `statement_timeout`, MySQL `max_execution_time`, MariaDB
//!   `max_statement_time`) and read-only as the session default (PostgreSQL
//!   `default_transaction_read_only`, MySQL / MariaDB `SET SESSION TRANSACTION READ ONLY`,
//!   SQLite `PRAGMA query_only`). The session default matters on MySQL / MariaDB, which
//!   commit implicitly before DDL: the statement would otherwise run after the read-only
//!   transaction ended. PostgreSQL gets it too, so no transaction of the session can write.
//! - [`run`] wraps each query in a read-only transaction (`BEGIN READ ONLY`,
//!   `START TRANSACTION READ ONLY`) that always ends in `ROLLBACK`, after a success, an
//!   error or a cancel: a function that writes fails in the database, and a setting the
//!   query changes (`set_config`) is undone, so a widget cannot undo [`prepare`]. The
//!   query is never sent when the transaction did not open. A `ROLLBACK` that fails
//!   twice leaves the session in an unknown state: it is closed and `ConnectionLost`.
//!   SQLite runs the query alone (the session is `query_only`).
//!
//! Neither function classifies `sql`: the manager does that first (`safety::classify`).
//! Every text sent here is built from integers, never from the interface.

use std::time::Duration;

use super::{Dialect, Session, StatementOutcome};
use crate::boards::{MAX_WIDGET_ROWS, WIDGET_TIMEOUT_SECS};
use crate::error::{AppError, AppResult, ErrorKind};

/// Server-side time limit of a widget query (`boards::WIDGET_TIMEOUT_SECS`).
pub const WIDGET_TIMEOUT: Duration = Duration::from_secs(WIDGET_TIMEOUT_SECS);

/// A cancel aimed at the query may land on the first `ROLLBACK` (see [`rollback`]).
const ROLLBACK_ATTEMPTS: usize = 2;

/// Readies a dedicated board session, once, before its first widget query. The first
/// error stops it: the caller must not use the session then.
pub async fn prepare(s: &dyn Session, timeout: Duration) -> AppResult<()> {
    let mariadb = s.server_version().contains("MariaDB");
    for sql in prepare_statements(s.dialect(), mariadb, timeout) {
        s.execute(&sql).await?;
    }
    Ok(())
}

fn prepare_statements(dialect: Dialect, mariadb: bool, timeout: Duration) -> Vec<String> {
    // Never 0, which every engine reads as "no limit"; at most what each one accepts.
    let ms = timeout.as_millis().clamp(1, i32::MAX as u128);
    match dialect {
        Dialect::Postgres => vec![
            format!("SET statement_timeout = '{ms}ms'"),
            "SET default_transaction_read_only = on".into(),
        ],
        Dialect::MySql if mariadb => vec![
            format!("SET SESSION max_statement_time = {}", seconds(ms)),
            "SET SESSION TRANSACTION READ ONLY".into(),
        ],
        Dialect::MySql => vec![
            format!("SET SESSION max_execution_time = {ms}"),
            "SET SESSION TRANSACTION READ ONLY".into(),
        ],
        Dialect::Sqlite => vec!["PRAGMA query_only = ON".into()],
    }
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

/// Runs one widget query inside a read-only transaction that always ends in `ROLLBACK`
/// (see the module docs). The rows are cut at `MAX_WIDGET_ROWS` (`truncated`); a widget
/// never reports `rows_affected`.
pub async fn run(s: &dyn Session, sql: &str) -> AppResult<StatementOutcome> {
    let begin = match s.dialect() {
        Dialect::Postgres => "BEGIN READ ONLY",
        Dialect::MySql => "START TRANSACTION READ ONLY",
        Dialect::Sqlite => return s.execute(sql).await.map(widget_outcome),
    };
    let out = match s.execute(begin).await {
        Ok(_) => s.execute(sql).await,
        Err(e) => Err(e),
    };
    // Also after a failed BEGIN: the server may have opened the transaction anyway.
    if let Err(e) = rollback(s).await {
        let _ = s.close().await;
        return Err(e);
    }
    out.map(widget_outcome)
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

    #[test]
    fn widget_timeout_is_the_shared_limit() {
        assert_eq!(WIDGET_TIMEOUT, Duration::from_secs(30));
    }

    #[tokio::test]
    async fn prepare_statements_per_dialect() {
        let cases: [((Dialect, &str), Duration, &[&str]); 8] = [
            (
                PG,
                WIDGET_TIMEOUT,
                &[
                    "SET statement_timeout = '30000ms'",
                    "SET default_transaction_read_only = on",
                ],
            ),
            (
                PG,
                Duration::from_millis(1500),
                &[
                    "SET statement_timeout = '1500ms'",
                    "SET default_transaction_read_only = on",
                ],
            ),
            (
                MYSQL,
                WIDGET_TIMEOUT,
                &[
                    "SET SESSION max_execution_time = 30000",
                    "SET SESSION TRANSACTION READ ONLY",
                ],
            ),
            (
                MYSQL,
                Duration::from_millis(1500),
                &[
                    "SET SESSION max_execution_time = 1500",
                    "SET SESSION TRANSACTION READ ONLY",
                ],
            ),
            (
                MARIADB,
                WIDGET_TIMEOUT,
                &[
                    "SET SESSION max_statement_time = 30",
                    "SET SESSION TRANSACTION READ ONLY",
                ],
            ),
            (
                MARIADB,
                Duration::from_millis(1500),
                &[
                    "SET SESSION max_statement_time = 1.5",
                    "SET SESSION TRANSACTION READ ONLY",
                ],
            ),
            (SQLITE, WIDGET_TIMEOUT, &["PRAGMA query_only = ON"]),
            (SQLITE, Duration::from_millis(1500), &["PRAGMA query_only = ON"]),
        ];
        for ((dialect, version), timeout, expected) in cases {
            let s = Recorder::new(dialect, version);
            prepare(&s, timeout).await.unwrap();
            assert_eq!(s.log(), expected, "{version} {timeout:?}");
        }
    }

    /// Every engine reads a zero limit as "no limit": the shortest one sent is 1 ms.
    #[tokio::test]
    async fn prepare_never_sends_a_zero_limit() {
        let s = Recorder::new(PG.0, PG.1);
        prepare(&s, Duration::from_micros(10)).await.unwrap();
        assert_eq!(s.log()[0], "SET statement_timeout = '1ms'");
        let s = Recorder::new(MARIADB.0, MARIADB.1);
        prepare(&s, Duration::ZERO).await.unwrap();
        assert_eq!(s.log()[0], "SET SESSION max_statement_time = 0.001");
    }

    /// The first failure stops `prepare`: the session is not ready.
    #[tokio::test]
    async fn prepare_stops_at_the_first_error() {
        let s = Recorder::replying(MYSQL.0, MYSQL.1, |_| Err(err(ErrorKind::Query)));
        let e = prepare(&s, WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query);
        assert_eq!(s.log().len(), 1);
    }

    #[tokio::test]
    async fn run_wraps_in_a_read_only_transaction_and_always_rolls_back() {
        for ((dialect, version), begin) in [
            (PG, "BEGIN READ ONLY"),
            (MYSQL, "START TRANSACTION READ ONLY"),
            (MARIADB, "START TRANSACTION READ ONLY"),
        ] {
            let q = "SELECT count(*) FROM t";
            let expected = [begin, q, "ROLLBACK"];

            let s = Recorder::replying(dialect, version, |sql| {
                Ok(if sql.starts_with("SELECT") {
                    rows(1, false)
                } else {
                    no_rows()
                })
            });
            let out = run(&s, q).await.unwrap();
            assert_eq!(s.log(), expected, "{version}");
            assert_eq!(out.result.unwrap().rows.len(), 1);
            assert_eq!(out.rows_affected, None);
            assert_eq!(out.elapsed_ms, 7, "the query's own time");

            // The query fails (a writing function, a division by zero) or is cancelled
            // (user cancel, server time limit): rolled back all the same, error kept.
            for kind in [ErrorKind::Query, ErrorKind::Cancelled] {
                let s = Recorder::replying(dialect, version, move |sql| {
                    if sql.starts_with("SELECT") {
                        Err(err(kind))
                    } else {
                        Ok(no_rows())
                    }
                });
                let e = run(&s, q).await.unwrap_err();
                assert_eq!(e.kind, kind, "{version}");
                assert_eq!(s.log(), expected, "{version} {kind:?}");
            }
        }
    }

    /// No transaction, no query: the widget's SQL never runs outside a read-only
    /// transaction. `ROLLBACK` is still sent in case the server half-opened one.
    #[tokio::test]
    async fn failed_begin_never_sends_the_query() {
        for (dialect, version) in [PG, MYSQL] {
            let s = Recorder::replying(dialect, version, |sql| {
                if sql.contains("READ ONLY") {
                    Err(err(ErrorKind::Cancelled))
                } else {
                    Ok(no_rows())
                }
            });
            let e = run(&s, "SELECT 1").await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            let log = s.log();
            assert!(!log.iter().any(|t| t == "SELECT 1"), "{log:?}");
            assert_eq!(log.last().map(String::as_str), Some("ROLLBACK"));
        }
    }

    /// SQLite: the session is `query_only` (`prepare`), the query runs alone.
    #[tokio::test]
    async fn sqlite_runs_the_query_alone() {
        let s = Recorder::replying(SQLITE.0, SQLITE.1, |_| Ok(rows(2, false)));
        let out = run(&s, "SELECT 1").await.unwrap();
        assert_eq!(s.log(), ["SELECT 1"]);
        assert_eq!(out.result.unwrap().rows.len(), 2);
        assert_eq!(out.rows_affected, None);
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
            let e = run(&s, "SELECT 1").await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::ConnectionLost, "query ok: {query_ok}");
            assert_eq!(
                s.log(),
                ["BEGIN READ ONLY", "SELECT 1", "ROLLBACK", "ROLLBACK", "<close>"]
            );
        }
        // A lost link is not retried.
        let s = Recorder::replying(MYSQL.0, MYSQL.1, |sql| match sql {
            "ROLLBACK" => Err(err(ErrorKind::ConnectionLost)),
            _ => Ok(no_rows()),
        });
        let e = run(&s, "SELECT 1").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert_eq!(
            s.log(),
            ["START TRANSACTION READ ONLY", "SELECT 1", "ROLLBACK", "<close>"]
        );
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
            _ => Ok(rows(1, false)),
        });
        let out = run(&s, "SELECT 1").await.unwrap();
        assert!(out.result.is_some());
        assert_eq!(
            s.log(),
            ["START TRANSACTION READ ONLY", "SELECT 1", "ROLLBACK", "ROLLBACK"]
        );
    }

    #[tokio::test]
    async fn rows_over_the_cap_are_cut() {
        for (dialect, version) in [PG, SQLITE] {
            let s = Recorder::replying(dialect, version, |sql| {
                Ok(if sql.starts_with("SELECT") {
                    rows(1500, false)
                } else {
                    no_rows()
                })
            });
            let set = run(&s, "SELECT n FROM t").await.unwrap().result.unwrap();
            assert_eq!(set.rows.len(), MAX_WIDGET_ROWS, "{version}");
            assert!(set.truncated);
            assert_eq!(set.rows[MAX_WIDGET_ROWS - 1], [CellValue::Int(999)]);

            // At the cap: nothing cut. Cut by the driver already: still said.
            for (n, driver_cut, truncated) in [
                (MAX_WIDGET_ROWS, false, false),
                (MAX_WIDGET_ROWS, true, true),
            ] {
                let s = Recorder::replying(dialect, version, move |sql| {
                    Ok(if sql.starts_with("SELECT") {
                        rows(n, driver_cut)
                    } else {
                        no_rows()
                    })
                });
                let set = run(&s, "SELECT n FROM t").await.unwrap().result.unwrap();
                assert_eq!(set.rows.len(), n);
                assert_eq!(set.truncated, truncated, "{version} {n} {driver_cut}");
            }
        }
    }

    /// Statements without a result set (`SET`-like, or anything the manager let through)
    /// never report a row count: a widget only reads.
    #[tokio::test]
    async fn rows_affected_is_never_reported() {
        let s = Recorder::new(SQLITE.0, SQLITE.1);
        let out = run(&s, "SELECT 1").await.unwrap();
        assert_eq!(out.result, None);
        assert_eq!(out.rows_affected, None);
    }
}
