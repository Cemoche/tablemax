//! `Session::stream_rows` on every engine (PostgreSQL, MySQL, MariaDB, SQLite, ClickHouse): every row
//! past the SQL-tab cap, whole values, bound parameters, rows delivered while the statement
//! still runs, cancellation, a reader that goes away, and the one-statement rule.
//!
//! Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB/ClickHouse database,
//! SQLite file)
//! holding `big` (`ROWS` rows: `id`, `label`). `big a CROSS JOIN big b` is the result too
//! large to hold: 625 million rows (about 12 GB as text), which no driver could read
//! before sending its first batch. Schemas are dropped at the end, even when an assertion
//! fails.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{clickhouse_urls, mysql_urls, params_from_url, pg_urls, ssl, unique_schema};
use tablemax_lib::driver::clickhouse::session::ClickHouseSession;
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, SqlParam, Statement, build_page,
};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{
    ByteBudget, ColumnMeta, ConnectParams, Dialect, DriverKind, ObjectRef, PageRequest,
    RowBatch, RowSender, STREAM_BATCH_ROWS, STREAM_IN_FLIGHT_BYTES, STREAM_QUEUE, Session,
    SortDir,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::CANCEL_RESEND_INTERVAL;
use tablemax_lib::value::{BYTES_PREVIEW, CellValue, MAX_RESULT_ROWS, TEXT_PREVIEW_CHARS};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const ROWS: usize = 25_000;
/// Long enough for a slow CI runner, far too short to read 625 million rows.
const DEADLINE: Duration = Duration::from_secs(30);
/// How soon a statement whose reader went away must be gone from the server.
const STATEMENT_STOPS: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------

/// Drops the test schema/database on drop (a fresh connection on its own runtime).
struct Cleanup {
    params: ConnectParams,
    sql: String,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let (params, sql) = (self.params.clone(), self.sql.clone());
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let s = connect_server(&params).await;
                if let Ok(s) = s {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// A session on the server of `params` (PostgreSQL, MySQL / MariaDB, ClickHouse).
async fn connect_server(params: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    match params.kind {
        DriverKind::Postgres => connect_postgres(params).await,
        DriverKind::ClickHouse => Ok(Arc::new(ClickHouseSession::connect(params).await?)),
        _ => connect_mysql(params).await,
    }
}

struct Fx {
    s: Arc<dyn Session>,
    kind: DriverKind,
    schema: String,
    /// Server engines: to open a second connection.
    params: Option<ConnectParams>,
    /// SQLite: the database file.
    path: Option<std::path::PathBuf>,
    _cleanup: Option<Cleanup>,
    _dir: Option<tempfile::TempDir>,
}

impl Fx {
    fn d(&self) -> Dialect {
        self.s.dialect()
    }

    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.schema.clone()),
            name: name.into(),
        }
    }

    fn q(&self, name: &str) -> String {
        tablemax_lib::driver::sql::qualified(self.d(), &self.obj(name))
    }

    async fn run(&self, sql: &str) {
        self.s
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql:.200}: {e:?}", self.kind));
    }

    /// `big` with ids 1..=ROWS and labels `row <id>`.
    async fn seed(&self) {
        let big = self.q("big");
        match self.kind {
            DriverKind::Postgres => {
                self.run(&format!(
                    "CREATE TABLE {big} (id integer PRIMARY KEY, label text NOT NULL)"
                ))
                .await;
                self.run(&format!(
                    "INSERT INTO {big} SELECT g, 'row ' || g FROM generate_series(1, {ROWS}) g"
                ))
                .await;
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let digits = self.q("digits");
                self.run(&format!(
                    "CREATE TABLE {big} (id int PRIMARY KEY, label varchar(32) NOT NULL)"
                ))
                .await;
                self.run(&format!("CREATE TABLE {digits} (n int)")).await;
                self.run(&format!(
                    "INSERT INTO {digits} VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)"
                ))
                .await;
                self.run(&format!(
                    "INSERT INTO {big} SELECT x, CONCAT('row ', x) FROM (\
                     SELECT a.n + 10 * b.n + 100 * c.n + 1000 * d.n + 10000 * e.n + 1 AS x \
                     FROM {digits} a, {digits} b, {digits} c, {digits} d, {digits} e) s \
                     WHERE x <= {ROWS}"
                ))
                .await;
            }
            DriverKind::ClickHouse => {
                self.run(&format!(
                    "CREATE TABLE {big} (id UInt32, label String) ENGINE = MergeTree ORDER BY id"
                ))
                .await;
                self.run(&format!(
                    "INSERT INTO {big} SELECT number + 1, concat('row ', toString(number + 1)) \
                     FROM numbers({ROWS})"
                ))
                .await;
            }
            _ => {
                self.run(&format!(
                    "CREATE TABLE {big} (id INTEGER PRIMARY KEY, label TEXT NOT NULL)"
                ))
                .await;
                self.run(&format!(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
                     WHERE x < {ROWS}) INSERT INTO {big} SELECT x, 'row ' || x FROM c"
                ))
                .await;
            }
        }
    }

    /// Every row of `big`, by id.
    fn all_big(&self) -> Statement {
        plain(format!(
            "SELECT id, label FROM {} ORDER BY id",
            self.q("big")
        ))
    }

    /// 625 million rows, produced as they are read (no sort, no grouping).
    fn endless(&self) -> Statement {
        let big = self.q("big");
        plain(format!("SELECT a.id, b.id FROM {big} a CROSS JOIN {big} b"))
    }

    async fn count_big(&self) -> CellValue {
        let rs = self
            .s
            .query(&plain(format!("SELECT COUNT(*) FROM {}", self.q("big"))))
            .await
            .unwrap();
        rs.rows[0][0].clone()
    }

    /// One value of a query on the session.
    async fn scalar(&self, sql: &str) -> CellValue {
        let rs = self
            .s
            .query(&plain(sql.into()))
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql}: {e:?}", self.kind));
        rs.rows[0][0].clone()
    }

    /// The server's id of the session (PostgreSQL backend pid, MySQL connection id).
    async fn backend_id(&self) -> Option<CellValue> {
        match self.kind {
            DriverKind::Postgres => Some(self.scalar("SELECT pg_backend_pid()").await),
            DriverKind::MySql | DriverKind::MariaDb => {
                Some(self.scalar("SELECT CONNECTION_ID()").await)
            }
            _ => None,
        }
    }

    /// A second connection to the same server.
    async fn other(&self) -> Arc<dyn Session> {
        let p = self.params.as_ref().expect("a server engine");
        connect_server(p).await.unwrap()
    }

    /// Seen from another connection, the session (`id`, from [`Self::backend_id`]) holds
    /// no lock and no open transaction: idle, and `big` can be locked for writing at once.
    async fn assert_released(&self, id: Option<CellValue>) {
        let k = self.kind;
        let value = |rs: tablemax_lib::driver::ResultSet| rs.rows[0][0].clone();
        match k {
            DriverKind::Postgres => {
                let id = sql_int(&id.expect("pid"));
                let o = self.other().await;
                let state = o
                    .query(&plain(format!(
                        "SELECT state FROM pg_stat_activity WHERE pid = {id}"
                    )))
                    .await
                    .unwrap();
                assert_eq!(value(state), CellValue::Text("idle".into()), "{k:?}");
                let locks = o
                    .query(&plain(format!(
                        "SELECT count(*) FROM pg_locks WHERE pid = {id}"
                    )))
                    .await
                    .unwrap();
                assert_eq!(value(locks), CellValue::Int(0), "{k:?}: locks left");
                o.close().await.unwrap();
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let id = sql_int(&id.expect("connection id"));
                let o = self.other().await;
                let trx = o
                    .query(&plain(format!(
                        "SELECT COUNT(*) FROM information_schema.INNODB_TRX \
                         WHERE trx_mysql_thread_id = {id}"
                    )))
                    .await
                    .unwrap();
                assert_eq!(value(trx), CellValue::Int(0), "{k:?}: open transaction");
                let command = o
                    .query(&plain(format!(
                        "SELECT COMMAND FROM information_schema.PROCESSLIST WHERE ID = {id}"
                    )))
                    .await
                    .unwrap();
                assert_eq!(value(command), CellValue::Text("Sleep".into()), "{k:?}");
                // A metadata lock left on `big` would make this wait, then fail.
                o.execute("SET SESSION lock_wait_timeout = 5")
                    .await
                    .unwrap();
                o.execute(&format!("LOCK TABLES {} WRITE", self.q("big")))
                    .await
                    .unwrap_or_else(|e| panic!("{k:?}: big still locked: {e:?}"));
                o.execute("UNLOCK TABLES").await.unwrap();
                o.close().await.unwrap();
            }
            DriverKind::ClickHouse => {
                // No transaction or lock: the server runs nothing of the test's database any
                // more (the stream's query is gone, killed or ended).
                let o = self.other().await;
                let schema = self.schema.clone();
                let gone = tokio::time::timeout(STATEMENT_STOPS, async {
                    loop {
                        let rs = o
                            .query(&plain(format!(
                                "SELECT count() FROM system.processes \
                                 WHERE position(query, '{schema}') > 0 \
                                 AND position(query, 'system.processes') = 0"
                            )))
                            .await
                            .unwrap();
                        if rs.rows[0][0] == CellValue::Int(0) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                })
                .await;
                assert!(gone.is_ok(), "{k:?}: the query still runs on the server");
                o.close().await.unwrap();
            }
            _ => {
                // An unfinished statement or open transaction would hold a SHARED lock.
                let c = rusqlite::Connection::open(self.path.as_ref().unwrap()).unwrap();
                c.busy_timeout(Duration::ZERO).unwrap();
                c.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
                    .unwrap_or_else(|e| panic!("{k:?}: database still locked: {e}"));
            }
        }
    }

    /// After a reader went away. PostgreSQL and SQLite: the session is released and
    /// usable. MySQL / MariaDB: its connection was closed unread (#646): the session is
    /// lost and the server no longer has the connection (so no lock, no transaction).
    async fn assert_after_reader_gone(&self, id: Option<CellValue>) {
        let k = self.kind;
        if !matches!(k, DriverKind::MySql | DriverKind::MariaDb) {
            self.assert_released(id).await;
            return self.assert_usable().await;
        }
        let e = self
            .s
            .query(&plain("SELECT 1".into()))
            .await
            .expect_err("the session is lost");
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{k:?}");
        let id = sql_int(&id.expect("connection id"));
        let o = self.other().await;
        // The statement stops within a few seconds of the reader leaving (the close stops
        // it at its next write, the KILL in any phase), not when the result would end.
        let stopped = tokio::time::timeout(STATEMENT_STOPS, async {
            loop {
                let rs = o
                    .query(&plain(format!(
                        "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                         WHERE ID = {id} AND INFO IS NOT NULL"
                    )))
                    .await
                    .unwrap();
                if rs.rows[0][0] == CellValue::Int(0) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert!(stopped.is_ok(), "{k:?}: the statement still runs on the server");
        let gone = tokio::time::timeout(DEADLINE, async {
            loop {
                let rs = o
                    .query(&plain(format!(
                        "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = {id}"
                    )))
                    .await
                    .unwrap();
                if rs.rows[0][0] == CellValue::Int(0) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await;
        assert!(gone.is_ok(), "{k:?}: the server still has the connection");
        o.close().await.unwrap();
    }

    /// The session answers a plain query, then streams `big` whole.
    async fn assert_usable(&self) {
        let k = self.kind;
        let one = self
            .s
            .query(&plain("SELECT 1".into()))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: session unusable: {e:?}"));
        assert_eq!(one.rows, vec![vec![CellValue::Int(1)]], "{k:?}");
        let (task, rx) = spawn_stream(&self.s, self.all_big(), STREAM_QUEUE);
        let (_, rows) = collect(k, rx).await;
        assert_eq!(rows.len(), ROWS, "{k:?}");
        assert_eq!(task.await.unwrap().unwrap(), ROWS as u64, "{k:?}");
    }
}

fn sql_int(v: &CellValue) -> i64 {
    match v {
        CellValue::Int(n) => *n,
        other => panic!("not an int: {other:?}"),
    }
}

fn plain(sql: String) -> Statement {
    Statement {
        sql,
        params: vec![],
    }
}

async fn pg_fixture(url: &str) -> Fx {
    let params = params_from_url(url, DriverKind::Postgres);
    let s = connect_postgres(&params).await.unwrap();
    let schema = unique_schema();
    let fx = Fx {
        s,
        kind: DriverKind::Postgres,
        params: Some(params.clone()),
        path: None,
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
        }),
        _dir: None,
        schema: schema.clone(),
    };
    fx.run(&format!("CREATE SCHEMA \"{schema}\"")).await;
    fx.seed().await;
    fx
}

async fn mysql_fixture(url: &str, kind: DriverKind) -> Fx {
    let params = params_from_url(url, kind);
    let s = connect_mysql(&params).await.unwrap();
    let schema = unique_schema();
    let fx = Fx {
        s,
        kind,
        params: Some(params.clone()),
        path: None,
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP DATABASE IF EXISTS `{schema}`"),
        }),
        _dir: None,
        schema: schema.clone(),
    };
    fx.run(&format!(
        "CREATE DATABASE `{schema}` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"
    ))
    .await;
    fx.seed().await;
    fx
}

async fn clickhouse_fixture(url: &str) -> Fx {
    let mut params = params_from_url(url, DriverKind::ClickHouse);
    params.ssl = ssl(SslMode::Disable, None);
    let s = connect_server(&params).await.unwrap();
    let schema = unique_schema();
    let fx = Fx {
        s,
        kind: DriverKind::ClickHouse,
        params: Some(params.clone()),
        path: None,
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP DATABASE IF EXISTS `{schema}` SYNC"),
        }),
        _dir: None,
        schema: schema.clone(),
    };
    fx.run(&format!("CREATE DATABASE `{schema}`")).await;
    fx.seed().await;
    fx
}

async fn sqlite_fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    let fx = Fx {
        s: connect_sqlite(&path).await.unwrap(),
        kind: DriverKind::Sqlite,
        schema: "main".into(),
        params: None,
        path: Some(path.clone()),
        _cleanup: None,
        _dir: Some(dir),
    };
    fx.seed().await;
    fx
}

/// URL order from `scripts/test-dbs.sh env`: MySQL 8 first, MariaDB 11 second.
fn mysql_targets() -> Vec<(String, DriverKind)> {
    mysql_urls()
        .into_iter()
        .enumerate()
        .map(|(i, u)| {
            let kind = if i == 0 {
                DriverKind::MySql
            } else {
                DriverKind::MariaDb
            };
            (u, kind)
        })
        .collect()
}

/// Every fixture: PostgreSQL, MySQL, MariaDB, SQLite, ClickHouse.
async fn all_fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for url in pg_urls() {
        out.push(pg_fixture(&url).await);
    }
    for (url, kind) in mysql_targets() {
        out.push(mysql_fixture(&url, kind).await);
    }
    out.push(sqlite_fixture().await);
    for url in clickhouse_urls() {
        out.push(clickhouse_fixture(&url).await);
    }
    out
}

/// `stream_rows` on its own task, through a channel of `cap` batches.
fn spawn_stream(
    s: &Arc<dyn Session>,
    stmt: Statement,
    cap: usize,
) -> (JoinHandle<AppResult<u64>>, mpsc::Receiver<RowBatch>) {
    let (tx, rx) = mpsc::channel(cap);
    let s = s.clone();
    let task = tokio::spawn(async move { s.stream_rows(&stmt, tx.into()).await });
    (task, rx)
}

/// Reads a whole stream, checking its shape: `Columns` first and once, then batches of 1
/// to `STREAM_BATCH_ROWS` rows.
async fn collect(
    k: DriverKind,
    mut rx: mpsc::Receiver<RowBatch>,
) -> (Vec<ColumnMeta>, Vec<Vec<CellValue>>) {
    let read = async {
        let columns = match rx.recv().await {
            Some(RowBatch::Columns(c)) => c,
            other => panic!("{k:?}: columns first, got {other:?}"),
        };
        let mut rows = Vec::new();
        while let Some(batch) = rx.recv().await {
            match batch {
                RowBatch::Rows(r) => {
                    assert!(
                        !r.is_empty() && r.len() <= STREAM_BATCH_ROWS,
                        "{k:?}: batch of {}",
                        r.len()
                    );
                    rows.extend(r);
                }
                RowBatch::Columns(_) => panic!("{k:?}: columns sent twice"),
            }
        }
        (columns, rows)
    };
    tokio::time::timeout(DEADLINE, read)
        .await
        .unwrap_or_else(|_| panic!("{k:?}: stream timed out"))
}

/// The first `n` row batches of a stream (after its `Columns`).
async fn first_batches(
    k: DriverKind,
    rx: &mut mpsc::Receiver<RowBatch>,
    n: usize,
) -> Vec<Vec<Vec<CellValue>>> {
    let read = async {
        match rx.recv().await {
            Some(RowBatch::Columns(c)) => assert_eq!(c.len(), 2, "{k:?}"),
            other => panic!("{k:?}: columns first, got {other:?}"),
        }
        let mut out = Vec::new();
        while out.len() < n {
            match rx.recv().await {
                Some(RowBatch::Rows(r)) => {
                    assert!(!r.is_empty() && r.len() <= STREAM_BATCH_ROWS, "{k:?}");
                    out.push(r);
                }
                other => panic!("{k:?}: rows expected, got {other:?}"),
            }
        }
        out
    };
    tokio::time::timeout(DEADLINE, read)
        .await
        .unwrap_or_else(|_| panic!("{k:?}: no rows before the statement ended"))
}

async fn ends_cancelled(k: DriverKind, task: JoinHandle<AppResult<u64>>, what: &str) {
    let res = tokio::time::timeout(DEADLINE, task)
        .await
        .unwrap_or_else(|_| panic!("{k:?}: {what}: the stream did not stop"))
        .unwrap();
    assert_eq!(
        res.expect_err("must not succeed").kind,
        ErrorKind::Cancelled,
        "{k:?}: {what}"
    );
}

fn ids(rows: &[Vec<CellValue>]) -> Vec<i64> {
    rows.iter()
        .map(|r| match &r[0] {
            CellValue::Int(n) => *n,
            other => panic!("not an int: {other:?}"),
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn streams_every_row_without_cap() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let (task, rx) = spawn_stream(&fx.s, fx.all_big(), STREAM_QUEUE);
        let (columns, rows) = collect(k, rx).await;
        let n = task
            .await
            .unwrap()
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(n, ROWS as u64, "{k:?}: count returned");
        assert!(rows.len() > MAX_RESULT_ROWS, "{k:?}: past the SQL-tab cap");
        assert_eq!(rows.len(), ROWS, "{k:?}");
        let names: Vec<&str> = columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "label"], "{k:?}");
        for (i, row) in rows.iter().enumerate() {
            let id = i as i64 + 1;
            assert_eq!(
                row,
                &vec![CellValue::Int(id), CellValue::Text(format!("row {id}"))],
                "{k:?}"
            );
        }
    }
}

#[tokio::test]
async fn values_are_whole() {
    let text = "é".repeat(20_000);
    let json = format!("[\"{}\"]", "x".repeat(19_996));
    assert_eq!(json.chars().count(), 20_000);
    let bytes: Vec<u8> = (0..1000).map(|i| (i * 7 % 256) as u8).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let decimal = "12345678901234567890.123456789";
    for fx in all_fixtures().await {
        let k = fx.kind;
        let wide = fx.q("wide");
        let (types, bin) = match k {
            DriverKind::Postgres => (
                "id int PRIMARY KEY, t text, j json, b bytea, n bigint, d numeric(38,9), \
                 e text, z text",
                format!("decode('{hex}', 'hex')"),
            ),
            // `JSON` holds objects only: the array is a `String` (text, like SQLite's).
            DriverKind::ClickHouse => (
                "id UInt32, t String, j String, b String, n Int64, d Decimal(38, 9), \
                 e String, z Nullable(String)",
                format!("unhex('{hex}')"),
            ),
            DriverKind::MySql | DriverKind::MariaDb => (
                "id int PRIMARY KEY, t longtext, j json, b blob, n bigint, d decimal(38,9), \
                 e text, z text",
                format!("X'{hex}'"),
            ),
            // No exact decimal in SQLite: a TEXT column keeps the digits.
            _ => (
                "id INTEGER PRIMARY KEY, t TEXT, j TEXT, b BLOB, n INTEGER, d TEXT, e TEXT, \
                 z TEXT",
                format!("X'{hex}'"),
            ),
        };
        let engine = if k == DriverKind::ClickHouse {
            " ENGINE = MergeTree ORDER BY id"
        } else {
            ""
        };
        fx.run(&format!("CREATE TABLE {wide} ({types}){engine}")).await;
        let d_literal = match k {
            DriverKind::Sqlite => format!("'{decimal}'"),
            DriverKind::ClickHouse => format!("toDecimal128('{decimal}', 9)"),
            _ => decimal.to_string(),
        };
        fx.run(&format!(
            "INSERT INTO {wide} VALUES (1, '{text}', '{json}', {bin}, 9007199254740993, \
             {d_literal}, '', NULL)"
        ))
        .await;
        let stmt = plain(format!("SELECT t, j, b, n, d, e, z FROM {wide}"));

        let (task, rx) = spawn_stream(&fx.s, stmt.clone(), STREAM_QUEUE);
        let (_, rows) = collect(k, rx).await;
        assert_eq!(task.await.unwrap().unwrap(), 1, "{k:?}");
        let row = &rows[0];
        assert_eq!(row[0], CellValue::Text(text.clone()), "{k:?}: text");
        let want_json = if matches!(k, DriverKind::Sqlite | DriverKind::ClickHouse) {
            CellValue::Text(json.clone())
        } else {
            CellValue::Json(json.clone())
        };
        assert_eq!(row[1], want_json, "{k:?}: json");
        assert_eq!(
            row[2],
            CellValue::Bytes {
                len: 1000,
                hex_preview: hex.clone()
            },
            "{k:?}: every byte"
        );
        assert_eq!(
            row[3],
            CellValue::BigInt("9007199254740993".into()),
            "{k:?}: integer above 2^53"
        );
        let want_decimal = if k == DriverKind::Sqlite {
            CellValue::Text(decimal.into())
        } else {
            CellValue::Decimal(decimal.into())
        };
        assert_eq!(row[4], want_decimal, "{k:?}: decimal");
        assert_eq!(
            row[5],
            CellValue::Text(String::new()),
            "{k:?}: empty string"
        );
        assert_eq!(row[6], CellValue::Null, "{k:?}: NULL");

        // The grid read keeps its previews.
        let preview = fx.s.query(&stmt).await.unwrap();
        assert!(
            matches!(&preview.rows[0][0], CellValue::LongText { preview, .. }
                if preview.chars().count() == TEXT_PREVIEW_CHARS),
            "{k:?}"
        );
        assert!(
            matches!(&preview.rows[0][2], CellValue::Bytes { len: 1000, hex_preview }
                if hex_preview.len() == BYTES_PREVIEW * 2),
            "{k:?}"
        );
    }
}

/// PostgreSQL: a session whose `bytea_output` was set to `escape` (by the user, or a
/// database or role default after `RESET ALL`) still streams every byte, on both paths.
#[tokio::test]
async fn escape_bytea_streams_whole_bytes() {
    // Every byte value, `\` (0x5c) and NUL included, then some more.
    let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let blobs = fx.q("blobs");
        fx.run(&format!("CREATE TABLE {blobs} (b bytea)")).await;
        fx.run(&format!(
            "INSERT INTO {blobs} VALUES (decode('{hex}', 'hex'))"
        ))
        .await;
        fx.run("SET bytea_output = 'escape'").await;
        let want = vec![vec![CellValue::Bytes {
            len: 1000,
            hex_preview: hex.clone(),
        }]];
        for stmt in [
            plain(format!("SELECT b FROM {blobs}")),
            Statement {
                sql: format!("SELECT b FROM {blobs} WHERE length(b) > CAST($1::text AS integer)"),
                params: vec![SqlParam::Text("0".into())],
            },
        ] {
            let what = stmt.sql.clone();
            let (task, rx) = spawn_stream(&fx.s, stmt, STREAM_QUEUE);
            let (_, rows) = collect(fx.kind, rx).await;
            assert_eq!(task.await.unwrap().unwrap(), 1, "{what}");
            assert_eq!(rows, want, "{what}");
        }
    }
}

#[tokio::test]
async fn stream_with_params() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let info = fx.s.table_info(&fx.obj("big")).await.unwrap();
        let page = build_page(
            fx.d(),
            &info,
            &PageRequest {
                object: fx.obj("big"),
                limit: 300,
                offset: 0,
                sort: Some(("id".into(), SortDir::Desc)),
                filters: vec![Filter {
                    column: Some("id".into()),
                    op: FilterOp::Gt,
                    values: vec!["100".into()],
                }],
                combine: FilterCombine::And,
            },
        )
        .unwrap();
        assert!(!page.params.is_empty(), "{k:?}: a bound statement");
        let (sql, _limit) = page.sql.rsplit_once(" LIMIT ").expect("paged");
        let stmt = Statement {
            sql: sql.to_string(),
            params: page.params.clone(),
        };
        let (task, rx) = spawn_stream(&fx.s, stmt, STREAM_QUEUE);
        let (columns, rows) = collect(k, rx).await;
        assert_eq!(task.await.unwrap().unwrap(), (ROWS - 100) as u64, "{k:?}");
        assert_eq!(columns.len(), 2, "{k:?}");
        let got = ids(&rows);
        let want: Vec<i64> = (101..=ROWS as i64).rev().collect();
        assert!(got == want, "{k:?}: filtered and sorted, every row");
        assert_eq!(rows[0][1], CellValue::Text(format!("row {ROWS}")), "{k:?}");
    }
}

/// PostgreSQL and MariaDB: a 1-million-row cross join of `big` behind a view whose every
/// row takes a value from a sequence, so the server's progress shows from another
/// connection (the statement itself, `SELECT … FROM <view>`, stays a plain read). Each row
/// carries 2 000 bytes of padding, so the kernel's socket buffers between the server and
/// the driver hold only a few thousand rows.
/// `None` elsewhere.
async fn ticking_view(fx: &Fx) -> Option<(Statement, String)> {
    let (big, seq, view) = (fx.q("big"), fx.q("ticks"), fx.q("ticking"));
    match fx.kind {
        DriverKind::Postgres => {
            fx.run(&format!("CREATE SEQUENCE {seq}")).await;
            fx.run(&format!(
                "CREATE VIEW {view} AS SELECT nextval('\"{}\".\"ticks\"') AS n, a.id AS a, \
                 b.id AS b, repeat('x', 2000) AS pad FROM {big} a CROSS JOIN {big} b \
                 WHERE b.id <= 40",
                fx.schema
            ))
            .await;
            Some((
                plain(format!("SELECT * FROM {view}")),
                format!("SELECT last_value FROM {seq}"),
            ))
        }
        DriverKind::MariaDb => {
            fx.run(&format!("CREATE SEQUENCE {seq} NOCACHE")).await;
            fx.run(&format!(
                "CREATE VIEW {view} AS SELECT NEXTVAL({seq}) AS n, a.id AS a, b.id AS b, \
                 REPEAT('x', 2000) AS pad FROM {big} a CROSS JOIN {big} b WHERE b.id <= 40"
            ))
            .await;
            Some((
                plain(format!("SELECT * FROM {view}")),
                format!("SELECT next_not_cached_value FROM {seq}"),
            ))
        }
        _ => None,
    }
}

// Multi-threaded like the app: a cancel's own connection (TLS, auth) must not starve
// the driver task that reads up to the server's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stream_is_incremental() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let ticking = ticking_view(&fx).await;
        let stmt = match &ticking {
            Some((stmt, _)) => stmt.clone(),
            None => fx.endless(),
        };
        let id = fx.backend_id().await;
        // One batch of room, never read after the first batch.
        let (task, mut rx) = spawn_stream(&fx.s, stmt, 1);
        let read = async {
            match rx.recv().await {
                Some(RowBatch::Columns(c)) => {
                    assert_eq!(c.len(), if ticking.is_some() { 4 } else { 2 })
                }
                other => panic!("{k:?}: columns first, got {other:?}"),
            }
            match rx.recv().await {
                Some(RowBatch::Rows(r)) => assert!(!r.is_empty() && r.len() <= STREAM_BATCH_ROWS),
                other => panic!("{k:?}: rows expected, got {other:?}"),
            }
        };
        tokio::time::timeout(DEADLINE, read)
            .await
            .unwrap_or_else(|_| panic!("{k:?}: no rows before the statement ended"));
        // The channel is full: the driver must wait for the reader, not read on.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(
            !task.is_finished(),
            "{k:?}: the stream must wait for its reader"
        );
        if let Some((_, progress)) = &ticking {
            // Nothing reads on behind the channel: once the socket buffers are full the
            // server itself waits. A driver that kept reading would let it produce well over
            // 100 000 rows in two seconds.
            let o = fx.other().await;
            let produced = || async {
                let rs = o.query(&plain(progress.clone())).await.unwrap();
                sql_int(&rs.rows[0][0])
            };
            tokio::time::sleep(Duration::from_secs(2)).await;
            let before = produced().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
            let after = produced().await;
            assert!(
                after - before < 5_000,
                "{k:?}: {} rows produced in 2 s while the reader stalls",
                after - before
            );
            assert!(
                after < 100_000,
                "{k:?}: {after} of 1 million rows produced ahead of a stalled reader"
            );
            o.close().await.unwrap();
        }
        drop(rx);
        ends_cancelled(k, task, "reader gone").await;
        fx.assert_after_reader_gone(id).await;
    }
}

// Multi-threaded like the app: a cancel's own connection (TLS, auth) must not starve
// the driver task that reads up to the server's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_the_stream() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let id = fx.backend_id().await;
        let (mut task, mut rx) = spawn_stream(&fx.s, fx.endless(), STREAM_QUEUE);
        first_batches(k, &mut rx, 3).await;
        // A reader that keeps reading, as an export does.
        let reader = tokio::spawn(async move {
            let mut rows = 0usize;
            while let Some(batch) = rx.recv().await {
                if let RowBatch::Rows(r) = batch {
                    rows += r.len();
                }
            }
            rows
        });
        let canceller = fx.s.canceller();
        canceller.cancel().await.unwrap();
        let res = tokio::time::timeout(DEADLINE, &mut task)
            .await
            .unwrap_or_else(|_| panic!("{k:?}: cancel did not stop the stream"))
            .unwrap();
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        let read = reader.await.unwrap();
        assert!(read < ROWS * ROWS, "{k:?}: stopped early ({read} rows)");
        fx.assert_released(id).await;
        fx.assert_usable().await;
    }
}

/// A stream with bound values, cancelled. MySQL / MariaDB: cancels sent over and over, as
/// the transfer job re-sends them until the stream ends, never reach the cleanup after it,
/// so the values do not stay in session variables. Elsewhere one cancel (PostgreSQL's cancel
/// signal reaches the backend after `cancel()` returns, so a stream of them would also hit
/// whatever the session runs next; nothing is bound in session state there).
// Multi-threaded like the app: a cancel's own connection (TLS, auth) must not starve
// the driver task that reads up to the server's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_with_params_clears_the_bound_values() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let big = fx.q("big");
        let placeholder = match fx.d() {
            Dialect::Postgres => "CAST($1::text AS integer)",
            Dialect::ClickHouse => "{p1:UInt32}",
            _ => "?",
        };
        for round in 0..3 {
            let id = fx.backend_id().await;
            let stmt = Statement {
                sql: format!(
                    "SELECT a.id, b.id FROM {big} a CROSS JOIN {big} b WHERE a.id > {placeholder}"
                ),
                params: vec![SqlParam::Text("0".into())],
            };
            let (mut task, mut rx) = spawn_stream(&fx.s, stmt, STREAM_QUEUE);
            first_batches(k, &mut rx, 1).await;
            let reader = tokio::spawn(async move { while rx.recv().await.is_some() {} });
            let repeat = fx.d() == Dialect::MySql;
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            // (Ok count, last error) of the cancels sent.
            let outcomes = Arc::new(std::sync::Mutex::new((0usize, None::<String>)));
            let cancels = {
                let (canceller, stop, outcomes) =
                    (fx.s.canceller(), stop.clone(), outcomes.clone());
                tokio::spawn(async move {
                    loop {
                        let res = canceller.cancel().await;
                        {
                            let mut o = outcomes.lock().unwrap();
                            match res {
                                Ok(()) => o.0 += 1,
                                Err(e) => o.1 = Some(format!("{e:?}")),
                            }
                        }
                        if !repeat || stop.load(std::sync::atomic::Ordering::SeqCst) {
                            break;
                        }
                        tokio::time::sleep(CANCEL_RESEND_INTERVAL).await;
                    }
                })
            };
            let res = match tokio::time::timeout(DEADLINE, &mut task).await {
                Ok(joined) => joined.unwrap(),
                Err(_) => {
                    let state = match fx.d() {
                        Dialect::MySql => {
                            let o = fx.other().await;
                            let rs = o
                                .query(&plain(format!(
                                    "SELECT COMMAND, STATE, TIME FROM \
                                     information_schema.PROCESSLIST WHERE ID = {}",
                                    sql_int(id.as_ref().unwrap())
                                )))
                                .await;
                            format!("{rs:?}")
                        }
                        _ => String::new(),
                    };
                    panic!(
                        "{k:?} round {round}: cancel did not stop it; cancels {:?}; {state}",
                        outcomes.lock().unwrap()
                    );
                }
            };
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            cancels.await.unwrap();
            reader.await.unwrap();
            assert_eq!(
                res.unwrap_err().kind,
                ErrorKind::Cancelled,
                "{k:?} round {round}"
            );
            if fx.d() == Dialect::MySql {
                let rs =
                    fx.s.query(&plain(
                        "SELECT @__tablemax_sql IS NULL, @__tablemax_p1 IS NULL".into(),
                    ))
                    .await
                    .unwrap();
                assert_eq!(
                    rs.rows,
                    vec![vec![CellValue::Int(1), CellValue::Int(1)]],
                    "{k:?} round {round}: bound values left in session variables"
                );
            }
            fx.assert_released(id).await;
        }
        fx.assert_usable().await;
    }
}

// Multi-threaded like the app: a cancel's own connection (TLS, auth) must not starve
// the driver task that reads up to the server's error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropped_receiver_stops_the_statement() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let id = fx.backend_id().await;
        let (task, mut rx) = spawn_stream(&fx.s, fx.endless(), STREAM_QUEUE);
        first_batches(k, &mut rx, 1).await;
        // Gone with 12 GB left to read: the driver stops the statement instead.
        drop(rx);
        ends_cancelled(k, task, "reader gone").await;
        fx.assert_after_reader_gone(id).await;
    }
}

/// Anything that is not a plain read is refused before it runs, whatever the safe mode:
/// writes (with or without rows back), locks, and a read without columns.
#[tokio::test]
async fn stream_refuses_writes() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let big = fx.q("big");
        let placeholder = match fx.d() {
            Dialect::Postgres => "CAST($1::text AS integer)",
            Dialect::ClickHouse => "{p1:UInt32}",
            _ => "?",
        };
        let mut refused = vec![
            plain(format!("DELETE FROM {big}")),
            plain(format!("UPDATE {big} SET label = 'x'")),
            plain(format!("INSERT INTO {big} (id, label) VALUES (0, 'x')")),
            Statement {
                sql: format!("DELETE FROM {big} WHERE id > {placeholder}"),
                params: vec![SqlParam::Text("0".into())],
            },
        ];
        match k {
            DriverKind::Postgres => {
                refused.push(plain(format!("DELETE FROM {big} RETURNING id")));
                // A read that returns no column.
                refused.push(plain(format!("SELECT FROM {big}")));
            }
            DriverKind::MariaDb | DriverKind::Sqlite => {
                refused.push(plain(format!("DELETE FROM {big} RETURNING id")));
            }
            DriverKind::ClickHouse => {
                refused.push(plain(format!("ALTER TABLE {big} DELETE WHERE 1")));
                refused.push(plain(format!("SELECT id FROM {big} INTO OUTFILE 'x.tsv'")));
                // A read whose own output format the export could not decode.
                refused.push(plain(format!("SELECT id FROM {big} FORMAT JSONEachRow")));
            }
            _ => refused.push(plain(format!("SELECT id INTO @x FROM {big} LIMIT 1"))),
        }
        if k != DriverKind::ClickHouse {
            refused.push(plain(format!("SELECT id FROM {big} FOR UPDATE")));
        }
        for stmt in refused {
            let what = format!("{k:?}: {}", stmt.sql);
            let (task, mut rx) = spawn_stream(&fx.s, stmt, STREAM_QUEUE);
            let err = task.await.unwrap().expect_err(&what);
            assert_eq!(err.kind, ErrorKind::Invalid, "{what}: {}", err.message);
            assert!(rx.recv().await.is_none(), "{what}: nothing streamed");
        }
        assert_eq!(fx.count_big().await, CellValue::Int(ROWS as i64), "{k:?}");
        let rs =
            fx.s.query(&plain(format!(
                "SELECT COUNT(*) FROM {big} WHERE label = 'x'"
            )))
            .await
            .unwrap();
        assert_eq!(rs.rows[0][0], CellValue::Int(0), "{k:?}: nothing changed");
        fx.assert_usable().await;
    }
}

#[tokio::test]
async fn stream_refuses_two_statements() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let big = fx.q("big");
        let placeholder = match fx.d() {
            Dialect::Postgres => "$1::text",
            Dialect::ClickHouse => "{p1:String}",
            _ => "?",
        };
        for stmt in [
            plain(format!("SELECT id FROM {big}; DELETE FROM {big}")),
            Statement {
                sql: format!("SELECT {placeholder}; DELETE FROM {big}"),
                params: vec![SqlParam::Text("1".into())],
            },
        ] {
            let (task, mut rx) = spawn_stream(&fx.s, stmt, STREAM_QUEUE);
            let err = task.await.unwrap().expect_err("two statements");
            assert_eq!(err.kind, ErrorKind::Invalid, "{k:?}: {}", err.message);
            assert!(rx.recv().await.is_none(), "{k:?}: nothing streamed");
            assert_eq!(
                fx.count_big().await,
                CellValue::Int(ROWS as i64),
                "{k:?}: nothing ran"
            );
        }
        fx.assert_usable().await;
    }
}

/// ClickHouse (#366), as an export reads: wide rows (about 200 MB in all) through the byte
/// budget of a file export, a reader slower than the server. The bytes held never pass the
/// budget (no batch here is larger than it), every row arrives whole and in order. Then
/// the same with the budget closed mid-way (the export gone): the stream ends `Cancelled`,
/// the query is gone from the server, the session goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clickhouse_stream_is_bounded_by_the_byte_budget() {
    const WIDE: usize = 2_000;
    const WIDTH: usize = 100_000;
    for url in clickhouse_urls() {
        let fx = clickhouse_fixture(&url).await;
        let k = fx.kind;
        // Built by the server as it is read: nothing to seed.
        let stmt = plain(format!(
            "SELECT number, repeat('x', {WIDTH}) AS pad FROM numbers({WIDE}) \
             /* {} */",
            fx.schema
        ));
        let budget = ByteBudget::new(STREAM_IN_FLIGHT_BYTES);
        let (tx, mut rx) = mpsc::channel(STREAM_QUEUE);
        let sender = RowSender::new(tx, budget.clone());
        let task = {
            let (s, stmt) = (fx.s.clone(), stmt.clone());
            tokio::spawn(async move { s.stream_rows(&stmt, sender).await })
        };
        let reader = {
            let budget = budget.clone();
            async move {
                let mut next = 0u64;
                while let Some(batch) = rx.recv().await {
                    let held = budget.held_for(batch.bytes());
                    if let RowBatch::Rows(rows) = batch {
                        for row in rows {
                            assert_eq!(row[0], CellValue::Int(next as i64));
                            assert!(matches!(&row[1], CellValue::Text(t) if t.len() == WIDTH));
                            next += 1;
                        }
                        // A slow disk.
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    drop(held);
                }
                next
            }
        };
        let read = tokio::time::timeout(Duration::from_secs(120), reader)
            .await
            .expect("the stream ends");
        assert_eq!(read, WIDE as u64);
        assert_eq!(task.await.unwrap().unwrap(), WIDE as u64);
        assert!(
            budget.peak() <= STREAM_IN_FLIGHT_BYTES,
            "{k:?}: {} bytes held at once",
            budget.peak()
        );
        assert_eq!(budget.held(), 0);

        // The export goes away mid-way: its budget closes. A budget of one byte lets one
        // batch out at a time: the driver waits in the budget, not in the channel.
        let budget = ByteBudget::new(1);
        let (tx, mut rx) = mpsc::channel(STREAM_QUEUE);
        let sender = RowSender::new(tx, budget.clone());
        let endless = fx.endless();
        let task = {
            let s = fx.s.clone();
            tokio::spawn(async move { s.stream_rows(&endless, sender).await })
        };
        let held = tokio::time::timeout(DEADLINE, async {
            loop {
                match rx.recv().await.expect("rows") {
                    RowBatch::Columns(_) => {}
                    batch => return budget.held_for(batch.bytes()),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{k:?}: no rows"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished(), "{k:?}: the stream waits for the budget");
        budget.close();
        ends_cancelled(k, task, "budget closed").await;
        drop(held);
        fx.assert_after_reader_gone(None).await;
    }
}
