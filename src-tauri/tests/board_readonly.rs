//! Metrics board widget queries (`driver::readonly`): only one read statement is sent,
//! every run sends its own read-only settings and server-side time limit, PostgreSQL and
//! MySQL / MariaDB queries run in a read-only transaction that always ends in `ROLLBACK`,
//! and a session runs one sequence at a time.
//! PostgreSQL, MySQL 8.4, MariaDB 11.4 and a temporary SQLite file.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;
#[path = "common/pg_refuser.rs"]
mod pg_refuser;
#[path = "common/stall_relay.rs"]
mod stall_relay;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls};
use pg_refuser::{Refused, Refuser};
use tablemax_lib::boards::{MAX_WIDGET_ROWS, NOT_A_READ};
use tablemax_lib::driver::readonly::{
    IDLE_LIMIT_FLOOR, NO_EXECUTABLE_COMMENTS, ROLLBACK_BOUND, ROLLBACK_TIMEOUT, WIDGET_TIMEOUT,
    prepare, run,
};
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
/// prepared by `readonly::prepare`. The table `tmx_board_<n>` holds three rows; on
/// PostgreSQL, MySQL and MariaDB the function `tmx_board_<n>_f()` inserts one.
struct Target {
    label: String,
    kind: DriverKind,
    params: ConnectParams,
    /// The time limit every `run` of this target passes.
    timeout: Duration,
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

    fn is_mysql_family(&self) -> bool {
        matches!(self.kind, DriverKind::MySql | DriverKind::MariaDb)
    }

    async fn plain(&self, sql: &str) -> StatementOutcome {
        self.plain
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {}", self.label, e.message))
    }

    async fn run(&self, sql: &str) -> Result<StatementOutcome, AppError> {
        run(self.board.as_ref(), sql, self.timeout).await
    }

    async fn run_ok(&self, sql: &str) -> StatementOutcome {
        self.run(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {:?} {}", self.label, e.kind, e.message))
    }

    /// Writes to the test table that pass the statement check and reach the database,
    /// which must refuse them: data-modifying `WITH` where the engine has it, and the
    /// writing function.
    fn writes(&self) -> Vec<String> {
        let tb = &self.table;
        let with_insert = format!(
            "WITH n(id, v) AS (VALUES (9, 90)) INSERT INTO {tb} (id, v) SELECT id, v FROM n"
        );
        let with_update = format!("WITH z AS (SELECT 0) UPDATE {tb} SET v = 0");
        let with_delete = format!("WITH z AS (SELECT 0) DELETE FROM {tb}");
        let function = format!("SELECT {tb}_f()");
        match self.kind {
            DriverKind::Postgres => vec![with_insert, with_update, with_delete, function],
            DriverKind::MySql => vec![function, with_update, with_delete],
            DriverKind::MariaDb => vec![function],
            _ => vec![with_insert, with_update, with_delete],
        }
    }

    /// The first of [`Target::writes`].
    fn insert(&self) -> String {
        self.writes().remove(0)
    }

    /// The database refuses `sql` as a write (not, say, as a syntax error).
    async fn refused(&self, sql: &str) {
        let e = self
            .run(sql)
            .await
            .expect_err(&format!("{}: {sql}", self.label));
        assert!(says_read_only(&e), "{}: {sql}: {}", self.label, e.message);
    }

    /// `run` refuses `sql` before sending anything.
    async fn not_sent(&self, sql: &str, message: &str) {
        let e = self
            .run(sql)
            .await
            .expect_err(&format!("{}: {sql}", self.label));
        assert_eq!(e.kind, ErrorKind::Invalid, "{}: {sql}", self.label);
        assert_eq!(e.message, message, "{}: {sql}", self.label);
    }

    /// Rows of the test table, read by the ordinary session.
    async fn count(&self) -> i64 {
        let out = self
            .plain(&format!("SELECT count(*) FROM {}", self.table))
            .await;
        int(&first(&out))
    }

    /// The board session's limit variable (MySQL / MariaDB).
    fn limit_variable(&self) -> &'static str {
        if self.is(DriverKind::MariaDb) {
            "max_statement_time"
        } else {
            "max_execution_time"
        }
    }
}

fn int(c: &CellValue) -> i64 {
    text(c)
        .parse()
        .unwrap_or_else(|_| panic!("not an integer: {c:?}"))
}

fn text(c: &CellValue) -> String {
    match c {
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) => s.clone(),
        CellValue::Float(f) => f.to_string(),
        other => panic!("unexpected cell {other:?}"),
    }
}

/// The first cell of a result.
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
    format!(
        "tmx_board_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    )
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
        other => unreachable!("{other:?}"),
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
    let (cleanup, function) = match kind {
        DriverKind::Postgres => (
            vec![
                format!("DROP FUNCTION IF EXISTS {table}_f()"),
                format!("DROP FUNCTION IF EXISTS {table}_rw()"),
                format!("DROP TABLE IF EXISTS {table}_ddl"),
                format!("DROP TABLE IF EXISTS {table}"),
            ],
            Some(format!(
                "CREATE FUNCTION {table}_f() RETURNS int LANGUAGE sql AS \
                 $$ INSERT INTO {table} (id, v) VALUES (100, 1); SELECT 1 $$"
            )),
        ),
        DriverKind::MySql | DriverKind::MariaDb => (
            vec![
                format!("DROP FUNCTION IF EXISTS {table}_f"),
                format!("DROP FUNCTION IF EXISTS {table}_g"),
                format!("DROP TABLE IF EXISTS {table}_ddl"),
                format!("DROP TABLE IF EXISTS {table}"),
            ],
            // DETERMINISTIC: accepted with the binary log on.
            Some(format!(
                "CREATE FUNCTION {table}_f() RETURNS INT MODIFIES SQL DATA DETERMINISTIC \
                 BEGIN INSERT INTO {table} (id, v) VALUES (100, 1); RETURN 1; END"
            )),
        ),
        // The temporary directory goes with the file; no stored functions.
        _ => (vec![], None),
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
    if let Some(function) = function {
        plain.execute(&function).await.unwrap();
    }
    let board = connect(&params).await;
    prepare(board.as_ref(), timeout)
        .await
        .unwrap_or_else(|e| panic!("{label}: prepare: {}", e.message));
    Target {
        label,
        kind,
        params,
        timeout,
        plain,
        board,
        table,
        _cleanup: cleanup,
        _dir: None,
    }
}

/// Every engine of the matrix, runs limited to `timeout`.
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
        tunnel: None,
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
        for sql in t.writes() {
            t.refused(&sql).await;
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
        let out = t.plain(&format!("SELECT sum(v) FROM {}", t.table)).await;
        assert_eq!(int(&first(&out)), 60, "{}", t.label);
    }
}

/// `safety::classify` does not look inside functions: the database refuses the write.
#[tokio::test]
async fn writing_functions_are_refused() {
    for t in targets(WIDGET_TIMEOUT).await {
        if t.is(DriverKind::Sqlite) {
            continue;
        }
        t.refused(&format!("SELECT {}_f()", t.table)).await;
        assert_eq!(t.count().await, 3, "{}", t.label);
        // The session is still usable.
        assert_eq!(int(&first(&t.run_ok("SELECT 1").await)), 1, "{}", t.label);
    }
}

/// Statements a read-only transaction does not stop never reach the database: one line
/// per family, each of which wrote, ran code or changed the server when it got through.
#[tokio::test]
async fn what_a_transaction_does_not_stop_is_never_sent() {
    for t in targets(WIDGET_TIMEOUT).await {
        let tb = &t.table;
        let mut lines = vec![
            format!("INSERT INTO {tb} (id, v) VALUES (60, 1)"),
            format!("CREATE TABLE {tb}_ddl (a int)"),
            format!("DROP TABLE {tb}"),
            format!("SELECT 1; INSERT INTO {tb} (id, v) VALUES (60, 1)"),
            "CALL p()".to_string(),
            "SET autocommit = 0".to_string(),
        ];
        let mut hidden = vec![];
        match t.kind {
            DriverKind::Postgres => lines.extend([
                "COPY (SELECT 1) TO '/tmp/tmx_board_copy'".to_string(),
                format!("COPY {tb} TO PROGRAM 'cat > /tmp/tmx_board_copy'"),
                "CHECKPOINT".to_string(),
                "PREPARE tmx_board_q AS SELECT 1".to_string(),
                "PREPARE TRANSACTION 'tmx_board_x'".to_string(),
                "SET TRANSACTION READ WRITE".to_string(),
                format!("/* /* */ SELECT 1 */ DELETE FROM {tb}"),
            ]),
            DriverKind::MySql | DriverKind::MariaDb => {
                lines.extend([
                    format!(
                        "BEGIN NOT ATOMIC START TRANSACTION READ WRITE; \
                         INSERT INTO {tb} (id, v) VALUES (61, 1); COMMIT; END"
                    ),
                    format!("IF 1 THEN INSERT INTO {tb} (id, v) VALUES (62, 1); END IF"),
                    "DO SLEEP(3)".to_string(),
                    "SET STATEMENT max_statement_time = 0 FOR SELECT SLEEP(3)".to_string(),
                    "FLUSH LOGS".to_string(),
                    "SET GLOBAL max_connections = 151".to_string(),
                    format!("HANDLER {tb} OPEN"),
                    "SELECT 1 INTO OUTFILE '/tmp/tmx_board_outfile'".to_string(),
                    // From the guard's fuzz corpus (`mysql_guard_fuzz.rs`): a line comment
                    // ends at `\n` only.
                    format!("# \r SELECT 1 /* \n INSERT INTO {tb} (id, v) VALUES (72, 1) # */"),
                ]);
                hidden.extend([
                    // From the fuzz corpus: committed a row through the first version of
                    // this sequence on MySQL 8.4.
                    format!(
                        "SELECT 1 /*!99999 /* */ # */; START TRANSACTION READ WRITE; \
                         INSERT INTO {tb} (id, v) VALUES (70, 1); COMMIT"
                    ),
                    format!(
                        "SELECT 1 /*!99999 ' */ /*! ' */ ' */ ; \
                         INSERT INTO {tb} (id, v) VALUES (71, 1) -- '"
                    ),
                    "SELECT /*+ SET_VAR(max_execution_time = 0) */ 1".to_string(),
                ]);
            }
            _ => lines.extend([
                "PRAGMA journal_mode = WAL".to_string(),
                "PRAGMA query_only = OFF".to_string(),
                "EXPLAIN PRAGMA query_only = 0".to_string(),
                "SELECT 1; PRAGMA locking_mode = EXCLUSIVE".to_string(),
            ]),
        }
        for sql in &lines {
            t.not_sent(sql, NOT_A_READ).await;
        }
        for sql in &hidden {
            t.not_sent(sql, NO_EXECUTABLE_COMMENTS).await;
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
        let probe = t.plain.execute(&format!("SELECT * FROM {tb}_ddl")).await;
        assert!(probe.is_err(), "{}: the table was created", t.label);
        if t.is_mysql_family() {
            let autocommit = t.run_ok("SELECT @@SESSION.autocommit").await;
            assert_eq!(int(&first(&autocommit)), 1, "{}", t.label);
        }
    }
}

/// `EXPLAIN ANALYZE` runs its statement: still inside the read-only transaction.
#[tokio::test]
async fn explain_analyze_stays_read_only() {
    for t in targets(WIDGET_TIMEOUT).await {
        if t.is(DriverKind::Sqlite) {
            continue;
        }
        let tb = &t.table;
        for sql in [
            format!("EXPLAIN ANALYZE UPDATE {tb} SET v = 0"),
            format!("EXPLAIN ANALYZE DELETE FROM {tb}"),
            format!("EXPLAIN ANALYZE SELECT {tb}_f()"),
        ] {
            t.run(&sql).await.expect_err(&sql);
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
        let out = t.plain(&format!("SELECT sum(v) FROM {tb}")).await;
        assert_eq!(int(&first(&out)), 60, "{}", t.label);
    }
}

/// A session that was never prepared is held to the same rules: `run` sends its settings
/// itself (on SQLite a fresh connection is not `query_only`).
#[tokio::test]
async fn unprepared_session_cannot_write() {
    for t in targets(WIDGET_TIMEOUT).await {
        let fresh = connect(&t.params).await;
        let e = run(fresh.as_ref(), &t.insert(), t.timeout)
            .await
            .expect_err("refused");
        assert!(says_read_only(&e), "{}: {}", t.label, e.message);
        assert_eq!(t.count().await, 3, "{}", t.label);
        let _ = fresh.close().await;
    }
}

/// Runs sharing a session take turns: none of them ends up outside its transaction (on
/// PostgreSQL the driver pipelines concurrent calls on one connection).
#[tokio::test]
async fn concurrent_run_cannot_escape_the_transaction() {
    for t in targets(WIDGET_TIMEOUT).await {
        let insert = t.insert();
        let mut tasks = Vec::new();
        for i in 0..24 {
            let board = t.board.clone();
            let sql = if i % 2 == 0 {
                insert.clone()
            } else {
                "SELECT 1".to_string()
            };
            let timeout = t.timeout;
            tasks.push(tokio::spawn(async move {
                (i, run(board.as_ref(), &sql, timeout).await)
            }));
        }
        for task in tasks {
            let (i, res) = task.await.unwrap();
            if i % 2 == 0 {
                let e = res.expect_err("a write");
                assert!(says_read_only(&e), "{}: {}", t.label, e.message);
            } else {
                res.unwrap_or_else(|e| panic!("{}: {}", t.label, e.message));
            }
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

/// Whatever changed the board session's settings since the last run (a widget, a stored
/// function, anything sent on the session) does not carry over: every run sets them again.
/// PostgreSQL rolls a `set_config` back; MySQL and MariaDB keep session variables across a
/// `ROLLBACK`, and SQLite keeps `query_only` off once switched off.
#[tokio::test]
async fn setting_changes_do_not_survive() {
    for t in targets(WIDGET_TIMEOUT).await {
        let tb = &t.table;
        match t.kind {
            DriverKind::Postgres => {
                t.run_ok("SELECT set_config('statement_timeout', '0', false)")
                    .await;
                let timeout = t.run_ok("SHOW statement_timeout").await;
                assert_eq!(text(&first(&timeout)), "30s", "{}", t.label);
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let var = t.limit_variable();
                // A widget's stored function lifts the limit; the next run sets it again.
                t.plain(&format!(
                    "CREATE FUNCTION {tb}_g() RETURNS INT NO SQL DETERMINISTIC \
                     BEGIN SET SESSION {var} = 0; RETURN 1; END"
                ))
                .await;
                t.run_ok(&format!("SELECT {tb}_g()")).await;
                let limit = t.run_ok(&format!("SELECT @@SESSION.{var}")).await;
                let limit: f64 = text(&first(&limit)).parse().unwrap();
                assert_ne!(limit, 0.0, "{}", t.label);
                // The session switched to read-write and no limit, outside any run.
                t.board
                    .execute(&format!("SET SESSION {var} = 0"))
                    .await
                    .unwrap();
                t.board
                    .execute("SET SESSION TRANSACTION READ WRITE")
                    .await
                    .unwrap();
                let ro = t.run_ok("SELECT @@SESSION.transaction_read_only").await;
                assert_eq!(int(&first(&ro)), 1, "{}", t.label);
                t.refused(&t.insert()).await;
                let limit = t.run_ok(&format!("SELECT @@SESSION.{var}")).await;
                let limit: f64 = text(&first(&limit)).parse().unwrap();
                assert_ne!(limit, 0.0, "{}", t.label);
            }
            DriverKind::Sqlite => {
                t.board.execute("PRAGMA query_only = OFF").await.unwrap();
                t.refused(&t.insert()).await;
            }
            _ => unreachable!(),
        }
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

/// PostgreSQL: nothing outlives a run on the session (behind a transaction-pooling proxy
/// a session setting would reach other clients): outside a run the board session shows
/// the server's defaults, like an ordinary session.
#[tokio::test]
async fn postgres_settings_stay_inside_the_transaction() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is(DriverKind::Postgres) {
            continue;
        }
        t.run_ok("SELECT 1").await;
        for name in [
            "statement_timeout",
            "idle_in_transaction_session_timeout",
            "default_transaction_read_only",
            "transaction_read_only",
        ] {
            let show = format!("SHOW {name}");
            let expected = text(&first(&t.plain(&show).await));
            let seen = text(&first(&t.board.execute(&show).await.unwrap()));
            assert_eq!(seen, expected, "{}: {name}", t.label);
        }
        // Inside a run, the limits are set.
        let inside = t.run_ok("SHOW idle_in_transaction_session_timeout").await;
        assert_eq!(text(&first(&inside)), "30s", "{}", t.label);
    }
}

/// PostgreSQL refuses to switch a transaction to read-write once it has run a query: the
/// run's own `set_config` query comes first, so a widget cannot do it, directly or from a
/// function. (`SET TRANSACTION …` itself is not a read and is never sent.)
#[tokio::test]
async fn read_write_switch_is_refused() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is(DriverKind::Postgres) {
            continue;
        }
        let tb = &t.table;
        let sql = "SELECT set_config('transaction_read_only', 'off', true)";
        let e = t.run(sql).await.expect_err(sql);
        assert!(
            e.message.contains("before any query"),
            "{}: {}",
            t.label,
            e.message
        );
        t.plain(&format!(
            "CREATE FUNCTION {tb}_rw() RETURNS int LANGUAGE sql AS \
             $$ SELECT set_config('transaction_read_only', 'off', true); \
             INSERT INTO {tb} (id, v) VALUES (100, 1); SELECT 1 $$"
        ))
        .await;
        t.run(&format!("SELECT {tb}_rw()"))
            .await
            .expect_err("a read-write switch inside a function");
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

/// PostgreSQL: a run dropped before its `ROLLBACK` leaves a transaction open; its idle
/// limit makes the server end the session instead of keeping it open.
#[tokio::test]
async fn abandoned_run_is_ended_by_the_server() {
    for t in targets(Duration::from_secs(3)).await {
        if !t.is(DriverKind::Postgres) {
            continue;
        }
        let dropped = tokio::time::timeout(Duration::from_millis(1500), t.run("SELECT pg_sleep(2)"))
            .await;
        assert!(dropped.is_err(), "{}: the run must be dropped mid-query", t.label);
        // Never send anything meanwhile: a statement would reset the idle timer.
        let deadline = Instant::now() + IDLE_LIMIT_FLOOR + Duration::from_secs(10);
        while !t.board.is_lost() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(t.board.is_lost(), "{}: the transaction stayed open", t.label);
        assert_eq!(t.count().await, 3, "{}", t.label);
    }
}

/// SQLite: `query_only` stops data writes only. Pragmas, `VACUUM INTO` and `ATTACH`
/// never reach the database.
#[tokio::test]
async fn sqlite_refuses_pragmas_and_file_writes() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is(DriverKind::Sqlite) {
            continue;
        }
        let dir = t._dir.as_ref().unwrap().path();
        let copy = dir.join("copy.db");
        let other = dir.join("other.db");
        for sql in [
            "PRAGMA journal_mode = WAL".to_string(),
            format!("VACUUM INTO '{}'", copy.display()),
            format!("ATTACH DATABASE '{}' AS o", other.display()),
        ] {
            t.not_sent(&sql, NOT_A_READ).await;
        }
        let mode = t.plain("PRAGMA journal_mode").await;
        assert_eq!(text(&first(&mode)), "delete");
        assert!(!copy.exists(), "VACUUM INTO created {copy:?}");
        assert!(!other.exists(), "ATTACH created {other:?}");
        // Pragma values stay readable through their table-valued functions.
        let size = t.run_ok("SELECT * FROM pragma_page_count").await;
        assert!(int(&first(&size)) > 0);
    }
}

/// SQLite compiles a second statement before refusing it, and some pragmas act while
/// compiled: nothing after a `;` is ever sent.
#[tokio::test]
async fn sqlite_tail_is_never_compiled() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is(DriverKind::Sqlite) {
            continue;
        }
        for sql in [
            "SELECT 1; PRAGMA locking_mode = EXCLUSIVE",
            "SELECT 1; PRAGMA query_only = OFF",
            "SELECT 1 /* ; */ ; -- x\n PRAGMA locking_mode = EXCLUSIVE",
        ] {
            t.not_sent(sql, NOT_A_READ).await;
        }
        t.run_ok("SELECT count(*) FROM pragma_page_count").await;
        let mode = t.run_ok("SELECT * FROM pragma_locking_mode").await;
        assert_eq!(text(&first(&mode)), "normal");
        // Another connection still writes (an exclusive lock would block it).
        t.plain(&format!("INSERT INTO {} (id, v) VALUES (50, 1)", t.table))
            .await;
        assert_eq!(t.count().await, 4);
        t.refused(&t.insert()).await;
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
            DriverKind::Sqlite => ("SELECT * FROM pragma_query_only", 1.0),
            other => unreachable!("{other:?}"),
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
/// An error found while the statement is parsed (an unknown table: the usual widget typo)
/// keeps its own message: on PostgreSQL it aborts the transaction before the driver's
/// fallback runs, which then only met "current transaction is aborted".
#[tokio::test]
async fn session_is_usable_after_an_error() {
    for t in targets(WIDGET_TIMEOUT).await {
        let missing = format!("{}_missing", t.table);
        let mut failing = vec![format!("SELECT * FROM {missing}")];
        if t.is(DriverKind::Postgres) {
            failing.push("SELECT 1 / 0".to_string());
        }
        for sql in &failing {
            for _ in 0..2 {
                let e = t.run(sql).await.expect_err(sql);
                assert_eq!(e.kind, ErrorKind::Query, "{}: {}", t.label, e.message);
                assert!(
                    !e.message.contains("current transaction is aborted"),
                    "{}: {}",
                    t.label,
                    e.message
                );
                let out = t
                    .run_ok(&format!("SELECT count(*) FROM {}", t.table))
                    .await;
                assert_eq!(int(&first(&out)), 3, "{}", t.label);
            }
        }
        let e = t.run(&failing[0]).await.unwrap_err();
        assert!(e.message.contains(&missing), "{}: {}", t.label, e.message);
    }
}

#[tokio::test]
async fn cancel_rolls_back_and_session_survives() {
    for t in targets(WIDGET_TIMEOUT).await {
        let board = t.board.clone();
        let sql = long_query(t.kind);
        let timeout = t.timeout;
        let start = Instant::now();
        let task = tokio::spawn(async move { run(board.as_ref(), sql, timeout).await });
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
        let out = t
            .run_ok(&format!("SELECT count(*) FROM {}", t.table))
            .await;
        assert_eq!(int(&first(&out)), 3, "{}", t.label);
    }
}

/// A `ROLLBACK` that gets no reply (a stalled link: no answer, no error) ends the run
/// within [`ROLLBACK_TIMEOUT`] and the close's bound: the session is closed and the run
/// reports `ConnectionLost`, and the server, whose connection closes with it, ends the
/// transaction (#821).
#[tokio::test]
async fn rollback_without_reply_is_bounded() {
    let mut servers: Vec<(String, ConnectParams)> = pg_urls()
        .into_iter()
        .map(|u| (format!("pg {u}"), params_from_url(&u, DriverKind::Postgres)))
        .collect();
    for (i, url) in mysql_urls().into_iter().enumerate() {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        servers.push((format!("{kind:?} {url}"), params_from_url(&url, kind)));
    }
    for (label, server) in servers {
        let relay = stall_relay::Staller::start(&server, b"ROLLBACK").await;
        let board = connect(&relay.params(&server)).await;
        prepare(board.as_ref(), WIDGET_TIMEOUT)
            .await
            .unwrap_or_else(|e| panic!("{label}: prepare: {}", e.message));
        let pg = server.kind == DriverKind::Postgres;
        let me = board
            .execute(if pg {
                "SELECT pg_backend_pid()"
            } else {
                "SELECT CONNECTION_ID()"
            })
            .await
            .unwrap();
        let me = int(&first(&me));
        relay.arm();
        let started = Instant::now();
        let res = tokio::time::timeout(
            4 * ROLLBACK_TIMEOUT,
            run(board.as_ref(), "SELECT 1", WIDGET_TIMEOUT),
        )
        .await
        .unwrap_or_else(|_| panic!("{label}: the run never ended"));
        let took = started.elapsed();
        let e = res.expect_err(&label);
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{label}: {}", e.message);
        assert!(took >= ROLLBACK_TIMEOUT, "{label}: {took:?}");
        assert!(took < 3 * ROLLBACK_TIMEOUT, "{label}: {took:?}");
        assert!(board.is_lost(), "{label}");
        assert_eq!(relay.stalled(), 1, "{label}");
        // The server's side of the connection goes away with its transaction.
        let plain = connect(&server).await;
        let gone = if pg {
            format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {me}")
        } else {
            format!("SELECT count(*) FROM information_schema.processlist WHERE id = {me}")
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = int(&first(&plain.execute(&gone).await.unwrap()));
            if left == 0 {
                break;
            }
            assert!(Instant::now() < deadline, "{label}: server session {me} still there");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let _ = plain.close().await;
    }
}

/// One value read on `s` outside `readonly` (`execute`), as text.
async fn scalar(s: &Arc<dyn Session>, sql: &str) -> String {
    text(&first(&s.execute(sql).await.unwrap()))
}

/// Late cancels can refuse several `ROLLBACK`s of a widget in a row (#688). PostgreSQL
/// (a relay has the server refuse the `ROLLBACK`s with 57014, the transaction still
/// open): the `ROLLBACK` is sent again and the session kept, same backend, out of the
/// read-only transaction; refused for longer than `ROLLBACK_BOUND`, the session is closed
/// and its backend leaves the server, so no transaction outlives the widget.
#[tokio::test]
async fn refused_rollbacks_never_leave_the_transaction_open() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let relay = Refuser::start(&params, Refused::RollbackByServer).await;
        let board = connect(&relay.params(&params)).await;
        let watch = connect(&params).await;
        let pid = scalar(&board, "SELECT pg_backend_pid()::text").await;
        for refused in [3, 5] {
            relay.refuse(refused);
            let out = run(board.as_ref(), "SELECT 1", WIDGET_TIMEOUT).await;
            assert_eq!(int(&first(&out.unwrap())), 1, "{refused} refused");
            assert_eq!(relay.left(), 0, "{refused} refused");
            assert!(!board.is_lost(), "{refused} refused");
            assert_eq!(scalar(&board, "SELECT pg_backend_pid()::text").await, pid);
            // Outside the read-only transaction: the session's default again.
            assert_eq!(scalar(&board, "SHOW transaction_read_only").await, "off");
        }

        relay.refuse(usize::MAX);
        let started = Instant::now();
        let e = run(board.as_ref(), "SELECT 1", WIDGET_TIMEOUT).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(started.elapsed() >= ROLLBACK_BOUND, "{:?}", started.elapsed());
        assert_eq!(
            board.execute("SELECT 1").await.unwrap_err().kind,
            ErrorKind::ConnectionLost
        );
        let mut gone = false;
        for _ in 0..100 {
            let sql = format!("SELECT count(*)::text FROM pg_stat_activity WHERE pid = {pid}");
            if scalar(&watch, &sql).await == "0" {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone, "backend {pid} still in pg_stat_activity after 5 s");
        let _ = watch.close().await;
    }
}

/// MySQL / MariaDB: `completion_type` turns a plain `ROLLBACK` into `ROLLBACK AND CHAIN`
/// (1: a new transaction opens at once) or `ROLLBACK RELEASE` (2: the server closes the
/// session). Whatever the session's value, a run ends outside any transaction, on a
/// session that is still open (#820).
#[tokio::test]
async fn rollback_ignores_completion_type() {
    for t in targets(WIDGET_TIMEOUT).await {
        if !t.is_mysql_family() {
            continue;
        }
        // The probe sees an open transaction.
        t.board.execute("START TRANSACTION").await.unwrap();
        assert!(in_transaction(&t).await, "{}", t.label);
        t.board.execute("ROLLBACK").await.unwrap();
        assert!(!in_transaction(&t).await, "{}", t.label);
        for completion_type in [0, 1, 2] {
            let label = format!("{} completion_type = {completion_type}", t.label);
            t.board
                .execute(&format!("SET SESSION completion_type = {completion_type}"))
                .await
                .unwrap_or_else(|e| panic!("{label}: {}", e.message));
            let out = t
                .run_ok(&format!("SELECT count(*) FROM {}", t.table))
                .await;
            assert_eq!(int(&first(&out)), 3, "{label}");
            assert!(!t.board.is_lost(), "{label}");
            assert!(!in_transaction(&t).await, "{label}");
            // Still open: the next run gets its rows.
            let out = t
                .run_ok(&format!("SELECT count(*) FROM {}", t.table))
                .await;
            assert_eq!(int(&first(&out)), 3, "{label}");
        }
    }
}

/// Whether the board session is inside a transaction, asked on the session itself.
/// MariaDB has `@@in_transaction`. MySQL refuses to change the characteristics of the next
/// transaction while one is open (error 1568); outside one, `SET TRANSACTION READ ONLY` is
/// what the next run asks for anyway. (`information_schema.innodb_trx` does not list a
/// read-only transaction that wrote nothing.)
async fn in_transaction(t: &Target) -> bool {
    let sql = if t.is(DriverKind::MariaDb) {
        "SELECT @@in_transaction"
    } else {
        "SET TRANSACTION READ ONLY"
    };
    match t.board.execute(sql).await {
        Ok(out) if t.is(DriverKind::MariaDb) => int(&first(&out)) != 0,
        Ok(_) => false,
        Err(e) if e.message.contains("while a transaction is in progress") => true,
        Err(e) => panic!("{}: {sql}: {}", t.label, e.message),
    }
}
