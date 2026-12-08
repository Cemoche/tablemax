//! `Session::stream_rows` on every engine (PostgreSQL, MySQL, MariaDB, SQLite): every row
//! past the SQL-tab cap, whole values, bound parameters, rows delivered while the statement
//! still runs, cancellation, a reader that goes away, and the one-statement rule.
//!
//! Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB database, SQLite file)
//! holding `big` (`ROWS` rows: `id`, `label`). `big a CROSS JOIN big b` is the result too
//! large to hold: 625 million rows (about 12 GB as text), which no driver could read
//! before sending its first batch. Schemas are dropped at the end, even when an assertion
//! fails.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, SqlParam, Statement, build_page,
};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::{
    ColumnMeta, ConnectParams, Dialect, DriverKind, ObjectRef, PageRequest, RowBatch,
    STREAM_BATCH_ROWS, STREAM_QUEUE, Session, SortDir,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::value::{BYTES_PREVIEW, CellValue, MAX_RESULT_ROWS, TEXT_PREVIEW_CHARS};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const ROWS: usize = 25_000;
/// Long enough for a slow CI runner, far too short to read 625 million rows.
const DEADLINE: Duration = Duration::from_secs(30);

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
                let s = match params.kind {
                    DriverKind::Postgres => connect_postgres(&params).await,
                    _ => connect_mysql(&params).await,
                };
                if let Ok(s) = s {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

struct Fx {
    s: Arc<dyn Session>,
    kind: DriverKind,
    schema: String,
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

async fn sqlite_fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    let fx = Fx {
        s: connect_sqlite(&path).await.unwrap(),
        kind: DriverKind::Sqlite,
        schema: "main".into(),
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

/// Every fixture: PostgreSQL, MySQL, MariaDB, SQLite.
async fn all_fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for url in pg_urls() {
        out.push(pg_fixture(&url).await);
    }
    for (url, kind) in mysql_targets() {
        out.push(mysql_fixture(&url, kind).await);
    }
    out.push(sqlite_fixture().await);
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
    let task = tokio::spawn(async move { s.stream_rows(&stmt, tx).await });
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
        fx.run(&format!("CREATE TABLE {wide} ({types})")).await;
        let d_literal = if k == DriverKind::Sqlite {
            format!("'{decimal}'")
        } else {
            decimal.to_string()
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
        let want_json = if k == DriverKind::Sqlite {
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

#[tokio::test]
async fn stream_is_incremental() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        // One batch of room, never read after the first batch.
        let (task, mut rx) = spawn_stream(&fx.s, fx.endless(), 1);
        let first = first_batches(k, &mut rx, 1).await;
        assert!(!first[0].is_empty(), "{k:?}");
        // The channel is full: the driver must wait for the reader, not read on.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !task.is_finished(),
            "{k:?}: the stream must wait for its reader"
        );
        drop(rx);
        ends_cancelled(k, task, "reader gone").await;
        fx.assert_usable().await;
    }
}

#[tokio::test]
async fn cancel_stops_the_stream() {
    for fx in all_fixtures().await {
        let k = fx.kind;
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
        fx.assert_usable().await;
    }
}

#[tokio::test]
async fn dropped_receiver_stops_and_session_survives() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let (task, mut rx) = spawn_stream(&fx.s, fx.endless(), STREAM_QUEUE);
        first_batches(k, &mut rx, 1).await;
        // Gone with 12 GB left to read: the driver stops the statement instead.
        drop(rx);
        ends_cancelled(k, task, "reader gone").await;
        fx.assert_usable().await;
    }
}

#[tokio::test]
async fn stream_refuses_two_statements() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let big = fx.q("big");
        let placeholder = if fx.d() == Dialect::Postgres {
            "$1::text"
        } else {
            "?"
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
