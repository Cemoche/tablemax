//! Metrics board widget queries (`driver::readonly`): a prepared board session runs each
//! query in a read-only transaction that always ends in `ROLLBACK`, with a server-side
//! time limit. PostgreSQL, MySQL 8.4, MariaDB 11.4 and a temporary SQLite file.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls};
use tablemax_lib::boards::MAX_WIDGET_ROWS;
use tablemax_lib::driver::readonly::{WIDGET_TIMEOUT, prepare, run};
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session, StatementOutcome};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::value::CellValue;

/// Runs `sql` on a throwaway connection when dropped (cleanup even if an assertion fails).
struct Cleanup {
    params: ConnectParams,
    sql: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if self.sql.is_empty() {
            return;
        }
        let params = self.params.clone();
        let sql = self.sql.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let s = tablemax_lib::driver::connect(&params).await;
                if let Ok(s) = s.and_then(|s| s.sql().cloned()) {
                    for q in &sql {
                        let _ = s.execute(q).await;
                    }
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// One engine: an ordinary session that owns the test objects, and a board session
/// prepared by `readonly::prepare`. The table `tmx_board_<n>` holds three rows.
struct Target {
    label: String,
    kind: DriverKind,
    plain: Arc<dyn Session>,
    board: Arc<dyn Session>,
    /// `tmx_board_<n>`; other test objects take it as a prefix.
    table: String,
    _cleanup: Cleanup,
    _dir: Option<tempfile::TempDir>,
}

impl Target {
    fn is(&self, kind: DriverKind) -> bool {
        self.kind == kind
    }

    async fn plain(&self, sql: &str) -> StatementOutcome {
        self.plain
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {}", self.label, e.message))
    }

    async fn run(&self, sql: &str) -> Result<StatementOutcome, AppError> {
        run(self.board.as_ref(), sql).await
    }

    async fn run_ok(&self, sql: &str) -> StatementOutcome {
        self.run(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {:?} {}", self.label, e.kind, e.message))
    }

    /// Rows of the test table, read by the ordinary session.
    async fn count(&self) -> i64 {
        let out = self
            .plain(&format!("SELECT count(*) FROM {}", self.table))
            .await;
        int(&out.result.unwrap().rows[0][0])
    }
}

fn int(c: &CellValue) -> i64 {
    text(c).parse().unwrap_or_else(|_| panic!("not an integer: {c:?}"))
}

fn text(c: &CellValue) -> String {
    match c {
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) => s.clone(),
        CellValue::Float(f) => f.to_string(),
        other => panic!("unexpected cell {other:?}"),
    }
}

/// The first cell of a run's result.
fn first(out: &StatementOutcome) -> CellValue {
    out.result.as_ref().expect("a result set").rows[0][0].clone()
}

/// The engine refused because the transaction or session is read-only (not, say, a
/// syntax error).
fn says_read_only(e: &AppError) -> bool {
    let m = e.message.to_lowercase();
    m.contains("read-only") || m.contains("read only") || m.contains("readonly")
}

fn unique() -> String {
    format!("tmx_board_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// A statement that runs for far longer than any test waits. Not a lone `SLEEP()` on
/// MySQL / MariaDB: an interrupted `SLEEP()` returns a normal row (see `mysql_driver.rs`).
fn long_query(kind: DriverKind) -> &'static str {
    match kind {
        DriverKind::Postgres => "SELECT pg_sleep(30)",
        DriverKind::MySql | DriverKind::MariaDb => {
            "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
             UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
             UNION ALL SELECT 8 UNION ALL SELECT 9) \
             SELECT sum(a.n + b.n + c.n + e.n + f.n + g.n + h.n + i.n + j.n) \
             FROM d a, d b, d c, d e, d f, d g, d h, d i, d j"
        }
        DriverKind::Sqlite => {
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c"
        }
        DriverKind::MongoDb => unreachable!(),
    }
}

async fn connect(params: &ConnectParams) -> Arc<dyn Session> {
    tablemax_lib::driver::connect(params)
        .await
        .unwrap()
        .sql()
        .unwrap()
        .clone()
}

async fn target(label: String, params: ConnectParams, timeout: Duration) -> Target {
    let kind = params.kind;
    let table = unique();
    let plain = connect(&params).await;
    let cleanup = match kind {
        DriverKind::Postgres => vec![
            format!("DROP FUNCTION IF EXISTS {table}_f()"),
            format!("DROP TABLE IF EXISTS {table}_ddl"),
            format!("DROP TABLE IF EXISTS {table}"),
        ],
        DriverKind::MySql | DriverKind::MariaDb => vec![
            format!("DROP FUNCTION IF EXISTS {table}_f"),
            format!("DROP TABLE IF EXISTS {table}_ddl"),
            format!("DROP TABLE IF EXISTS {table}"),
        ],
        // The temporary directory goes with the file.
        _ => vec![],
    };
    let cleanup = Cleanup {
        params: params.clone(),
        sql: cleanup,
    };
    plain
        .execute(&format!("CREATE TABLE {table} (id int PRIMARY KEY, v int)"))
        .await
        .unwrap();
    plain
        .execute(&format!(
            "INSERT INTO {table} (id, v) VALUES (1, 10), (2, 20), (3, 30)"
        ))
        .await
        .unwrap();
    let board = connect(&params).await;
    prepare(board.as_ref(), timeout)
        .await
        .unwrap_or_else(|e| panic!("{label}: prepare: {}", e.message));
    Target {
        label,
        kind,
        plain,
        board,
        table,
        _cleanup: cleanup,
        _dir: None,
    }
}

/// Every engine of the matrix, board sessions prepared with `timeout`.
async fn targets(timeout: Duration) -> Vec<Target> {
    let mut out = Vec::new();
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        out.push(target(format!("pg {url}"), params, timeout).await);
    }
    // URL order from `scripts/test-dbs.sh env`: MySQL first, MariaDB second.
    for (i, url) in mysql_urls().into_iter().enumerate() {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        let params = params_from_url(&url, kind);
        out.push(target(format!("{kind:?} {url}"), params, timeout).await);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("board.db");
    std::fs::File::create(&path).unwrap();
    let params = ConnectParams {
        kind: DriverKind::Sqlite,
        host: String::new(),
        port: 0,
        user: String::new(),
        password: None,
        database: None,
        sqlite_path: Some(path),
        ssl: SslConfig::default(),
        dial: None,
        mongo: None,
        traffic: None,
    };
    let mut sqlite = target("sqlite".into(), params, timeout).await;
    sqlite._dir = Some(dir);
    out.push(sqlite);
    out
}

#[tokio::test]
async fn reads_run_and_return_rows() {
    for t in targets(WIDGET_TIMEOUT).await {
        let out = t
            .run_ok(&format!("SELECT id, v FROM {} ORDER BY id", t.table))
            .await;
        assert_eq!(out.rows_affected, None, "{}", t.label);
        let set = out.result.unwrap();
        assert!(!set.truncated);
        let ids: Vec<i64> = set.rows.iter().map(|r| int(&r[0])).collect();
        assert_eq!(ids, [1, 2, 3], "{}", t.label);
        // Several runs in a row on the same session.
        for _ in 0..3 {
            assert_eq!(int(&first(&t.run_ok("SELECT 1").await)), 1, "{}", t.label);
        }
    }
}

#[tokio::test]
async fn writes_are_refused_by_the_database() {
    for t in targets(WIDGET_TIMEOUT).await {
        let tb = &t.table;
        for sql in [
            format!("INSERT INTO {tb} (id, v) VALUES (9, 90)"),
            format!("UPDATE {tb} SET v = 0"),
            format!("DELETE FROM {tb}"),
        ] {
            let e = t.run(&sql).await.expect_err(&sql);
            assert!(says_read_only(&e), "{}: {sql}: {}", t.label, e.message);
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
        let out = t.plain(&format!("SELECT sum(v) FROM {tb}")).await;
        assert_eq!(int(&first(&out)), 60, "{}", t.label);
    }
}

/// MySQL and MariaDB commit implicitly before DDL, which ends the read-only transaction
/// first: read-only as the session default (`prepare`) refuses it all the same.
#[tokio::test]
async fn ddl_is_refused_by_the_database() {
    for t in targets(WIDGET_TIMEOUT).await {
        let tb = &t.table;
        for sql in [
            format!("CREATE TABLE {tb}_ddl (a int)"),
            format!("DROP TABLE {tb}"),
        ] {
            let e = t.run(&sql).await.expect_err(&sql);
            assert!(says_read_only(&e), "{}: {sql}: {}", t.label, e.message);
        }
        let probe = t.plain.execute(&format!("SELECT * FROM {tb}_ddl")).await;
        assert!(probe.is_err(), "{}: the table was created", t.label);
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

/// `safety::classify` does not look inside functions: the database refuses the write.
#[tokio::test]
async fn writing_functions_are_refused() {
    for t in targets(WIDGET_TIMEOUT).await {
        let tb = &t.table;
        let create = match t.kind {
            DriverKind::Postgres => format!(
                "CREATE FUNCTION {tb}_f() RETURNS int LANGUAGE sql AS \
                 $$ INSERT INTO {tb} (id, v) VALUES (100, 1); SELECT 1 $$"
            ),
            // DETERMINISTIC: accepted with the binary log on.
            DriverKind::MySql | DriverKind::MariaDb => format!(
                "CREATE FUNCTION {tb}_f() RETURNS INT MODIFIES SQL DATA DETERMINISTIC \
                 BEGIN INSERT INTO {tb} (id, v) VALUES (100, 1); RETURN 1; END"
            ),
            // No stored functions.
            _ => continue,
        };
        t.plain(&create).await;
        let e = t
            .run(&format!("SELECT {tb}_f()"))
            .await
            .expect_err("a writing function");
        assert!(says_read_only(&e), "{}: {}", t.label, e.message);
        assert_eq!(t.count().await, 3, "{}", t.label);
        // The session is still usable.
        assert_eq!(int(&first(&t.run_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

/// A setting changed during a widget query is undone by the `ROLLBACK`: a widget cannot
/// lift the time limit nor the read-only default `prepare` set.
#[tokio::test]
async fn setting_changes_do_not_survive() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is(DriverKind::Postgres) {
            continue;
        }
        t.run_ok("SELECT set_config('statement_timeout', '0', false)")
            .await;
        t.run_ok("SELECT set_config('default_transaction_read_only', 'off', false)")
            .await;
        let timeout = t.run_ok("SHOW statement_timeout").await;
        assert_eq!(text(&first(&timeout)), "30s", "{}", t.label);
        let ro = t.run_ok("SHOW default_transaction_read_only").await;
        assert_eq!(text(&first(&ro)), "on", "{}", t.label);
        let e = t
            .run(&format!("INSERT INTO {} (id, v) VALUES (9, 90)", t.table))
            .await
            .expect_err("still read-only");
        assert!(says_read_only(&e), "{}: {}", t.label, e.message);
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

#[tokio::test]
async fn server_timeout_is_set() {
    for t in targets(WIDGET_TIMEOUT).await {
        let (sql, expected) = match t.kind {
            DriverKind::Postgres => ("SHOW statement_timeout", 30.0),
            DriverKind::MySql => ("SELECT @@SESSION.max_execution_time", 30_000.0),
            DriverKind::MariaDb => ("SELECT @@SESSION.max_statement_time", 30.0),
            // No server-side limit: the session is query-only instead.
            DriverKind::Sqlite => ("PRAGMA query_only", 1.0),
            DriverKind::MongoDb => unreachable!(),
        };
        let value = text(&first(&t.run_ok(sql).await));
        let value: f64 = value.trim_end_matches('s').parse().unwrap();
        assert_eq!(value, expected, "{}", t.label);
    }
}

#[tokio::test]
async fn server_timeout_stops_a_long_query() {
    for t in targets(Duration::from_secs(1)).await {
        let sql = match t.kind {
            DriverKind::Postgres => "SELECT pg_sleep(5)",
            DriverKind::MySql | DriverKind::MariaDb => long_query(t.kind),
            // No server-side limit: the manager's backstop covers SQLite.
            _ => continue,
        };
        let start = Instant::now();
        let e = t.run(sql).await.expect_err("stopped by the server");
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "{}: {:?}",
            t.label,
            start.elapsed()
        );
        // PostgreSQL reports a statement timeout as a cancel; the manager turns an
        // unrequested cancel into `WIDGET_TIMED_OUT`.
        let expected = if t.is(DriverKind::Postgres) {
            ErrorKind::Cancelled
        } else {
            ErrorKind::Query
        };
        assert_eq!(e.kind, expected, "{}: {}", t.label, e.message);
        assert_eq!(int(&first(&t.run_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

#[tokio::test]
async fn rows_are_capped() {
    // 1,500 rows from a digits table: the same text on every engine.
    let sql = "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
               UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
               UNION ALL SELECT 8 UNION ALL SELECT 9) \
               SELECT a.n + 10 * b.n + 100 * c.n + 1000 * e.n AS x FROM d a, d b, d c, d e \
               WHERE a.n + 10 * b.n + 100 * c.n + 1000 * e.n < 1500 ORDER BY x";
    for t in targets(WIDGET_TIMEOUT).await {
        let set = t.run_ok(sql).await.result.unwrap();
        assert_eq!(set.rows.len(), MAX_WIDGET_ROWS, "{}", t.label);
        assert!(set.truncated, "{}", t.label);
        assert_eq!(int(&set.rows[MAX_WIDGET_ROWS - 1][0]), 999, "{}", t.label);
    }
}

/// The `ROLLBACK` after a failed query ends the aborted transaction: the next query runs.
#[tokio::test]
async fn session_is_usable_after_an_error() {
    for t in targets(WIDGET_TIMEOUT).await {
        let failing = match t.kind {
            DriverKind::Postgres => "SELECT 1 / 0".to_string(),
            _ => format!("SELECT * FROM {}_missing", t.table),
        };
        for _ in 0..2 {
            let e = t.run(&failing).await.expect_err(&failing);
            assert_eq!(e.kind, ErrorKind::Query, "{}: {}", t.label, e.message);
            let out = t.run_ok(&format!("SELECT count(*) FROM {}", t.table)).await;
            assert_eq!(int(&first(&out)), 3, "{}", t.label);
        }
    }
}

#[tokio::test]
async fn cancel_rolls_back_and_session_survives() {
    for t in targets(WIDGET_TIMEOUT).await {
        let board = t.board.clone();
        let sql = long_query(t.kind);
        let start = Instant::now();
        let task = tokio::spawn(async move { run(board.as_ref(), sql).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        let canceller = t.board.canceller();
        // Re-sent until the query returns, as the manager does.
        let res = tokio::time::timeout(Duration::from_secs(5), async {
            let mut task = task;
            loop {
                canceller.cancel().await.unwrap();
                tokio::select! {
                    r = &mut task => break r.unwrap(),
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{}: cancel timed out", t.label));
        let e = res.expect_err("cancelled");
        assert_eq!(e.kind, ErrorKind::Cancelled, "{}: {}", t.label, e.message);
        assert!(start.elapsed() < Duration::from_secs(5), "{}", t.label);
        assert!(!t.board.is_lost(), "{}", t.label);
        let out = t.run_ok(&format!("SELECT count(*) FROM {}", t.table)).await;
        assert_eq!(int(&first(&out)), 3, "{}", t.label);
    }
}
