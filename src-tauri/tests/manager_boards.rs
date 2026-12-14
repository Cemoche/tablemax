//! Metrics board sessions through the session manager (`board_session_open`,
//! `board_query`): a dedicated connection prepared read-only, every widget query checked
//! like a saved widget then run in a read-only transaction, refusals the board can act on,
//! one query at a time, out of the way of the browse connection, closed with the
//! workspace and on a database switch.
//! PostgreSQL, MySQL 8.4 and MariaDB 11.4 (SQLite: `manager::tests::board_sessions`).
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls};
use tablemax_lib::boards::{NOT_A_READ, WIDGET_TIMED_OUT};
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session, StatementOutcome};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::manager::{BOARD_QUERY_RUNNING, BOARD_SESSION_CLOSED, ExecEvent, SessionManager};
use tablemax_lib::secrets::{MemorySecretStore, SecretKey, SecretKind, SecretStore};
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::CellValue;

/// Runs `sql` on a throwaway connection when dropped (cleanup even if an assertion fails).
struct Cleanup {
    params: ConnectParams,
    sql: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql = self.sql.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = tablemax_lib::driver::connect(&params)
                    .await
                    .and_then(|s| s.sql().cloned())
                {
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

/// One server: a manager with the connection saved (password in its memory keyring) and
/// a workspace open on it, an ordinary connection that owns the test objects
/// (`tmx_board_<n>`: three rows; `tmx_board_<n>_f()` inserts one), and a board session.
struct Target {
    label: String,
    kind: DriverKind,
    params: ConnectParams,
    mgr: Arc<SessionManager>,
    secrets: Arc<MemorySecretStore>,
    connection_id: String,
    ws: String,
    board: String,
    plain: Arc<dyn Session>,
    table: String,
    _cleanup: Cleanup,
    _dir: tempfile::TempDir,
}

impl Target {
    fn is_mysql_family(&self) -> bool {
        matches!(self.kind, DriverKind::MySql | DriverKind::MariaDb)
    }

    async fn query(&self, sql: &str) -> Result<StatementOutcome, AppError> {
        self.mgr.board_query(&self.board, sql, false).await
    }

    async fn query_ok(&self, sql: &str) -> StatementOutcome {
        self.query(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {:?} {}", self.label, e.kind, e.message))
    }

    async fn plain(&self, sql: &str) -> StatementOutcome {
        self.plain
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {}", self.label, e.message))
    }

    async fn count(&self) -> i64 {
        int(&first(
            &self
                .plain(&format!("SELECT count(*) FROM {}", self.table))
                .await,
        ))
    }

    /// A query that runs far longer than any test waits. Not a lone `SLEEP()` on MySQL /
    /// MariaDB: an interrupted `SLEEP()` returns a normal row (see `mysql_driver.rs`).
    fn long_query(&self) -> &'static str {
        if self.is_mysql_family() {
            "WITH d(n) AS (SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
             UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
             UNION ALL SELECT 8 UNION ALL SELECT 9) \
             SELECT sum(a.n + b.n + c.n + e.n + f.n + g.n + h.n + i.n + j.n) \
             FROM d a, d b, d c, d e, d f, d g, d h, d i, d j"
        } else {
            "SELECT pg_sleep(30)"
        }
    }
}

fn int(c: &CellValue) -> i64 {
    text(c)
        .parse::<f64>()
        .unwrap_or_else(|_| panic!("not a number: {c:?}")) as i64
}

fn text(c: &CellValue) -> String {
    match c {
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) => s.clone(),
        CellValue::Float(f) => f.to_string(),
        other => panic!("unexpected cell {other:?}"),
    }
}

fn first(out: &StatementOutcome) -> CellValue {
    out.result.as_ref().expect("a result set").rows[0][0].clone()
}

fn unique() -> String {
    format!(
        "tmx_board_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
}

async fn connect(params: &ConnectParams) -> Arc<dyn Session> {
    tablemax_lib::driver::connect(params)
        .await
        .unwrap()
        .sql()
        .unwrap()
        .clone()
}

async fn target(label: String, params: ConnectParams, timeout: Option<Duration>) -> Target {
    let kind = params.kind;
    let table = unique();
    let plain = connect(&params).await;
    let (cleanup, function) = match kind {
        DriverKind::Postgres => (
            vec![
                format!("DROP FUNCTION IF EXISTS {table}_f()"),
                format!("DROP SEQUENCE IF EXISTS {table}_seq"),
                format!("DROP TABLE IF EXISTS {table}_other"),
                format!("DROP TABLE IF EXISTS {table}"),
            ],
            format!(
                "CREATE FUNCTION {table}_f() RETURNS int LANGUAGE sql AS \
                 $$ INSERT INTO {table} (id, v) VALUES (100, 1); SELECT 1 $$"
            ),
        ),
        _ => (
            vec![
                format!("DROP FUNCTION IF EXISTS {table}_f"),
                format!("DROP TABLE IF EXISTS {table}_other"),
                format!("DROP TABLE IF EXISTS {table}"),
            ],
            // DETERMINISTIC: accepted with the binary log on.
            format!(
                "CREATE FUNCTION {table}_f() RETURNS INT MODIFIES SQL DATA DETERMINISTIC \
                 BEGIN INSERT INTO {table} (id, v) VALUES (100, 1); RETURN 1; END"
            ),
        ),
    };
    let cleanup = Cleanup {
        params: params.clone(),
        sql: cleanup,
    };
    for sql in [
        format!("CREATE TABLE {table} (id int PRIMARY KEY, v int)"),
        format!("INSERT INTO {table} (id, v) VALUES (1, 10), (2, 20), (3, 30)"),
        format!("CREATE TABLE {table}_other (id int PRIMARY KEY)"),
        format!("INSERT INTO {table}_other (id) VALUES (1), (2)"),
        function,
    ] {
        plain
            .execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("{label}: {sql}: {}", e.message));
    }
    if kind == DriverKind::Postgres {
        plain
            .execute(&format!("CREATE SEQUENCE {table}_seq"))
            .await
            .unwrap();
    }

    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let secrets = Arc::new(MemorySecretStore::new());
    let mut mgr = SessionManager::new(
        Arc::new(store),
        secrets.clone(),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    );
    if let Some(t) = timeout {
        mgr = mgr.with_widget_timeout(t);
    }
    let mgr = Arc::new(mgr);
    let cfg = ConnectionConfig {
        id: String::new(),
        name: label.clone(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: params.host.clone(),
        port: params.port,
        user: params.user.clone(),
        database: params.database.clone(),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let saved = mgr
        .save_connection(cfg, params.password.clone(), None)
        .await
        .unwrap();
    let ws = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id;
    let board = mgr
        .open_board_session(&ws)
        .await
        .unwrap_or_else(|e| panic!("{label}: board session: {}", e.message));
    Target {
        label,
        kind,
        params,
        mgr,
        secrets,
        connection_id: saved.id,
        ws,
        board,
        plain,
        table,
        _cleanup: cleanup,
        _dir: dir,
    }
}

/// PostgreSQL servers, then MySQL and MariaDB (URL order of `scripts/test-dbs.sh env`).
async fn targets(timeout: Option<Duration>) -> Vec<Target> {
    let mut out = Vec::new();
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        out.push(target(format!("pg {url}"), params, timeout).await);
    }
    for (i, url) in mysql_urls().into_iter().enumerate() {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        let params = params_from_url(&url, kind);
        out.push(target(format!("{kind:?} {url}"), params, timeout).await);
    }
    out
}

#[tokio::test]
async fn board_session_is_prepared() {
    for t in targets(None).await {
        let (sql, expected) = match t.kind {
            DriverKind::Postgres => ("SHOW statement_timeout", "30s".to_string()),
            DriverKind::MySql => ("SELECT @@SESSION.max_execution_time", "30000".into()),
            _ => ("SELECT @@SESSION.max_statement_time", "30".into()),
        };
        let got = first(&t.query_ok(sql).await);
        if t.kind == DriverKind::Postgres {
            assert_eq!(text(&got), expected, "{}", t.label);
        } else {
            assert_eq!(int(&got).to_string(), expected, "{}", t.label);
        }
        // Inside a read-only transaction.
        let ro = if t.kind == DriverKind::Postgres {
            "SHOW transaction_read_only"
        } else {
            "SELECT @@transaction_read_only"
        };
        let got = text(&first(&t.query_ok(ro).await));
        assert!(got == "on" || got == "1", "{}: {got}", t.label);
    }
}

/// The database refuses the write of a user function (PostgreSQL 25006, MySQL / MariaDB
/// 1792): `invalid`, so the board stops the widget instead of retrying it for ever.
#[tokio::test]
async fn writing_function_fails_through_board_query() {
    for t in targets(None).await {
        let e = t
            .query(&format!("SELECT {}_f()", t.table))
            .await
            .expect_err(&t.label);
        assert_eq!(e.kind, ErrorKind::Invalid, "{}: {}", t.label, e.message);
        let m = e.message.to_lowercase();
        assert!(
            m.contains("read-only") || m.contains("read only"),
            "{}: {m}",
            t.label
        );
        assert_eq!(t.count().await, 3, "{}", t.label);
        // A typo is not a refusal: retried by the board.
        let e = t.query("SELECT * FORM nowhere").await.expect_err(&t.label);
        assert_eq!(e.kind, ErrorKind::Query, "{}: {}", t.label, e.message);
        assert_eq!(int(&first(&t.query_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

/// #422's review (issue #253): what a read-only transaction does not stop never reaches
/// the server: no advisory or named lock is taken, no sequence moves.
#[tokio::test]
async fn side_effect_functions_never_reach_the_server() {
    for t in targets(None).await {
        let tb = &t.table;
        let refused = |e: AppError| {
            assert_eq!(e.kind, ErrorKind::Invalid, "{}: {}", t.label, e.message);
            assert_eq!(e.message, NOT_A_READ, "{}", t.label);
        };
        if t.kind == DriverKind::Postgres {
            refused(
                t.query("SELECT pg_advisory_lock(424253)")
                    .await
                    .unwrap_err(),
            );
            refused(
                t.query(&format!("SELECT nextval('{tb}_seq')"))
                    .await
                    .unwrap_err(),
            );
            refused(
                t.query("SELECT pg_terminate_backend(pg_backend_pid())")
                    .await
                    .unwrap_err(),
            );
            let locks = t
                .plain(
                    "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = 424253",
                )
                .await;
            assert_eq!(int(&first(&locks)), 0, "{}", t.label);
            let seq = t.plain(&format!("SELECT is_called FROM {tb}_seq")).await;
            assert_eq!(first(&seq), CellValue::Bool(false), "{}", t.label);
        } else {
            refused(
                t.query(&format!("SELECT GET_LOCK('{tb}', 0)"))
                    .await
                    .unwrap_err(),
            );
            let free = t.plain(&format!("SELECT IS_FREE_LOCK('{tb}')")).await;
            assert_eq!(int(&first(&free)), 1, "{}", t.label);
        }
        // The board session is still fine.
        assert_eq!(int(&first(&t.query_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

/// A widget never waits for the workspace: a grid write stuck on a row lock holds the
/// browse connection, and the board still answers; the write then goes through.
#[tokio::test]
async fn board_query_answers_while_browse_is_blocked() {
    for t in targets(None).await {
        let tb = t.table.clone();
        let holder = t.mgr.open_sql_session(&t.ws).await.unwrap();
        let begin = if t.is_mysql_family() {
            "START TRANSACTION"
        } else {
            "BEGIN"
        };
        let batch = |sql: Vec<String>| {
            let (mgr, sid) = (t.mgr.clone(), holder.clone());
            async move {
                mgr.execute_batch(&sid, sql, true, |e: ExecEvent| {
                    if let ExecEvent::StatementFailed { error, .. } = e {
                        panic!("holder: {}", error.message);
                    }
                })
                .await
                .unwrap()
            }
        };
        batch(vec![
            begin.to_string(),
            format!("UPDATE {tb} SET v = 11 WHERE id = 1"),
        ])
        .await;
        let browse = t.mgr.browse(&t.ws).await.unwrap();
        let blocked = {
            let sql = format!("UPDATE {tb} SET v = 12 WHERE id = 1");
            tokio::spawn(async move { browse.execute(&sql).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!blocked.is_finished(), "{}: the write should wait", t.label);
        let started = Instant::now();
        let out = t
            .query_ok(&format!("SELECT count(*) FROM {tb}_other"))
            .await;
        assert_eq!(int(&first(&out)), 2, "{}", t.label);
        let out = t.query_ok(&format!("SELECT count(*) FROM {tb}")).await;
        assert_eq!(int(&first(&out)), 3, "{}", t.label);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{}: {:?}",
            t.label,
            started.elapsed()
        );
        batch(vec!["ROLLBACK".to_string()]).await;
        tokio::time::timeout(Duration::from_secs(10), blocked)
            .await
            .expect("the write goes through once the lock is gone")
            .unwrap()
            .unwrap();
        let v = t.plain(&format!("SELECT v FROM {tb} WHERE id = 1")).await;
        assert_eq!(int(&first(&v)), 12, "{}", t.label);
    }
}

/// The server's time limit, set by the manager (1 s here), stops a long query; the board
/// hears a time limit (`query`), and the session runs the next query.
#[tokio::test]
async fn timeout_is_reported_as_a_query_error() {
    for t in targets(Some(Duration::from_secs(1))).await {
        let started = Instant::now();
        let e = t.query(t.long_query()).await.expect_err(&t.label);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{}: {:?}",
            t.label,
            started.elapsed()
        );
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Query, WIDGET_TIMED_OUT),
            "{}",
            t.label
        );
        assert_eq!(int(&first(&t.query_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

/// One query at a time on a board session, whatever the interface sends: the others are
/// refused before anything reaches the wire (`query`: retried, never `invalid`), so two
/// sequences never interleave (on PostgreSQL the driver pipelines calls, and a query once
/// landed after another one's `ROLLBACK`, read-write). The calls are confirmed: no safe
/// mode read, so they all reach the session's turn while the first query runs.
#[tokio::test]
async fn concurrent_board_query_is_refused() {
    for t in targets(None).await {
        let slow = if t.is_mysql_family() {
            "SELECT SLEEP(3)"
        } else {
            "SELECT pg_sleep(3)"
        };
        let first_run = {
            let (mgr, sid) = (t.mgr.clone(), t.board.clone());
            tokio::spawn(async move { mgr.board_query(&sid, slow, false).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut calls = Vec::new();
        for i in 0..16 {
            let (mgr, sid) = (t.mgr.clone(), t.board.clone());
            let sql = format!("SELECT {i}");
            calls.push(tokio::spawn(async move {
                mgr.board_query(&sid, &sql, true).await
            }));
        }
        for call in calls {
            match call.await.unwrap() {
                Ok(_) => panic!("{}: ran beside another query", t.label),
                Err(e) => {
                    assert_eq!(
                        (e.kind, e.message.as_str()),
                        (ErrorKind::Query, BOARD_QUERY_RUNNING),
                        "{}",
                        t.label
                    );
                }
            }
        }
        first_run.await.unwrap().unwrap();
        // Still inside read-only transactions, and nothing was written.
        let ro = if t.is_mysql_family() {
            "SELECT @@transaction_read_only"
        } else {
            "SHOW transaction_read_only"
        };
        let got = text(&first(&t.query_ok(ro).await));
        assert!(got == "on" || got == "1", "{}: {got}", t.label);
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

#[tokio::test]
async fn board_sessions_close_with_the_workspace() {
    for t in targets(None).await {
        t.mgr.close_workspace(&t.ws).await.unwrap();
        let e = t.query("SELECT 1").await.expect_err(&t.label);
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", t.label);
    }
}

/// A board follows the workspace's database: a switch closes its session (a query cut by
/// it answers at once) and a new one opens on the new database; query tabs keep theirs.
#[tokio::test]
async fn database_switch_closes_board_sessions() {
    for t in targets(None).await {
        if t.kind != DriverKind::Postgres {
            continue;
        }
        let tab = t.mgr.open_sql_session(&t.ws).await.unwrap();
        let running = {
            let (mgr, sid) = (t.mgr.clone(), t.board.clone());
            tokio::spawn(async move { mgr.board_query(&sid, "SELECT pg_sleep(20)", false).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let database = t.params.database.clone().expect("a test database");
        let started = Instant::now();
        t.mgr.switch_database(&t.ws, &database).await.unwrap();
        let e = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .expect("answers at once")
            .unwrap()
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(5), "{}", t.label);
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConnectionLost, BOARD_SESSION_CLOSED),
            "{}",
            t.label
        );
        assert_eq!(
            t.query("SELECT 1").await.unwrap_err().kind,
            ErrorKind::NotFound,
            "{}",
            t.label
        );
        let fresh = t.mgr.open_board_session(&t.ws).await.unwrap();
        let out = t.mgr.board_query(&fresh, "SELECT 1", false).await.unwrap();
        assert_eq!(int(&first(&out)), 1, "{}", t.label);
        t.mgr
            .execute_batch(&tab, vec!["SELECT 1".into()], false, |_| {})
            .await
            .unwrap();
    }
}

/// A board session opened with a wrong password reports it without the password or a
/// connection string.
#[tokio::test]
async fn errors_never_carry_secrets() {
    for t in targets(None).await {
        let marker = format!("tmx-wrong-{}", uuid::Uuid::new_v4().simple());
        t.secrets
            .set(
                &SecretKey::new(t.connection_id.clone(), SecretKind::DbPassword),
                &marker,
            )
            .unwrap();
        let e = t.mgr.open_board_session(&t.ws).await.expect_err(&t.label);
        assert!(!e.message.contains(&marker), "{}: {}", t.label, e.message);
        assert!(!e.message.contains("://"), "{}: {}", t.label, e.message);
    }
}
