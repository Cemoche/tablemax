//! `Session::insert_batches` on every engine (PostgreSQL, MySQL, MariaDB, SQLite): one
//! transaction, all or nothing; the failing line; cancel; bound values and quoted names;
//! statements bounded by rows, parameters and bytes; types; warnings; a commit whose
//! outcome is unknown.
//!
//! Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB database, SQLite file)
//! and its own tables. Schemas are dropped at the end, even when an assertion fails.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::bulk::{
    BULK_QUEUE, BulkBatcher, BulkColumn, BulkItem, BulkOutcome, BulkRow, BulkTarget,
    MAX_BATCH_BYTES, MAX_MESSAGE_BYTES, outcome_unknown, rows_per_batch,
};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::Statement;
use tablemax_lib::driver::sql::{qualified, quote_ident};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, ObjectRef, RowBatch, STREAM_QUEUE, Session,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::CANCEL_RESEND_INTERVAL;
use tablemax_lib::value::CellValue;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Long enough for a slow CI runner.
const DEADLINE: Duration = Duration::from_secs(60);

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
    /// Server engines: to open a second connection.
    params: Option<ConnectParams>,
    /// SQLite: the database file.
    path: Option<std::path::PathBuf>,
    _cleanup: Option<Cleanup>,
    _dir: Option<tempfile::TempDir>,
}

fn plain(sql: &str) -> Statement {
    Statement {
        sql: sql.to_string(),
        params: vec![],
    }
}

/// A cell as text (`None` = NULL), whatever variant the driver chose for it.
fn text_of(v: &CellValue) -> Option<String> {
    Some(match v {
        CellValue::Null | CellValue::Absent => return None,
        CellValue::Bool(b) => b.to_string(),
        CellValue::Int(i) => i.to_string(),
        CellValue::Float(f) => f.to_string(),
        CellValue::BigInt(s)
        | CellValue::Decimal(s)
        | CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s) => s.clone(),
        CellValue::Bytes { hex_preview, .. } => format!("0x{hex_preview}"),
        CellValue::LongText { .. } => panic!("a preview: read it whole"),
    })
}

fn texts(values: &[Option<&str>]) -> Vec<Option<String>> {
    values.iter().map(|v| v.map(String::from)).collect()
}

/// The rows of `sql` on `s` as text (previews: short values only).
async fn read_on(s: &Arc<dyn Session>, sql: &str) -> Vec<Vec<Option<String>>> {
    let rs = s
        .query(&plain(sql))
        .await
        .unwrap_or_else(|e| panic!("{sql:.300}: {e:?}"));
    rs.rows
        .iter()
        .map(|r| r.iter().map(text_of).collect())
        .collect()
}

impl Fx {
    fn d(&self) -> Dialect {
        self.s.dialect()
    }

    fn server(&self) -> bool {
        self.kind != DriverKind::Sqlite
    }

    fn mysql(&self) -> bool {
        matches!(self.kind, DriverKind::MySql | DriverKind::MariaDb)
    }

    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.schema.clone()),
            name: name.into(),
        }
    }

    fn q(&self, name: &str) -> String {
        qualified(self.d(), &self.obj(name))
    }

    /// `table` with the given columns: (name, base type, binary).
    fn target(&self, table: &str, columns: &[(&str, &str, bool)]) -> BulkTarget {
        BulkTarget {
            object: self.obj(table),
            columns: columns
                .iter()
                .map(|(name, base_type, binary)| BulkColumn {
                    name: (*name).into(),
                    base_type: (*base_type).into(),
                    binary: *binary,
                })
                .collect(),
        }
    }

    async fn run(&self, sql: &str) {
        self.s
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql:.300}: {e:?}", self.kind));
    }

    async fn read(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        read_on(&self.s, sql).await
    }

    /// The rows of `sql` with every value whole (`stream_rows`).
    async fn read_whole(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let (tx, mut rx) = mpsc::channel(STREAM_QUEUE);
        let (s, stmt) = (self.s.clone(), plain(sql));
        let task = tokio::spawn(async move { s.stream_rows(&stmt, tx.into()).await });
        let mut out = Vec::new();
        while let Some(batch) = rx.recv().await {
            if let RowBatch::Rows(rows) = batch {
                out.extend(rows.iter().map(|r| r.iter().map(text_of).collect()));
            }
        }
        task.await
            .unwrap()
            .unwrap_or_else(|e| panic!("{:?}: {sql:.300}: {e:?}", self.kind));
        out
    }

    async fn scalar(&self, sql: &str) -> Option<String> {
        self.read(sql).await[0][0].clone()
    }

    async fn count(&self, table: &str) -> i64 {
        count_on(&self.s, &self.q(table)).await
    }

    /// A second connection to the same server.
    async fn other(&self) -> Arc<dyn Session> {
        let p = self.params.as_ref().expect("a server engine");
        match self.kind {
            DriverKind::Postgres => connect_postgres(p).await.unwrap(),
            _ => connect_mysql(p).await.unwrap(),
        }
    }

    /// Another connection holding an uncommitted row `id` of `table`: an insert of the
    /// same key waits for it.
    async fn hold_row(&self, table: &str, id: i64) -> Arc<dyn Session> {
        let o = self.other().await;
        let begin = if self.mysql() {
            "START TRANSACTION"
        } else {
            "BEGIN"
        };
        o.execute(begin).await.unwrap();
        o.execute(&format!(
            "INSERT INTO {} (id) VALUES ({id})",
            self.q(table)
        ))
        .await
        .unwrap();
        o
    }

    /// The server's id of the session (PostgreSQL backend pid, MySQL connection id).
    async fn backend_id(&self) -> Option<String> {
        match self.kind {
            DriverKind::Postgres => self.scalar("SELECT pg_backend_pid()").await,
            DriverKind::MySql | DriverKind::MariaDb => self.scalar("SELECT CONNECTION_ID()").await,
            _ => None,
        }
    }

    /// Seen from another connection, the session (`id`, from [`Self::backend_id`]) holds
    /// no lock and no open transaction: idle, and `table` can be locked for writing.
    async fn assert_released(&self, id: Option<&str>, table: &str) {
        let k = self.kind;
        match k {
            DriverKind::Postgres => {
                let id = id.expect("pid");
                let o = self.other().await;
                let state = read_on(
                    &o,
                    &format!("SELECT state FROM pg_stat_activity WHERE pid = {id}"),
                )
                .await;
                assert_eq!(state, [texts(&[Some("idle")])], "{k:?}");
                let locks =
                    read_on(&o, &format!("SELECT count(*) FROM pg_locks WHERE pid = {id}")).await;
                assert_eq!(locks, [texts(&[Some("0")])], "{k:?}: locks left");
                o.close().await.unwrap();
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let id = id.expect("connection id");
                let o = self.other().await;
                // INNODB_TRX is served from a cache the server refreshes at most every
                // 100 ms: a transaction that just ended can still be listed for a moment.
                let open = format!(
                    "SELECT COUNT(*) FROM information_schema.INNODB_TRX \
                     WHERE trx_mysql_thread_id = {id}"
                );
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let trx = read_on(&o, &open).await;
                    if trx == [texts(&[Some("0")])] {
                        break;
                    }
                    assert!(Instant::now() < deadline, "{k:?}: open transaction: {trx:?}");
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                // A metadata lock left on the table would make this wait, then fail.
                o.execute("SET SESSION lock_wait_timeout = 30").await.unwrap();
                o.execute(&format!("LOCK TABLES {} WRITE", self.q(table)))
                    .await
                    .unwrap_or_else(|e| panic!("{k:?}: {table} still locked: {e:?}"));
                o.execute("UNLOCK TABLES").await.unwrap();
                o.close().await.unwrap();
            }
            _ => {
                // An open transaction would hold a lock on the file.
                let c = rusqlite::Connection::open(self.path.as_ref().unwrap()).unwrap();
                c.busy_timeout(Duration::ZERO).unwrap();
                c.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
                    .unwrap_or_else(|e| panic!("{k:?}: database still locked: {e}"));
            }
        }
    }

    /// The session answers, and imports again.
    async fn assert_usable(&self) {
        let k = self.kind;
        assert_eq!(
            self.read("SELECT 1").await,
            [texts(&[Some("1")])],
            "{k:?}: session unusable"
        );
        let table = "usable_check";
        self.run(&format!("DROP TABLE IF EXISTS {}", self.q(table)))
            .await;
        self.run(&format!(
            "CREATE TABLE {} (id integer PRIMARY KEY)",
            self.q(table)
        ))
        .await;
        let out = self
            .import(self.target(table, &[("id", "integer", false)]), ids(1, 3))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: the session does not import any more: {e:?}"));
        assert!(out.failure.is_none(), "{k:?}: {:?}", out.failure);
        assert_eq!(self.count(table).await, 3, "{k:?}");
    }

    /// Imports `rows` in batches built by [`BulkBatcher`], with no prelude.
    async fn import(&self, target: BulkTarget, rows: Vec<BulkRow>) -> AppResult<BulkOutcome> {
        let batches = batched(target.columns.len(), rows);
        self.import_batches(target, vec![], batches).await
    }

    async fn import_batches(
        &self,
        target: BulkTarget,
        prelude: Vec<String>,
        batches: Vec<Vec<BulkRow>>,
    ) -> AppResult<BulkOutcome> {
        let import = start(&self.s, target, prelude, BULK_QUEUE);
        for batch in batches {
            // The import ended early (a failure): nothing more to send.
            if import.tx.send(Ok(batch)).await.is_err() {
                break;
            }
        }
        import.finish(self.kind).await
    }
}

async fn count_on(s: &Arc<dyn Session>, quoted_table: &str) -> i64 {
    read_on(s, &format!("SELECT COUNT(*) FROM {quoted_table}")).await[0][0]
        .as_deref()
        .expect("a count")
        .parse()
        .expect("a number")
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
    fx
}

async fn sqlite_fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    Fx {
        s: connect_sqlite(&path).await.unwrap(),
        kind: DriverKind::Sqlite,
        schema: "main".into(),
        params: None,
        path: Some(path.clone()),
        _cleanup: None,
        _dir: Some(dir),
    }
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

async fn mysql_fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for (url, kind) in mysql_targets() {
        out.push(mysql_fixture(&url, kind).await);
    }
    out
}

async fn pg_fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for url in pg_urls() {
        out.push(pg_fixture(&url).await);
    }
    out
}

/// Every fixture: PostgreSQL, MySQL, MariaDB, SQLite.
async fn all_fixtures() -> Vec<Fx> {
    let mut out = pg_fixtures().await;
    out.extend(mysql_fixtures().await);
    out.push(sqlite_fixture().await);
    out
}

// ---------------------------------------------------------------------------------------
// Imports
// ---------------------------------------------------------------------------------------

fn row(line: u64, values: &[Option<&str>]) -> BulkRow {
    BulkRow {
        line,
        values: values.iter().map(|v| v.map(String::from)).collect(),
    }
}

/// One-column rows: line `n` holds the id `n`, for `from..=to`.
fn ids(from: u64, to: u64) -> Vec<BulkRow> {
    (from..=to)
        .map(|n| row(n, &[Some(&n.to_string())]))
        .collect()
}

/// `rows` in the batches a producer sends.
fn batched(ncols: usize, rows: Vec<BulkRow>) -> Vec<Vec<BulkRow>> {
    let mut batcher = BulkBatcher::new(ncols);
    let mut out = Vec::new();
    for r in rows {
        out.extend(batcher.push(r));
    }
    out.extend(batcher.finish());
    out
}

/// An `insert_batches` call running on its own task.
struct Import {
    task: JoinHandle<AppResult<BulkOutcome>>,
    tx: mpsc::Sender<BulkItem>,
    cancel: Arc<AtomicBool>,
    /// What the progress callback was given, in order.
    progress: Arc<Mutex<Vec<u64>>>,
}

fn start(s: &Arc<dyn Session>, target: BulkTarget, prelude: Vec<String>, cap: usize) -> Import {
    let (tx, rx) = mpsc::channel(cap);
    let cancel = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Mutex::new(Vec::new()));
    let (s, flag, seen) = (s.clone(), cancel.clone(), progress.clone());
    let task = tokio::spawn(async move {
        s.insert_batches(
            &prelude,
            &target,
            rx,
            &move || flag.load(Ordering::SeqCst),
            &move |rows| seen.lock().unwrap().push(rows),
        )
        .await
    });
    Import {
        task,
        tx,
        cancel,
        progress,
    }
}

impl Import {
    fn written(&self) -> u64 {
        self.progress.lock().unwrap().last().copied().unwrap_or(0)
    }

    /// Waits until the import reported `rows` rows written.
    async fn wait_written(&self, k: DriverKind, rows: u64) {
        let deadline = Instant::now() + DEADLINE;
        while self.written() < rows {
            assert!(
                !self.task.is_finished(),
                "{k:?}: the import ended before {rows} rows"
            );
            assert!(Instant::now() < deadline, "{k:?}: {rows} rows never written");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// No more rows: the result.
    async fn finish(self, k: DriverKind) -> AppResult<BulkOutcome> {
        drop(self.tx);
        tokio::time::timeout(DEADLINE, self.task)
            .await
            .unwrap_or_else(|_| panic!("{k:?}: the import did not end"))
            .unwrap()
    }

    /// Cancels as a transfer job does (the flag, and the driver's canceller re-sent) while
    /// the producer is still there: the result.
    async fn cancel(self, s: &Arc<dyn Session>, k: DriverKind, with_canceller: bool) -> AppResult<BulkOutcome> {
        self.cancel.store(true, Ordering::SeqCst);
        let canceller = s.canceller();
        let mut task = self.task;
        let deadline = Instant::now() + DEADLINE;
        loop {
            if with_canceller {
                let _ = canceller.cancel().await;
            }
            match tokio::time::timeout(CANCEL_RESEND_INTERVAL, &mut task).await {
                Ok(joined) => return joined.unwrap(),
                Err(_) => assert!(
                    Instant::now() < deadline,
                    "{k:?}: the import did not end after a cancel"
                ),
            }
        }
    }
}

/// A committed outcome of `rows` rows.
fn assert_committed(k: DriverKind, out: &AppResult<BulkOutcome>, rows: u64) {
    match out {
        Ok(o) => {
            assert!(o.failure.is_none(), "{k:?}: {:?}", o.failure);
            assert_eq!(o.inserted, rows, "{k:?}");
        }
        Err(e) => panic!("{k:?}: {e:?}"),
    }
}

// ---------------------------------------------------------------------------------------
// One transaction, all or nothing
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inserts_50k_rows_in_one_transaction() {
    const ROWS: u64 = 50_000;
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        fx.run(&format!(
            "CREATE TABLE {t} (id integer PRIMARY KEY, label varchar(64) NOT NULL, n bigint)"
        ))
        .await;
        let target = fx.target(
            "t",
            &[
                ("id", "integer", false),
                ("label", "character varying", false),
                ("n", "bigint", false),
            ],
        );
        let rows: Vec<BulkRow> = (1..=ROWS)
            .map(|i| {
                let n = (i % 7 != 0).then(|| (i * 1000).to_string());
                row(
                    i,
                    &[Some(&i.to_string()), Some(&format!("row {i}")), n.as_deref()],
                )
            })
            .collect();
        let batches = batched(3, rows);
        assert_eq!(batches.len(), 100, "{k:?}: 500 rows per batch");
        let import = start(&fx.s, target, vec![], BULK_QUEUE);
        let mut batches = batches.into_iter();
        for batch in batches.by_ref().take(50) {
            import.tx.send(Ok(batch)).await.unwrap();
        }
        import.wait_written(k, ROWS / 2).await;
        // Half-way: nothing is visible to anybody else.
        if fx.server() {
            let o = fx.other().await;
            assert_eq!(count_on(&o, &t).await, 0, "{k:?}: rows visible before the commit");
            o.close().await.unwrap();
        }
        for batch in batches {
            import.tx.send(Ok(batch)).await.unwrap();
        }
        let progress = import.progress.clone();
        let out = import.finish(k).await;
        assert_committed(k, &out, ROWS);
        assert_eq!(out.unwrap().warnings, 0, "{k:?}");
        assert_eq!(fx.count("t").await, ROWS as i64, "{k:?}");
        assert_eq!(
            fx.read(&format!(
                "SELECT id, label, n FROM {t} WHERE id IN (1, 7, 50000) ORDER BY id"
            ))
            .await,
            [
                texts(&[Some("1"), Some("row 1"), Some("1000")]),
                texts(&[Some("7"), Some("row 7"), None]),
                texts(&[Some("50000"), Some("row 50000"), Some("50000000")]),
            ],
            "{k:?}"
        );
        // Progress after each statement, up to the total.
        let progress = progress.lock().unwrap().clone();
        assert_eq!(progress.len(), 100, "{k:?}");
        assert!(progress.windows(2).all(|w| w[0] < w[1]), "{k:?}");
        assert_eq!(progress.last(), Some(&ROWS), "{k:?}");
        fx.assert_released(fx.backend_id().await.as_deref(), "t").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn type_error_reports_line_and_leaves_table_empty() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        // SQLite converts by affinity and keeps what it cannot convert: a STRICT table
        // is what refuses a value there.
        let strict = if fx.server() { "" } else { " STRICT" };
        fx.run(&format!(
            "CREATE TABLE {} (id integer PRIMARY KEY, n integer){strict}",
            fx.q("t")
        ))
        .await;
        let target = fx.target("t", &[("id", "integer", false), ("n", "integer", false)]);
        let rows: Vec<BulkRow> = (1..=2000u64)
            .map(|i| {
                let n = if i == 1234 { "abc".to_string() } else { i.to_string() };
                row(i, &[Some(&i.to_string()), Some(&n)])
            })
            .collect();
        let out = fx.import(target, rows).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(out.inserted, 0, "{k:?}");
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
        assert_eq!(failure.line, Some(1234), "{k:?}: {failure:?}");
        assert_eq!(failure.lines, None, "{k:?}");
        assert_eq!(failure.error.kind, ErrorKind::Query, "{k:?}: {failure:?}");
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_released(fx.backend_id().await.as_deref(), "t").await;
        fx.assert_usable().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unique_conflict_across_batches_reports_range() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q("t")))
            .await;
        // Three statements of 100 rows; line 250 repeats the key of line 10.
        let mut rows = ids(1, 300);
        rows[249] = row(250, &[Some("10")]);
        let batches: Vec<Vec<BulkRow>> = rows.chunks(100).map(<[BulkRow]>::to_vec).collect();
        let out = fx
            .import_batches(fx.target("t", &[("id", "integer", false)]), vec![], batches)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
        // No row of the third statement fails alone once the first is rolled back.
        assert_eq!(failure.line, None, "{k:?}: {failure:?}");
        assert_eq!(failure.lines, Some((201, 300)), "{k:?}: {failure:?}");
        assert_eq!(failure.error.kind, ErrorKind::Query, "{k:?}");
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_released(fx.backend_id().await.as_deref(), "t").await;
    }
}

/// A constraint violated by row 9,999 of 10,000: the table is exactly as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn constraint_violation_at_row_9999_leaves_the_table_unchanged() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        fx.run(&format!(
            "CREATE TABLE {t} (id integer PRIMARY KEY, v varchar(20) NOT NULL)"
        ))
        .await;
        fx.run(&format!(
            "INSERT INTO {t} (id, v) VALUES (-1, 'kept'), (-2, 'kept too'), (-3, 'and this')"
        ))
        .await;
        let before = fx.read(&format!("SELECT id, v FROM {t} ORDER BY id")).await;
        assert_eq!(before.len(), 3, "{k:?}");
        let target = fx.target(
            "t",
            &[("id", "integer", false), ("v", "character varying", false)],
        );
        let rows: Vec<BulkRow> = (1..=10_000u64)
            .map(|i| {
                let v = (i != 9_999).then(|| format!("v{i}"));
                row(i, &[Some(&i.to_string()), v.as_deref()])
            })
            .collect();
        let out = fx.import(target, rows).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
        assert_eq!(failure.line, Some(9_999), "{k:?}: {failure:?}");
        assert_eq!(out.inserted, 0, "{k:?}");
        assert_eq!(
            fx.read(&format!("SELECT id, v FROM {t} ORDER BY id")).await,
            before,
            "{k:?}: the table changed"
        );
        fx.assert_released(fx.backend_id().await.as_deref(), "t").await;
        fx.assert_usable().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prelude_create_table_is_rolled_back() {
    let mut fixtures = pg_fixtures().await;
    fixtures.push(sqlite_fixture().await);
    for fx in fixtures {
        let k = fx.kind;
        let t = fx.q("made");
        let prelude = vec![format!(
            "CREATE TABLE {t} (id integer PRIMARY KEY, n integer NOT NULL)"
        )];
        let target = fx.target("made", &[("id", "integer", false), ("n", "integer", false)]);
        let bad = vec![
            row(1, &[Some("1"), Some("10")]),
            row(2, &[Some("2"), None]),
            row(3, &[Some("3"), Some("30")]),
        ];
        let out = fx
            .import_batches(target.clone(), prelude.clone(), vec![bad])
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
        assert_eq!(failure.line, Some(2), "{k:?}: {failure:?}");
        let gone = fx.s.table_info(&fx.obj("made")).await.unwrap_err();
        assert_eq!(gone.kind, ErrorKind::NotFound, "{k:?}: the table survived");
        // The same prelude with good rows: the table and its rows, together.
        let good = vec![row(1, &[Some("1"), Some("10")]), row(2, &[Some("2"), Some("20")])];
        let out = fx.import_batches(target, prelude.clone(), vec![good]).await;
        assert_committed(k, &out, 2);
        assert_eq!(fx.count("made").await, 2, "{k:?}");
        // A prelude entry is one statement.
        let two = vec![format!("{}; DROP TABLE {t}", prelude[0].replace("made", "other"))];
        let err = fx
            .import_batches(fx.target("made", &[("id", "integer", false)]), two, vec![ids(7, 7)])
            .await
            .unwrap_err();
        assert!(
            matches!(err.kind, ErrorKind::Invalid | ErrorKind::Query),
            "{k:?}: {err:?}"
        );
        assert_eq!(fx.count("made").await, 2, "{k:?}: the second statement ran");
    }
}

/// MySQL commits a `CREATE TABLE` at once and leaves autocommit on: the rows must still be
/// in one transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_prelude_ddl_keeps_the_rows_in_one_transaction() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        let prelude = vec![format!(
            "CREATE TABLE {} (id int PRIMARY KEY, n int NOT NULL)",
            fx.q("made")
        )];
        let target = fx.target("made", &[("id", "int", false), ("n", "int", false)]);
        let first: Vec<BulkRow> = (1..=10u64)
            .map(|i| row(i, &[Some(&i.to_string()), Some("1")]))
            .collect();
        let second: Vec<BulkRow> = (11..=20u64)
            .map(|i| row(i, &[Some(&i.to_string()), (i != 15).then_some("1")]))
            .collect();
        let out = fx
            .import_batches(target, prelude, vec![first, second])
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
        // The diagnosis cannot run the prelude again (the table exists): the range.
        assert_eq!(failure.lines, Some((11, 20)), "{k:?}: {failure:?}");
        assert_eq!(failure.error.kind, ErrorKind::Query, "{k:?}");
        // The table is there (MySQL does not roll DDL back), the first statement's rows not.
        assert_eq!(fx.count("made").await, 0, "{k:?}: rows committed with the DDL");
        fx.assert_released(fx.backend_id().await.as_deref(), "made").await;
    }
}

/// All or nothing needs transactions: a MyISAM table would keep the rows of a failed
/// import, and the diagnosis would write them a second time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_transactional_mysql_table_is_refused() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        fx.run(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY) ENGINE=MyISAM",
            fx.q("t")
        ))
        .await;
        let err = fx
            .import(fx.target("t", &[("id", "int", false)]), ids(1, 10))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{k:?}: {err:?}");
        assert!(err.message.contains("MyISAM"), "{k:?}: {}", err.message);
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_usable().await;
    }
}

/// What a `ROLLBACK` does not take back for sure is refused before the first row, and
/// whatever cannot be verified is refused too: a view (its rows go to a MyISAM table
/// here), a table that does not exist, a table with an `INSERT` trigger (it writes to a
/// MyISAM table here, and the diagnosis would replay it), a MariaDB sequence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_targets_a_rollback_cannot_undo_are_refused() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        fx.run(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY) ENGINE=MyISAM",
            fx.q("base")
        ))
        .await;
        fx.run(&format!(
            "CREATE VIEW {} AS SELECT id FROM {}",
            fx.q("v"),
            fx.q("base")
        ))
        .await;
        fx.run(&format!("CREATE TABLE {} (id int PRIMARY KEY)", fx.q("logged")))
            .await;
        fx.run(&format!("CREATE TABLE {} (id int) ENGINE=MyISAM", fx.q("log")))
            .await;
        fx.run(&format!(
            "CREATE TRIGGER {} BEFORE INSERT ON {} FOR EACH ROW INSERT INTO {} VALUES (NEW.id)",
            fx.q("trg"),
            fx.q("logged"),
            fx.q("log")
        ))
        .await;
        // A failing row among the rows: without the refusal, the first statement would
        // leave rows behind and the diagnosis would write them again.
        let mut rows = ids(1, 20);
        rows[14] = row(15, &[Some("not a number")]);
        for (table, needle) in [("v", "view"), ("missing", "not found"), ("logged", "trigger")] {
            let err = fx
                .import(fx.target(table, &[("id", "int", false)]), rows.clone())
                .await
                .expect_err("refused");
            assert_eq!(err.kind, ErrorKind::Invalid, "{k:?} {table}: {err:?}");
            assert!(err.message.contains(needle), "{k:?} {table}: {}", err.message);
            assert!(!outcome_unknown(&err), "{k:?} {table}");
        }
        for table in ["base", "logged", "log"] {
            assert_eq!(fx.count(table).await, 0, "{k:?}: rows in {table}");
        }
        if k == DriverKind::MariaDb {
            let seq = fx.q("seq");
            fx.run(&format!("CREATE SEQUENCE {seq}")).await;
            let target = fx.target("seq", &[("next_not_cached_value", "bigint", false)]);
            let err = fx
                .import(target, vec![row(1, &[Some("500")])])
                .await
                .expect_err("refused");
            assert_eq!(err.kind, ErrorKind::Invalid, "{k:?}: {err:?}");
            assert!(err.message.contains("sequence"), "{k:?}: {}", err.message);
            // The sequence did not move.
            assert_eq!(
                fx.scalar(&format!("SELECT NEXTVAL({seq})")).await.as_deref(),
                Some("1"),
                "{k:?}"
            );
        }
        fx.assert_released(fx.backend_id().await.as_deref(), "logged").await;
        fx.assert_usable().await;
    }
}

/// The rows written are the ones the server counted: a trigger that skips rows
/// (PostgreSQL) or a conflict clause that ignores them (SQLite) is not counted as written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn inserted_is_the_servers_count() {
    for fx in pg_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        let skip = fx.q("skip_even");
        fx.run(&format!("CREATE TABLE {t} (id integer PRIMARY KEY)")).await;
        fx.run(&format!(
            "CREATE FUNCTION {skip}() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN \
             IF NEW.id % 2 = 0 THEN RETURN NULL; END IF; RETURN NEW; END $f$"
        ))
        .await;
        fx.run(&format!(
            "CREATE TRIGGER skip BEFORE INSERT ON {t} FOR EACH ROW EXECUTE FUNCTION {skip}()"
        ))
        .await;
        let out = fx.import(fx.target("t", &[("id", "integer", false)]), ids(1, 10)).await;
        assert_committed(k, &out, 5);
        assert_eq!(fx.count("t").await, 5, "{k:?}");
    }
    let fx = sqlite_fixture().await;
    fx.run("CREATE TABLE t (id INTEGER PRIMARY KEY ON CONFLICT IGNORE)").await;
    let rows = vec![
        row(1, &[Some("1")]),
        row(2, &[Some("2")]),
        row(3, &[Some("2")]),
        row(4, &[Some("3")]),
    ];
    let out = fx.import(fx.target("t", &[("id", "INTEGER", false)]), rows).await;
    assert_committed(fx.kind, &out, 3);
    assert_eq!(fx.count("t").await, 3);
}

/// A database quotes the value it refuses: with a 1 MiB field the message would be 1 MiB
/// (PostgreSQL: `invalid input syntax for type integer: "<the whole field>"`). What is
/// reported stays short.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failure_message_is_short_even_for_a_huge_value() {
    let huge = "x".repeat(1024 * 1024);
    for fx in all_fixtures().await {
        let k = fx.kind;
        let strict = if fx.server() { "" } else { " STRICT" };
        fx.run(&format!(
            "CREATE TABLE {} (id integer PRIMARY KEY, n integer){strict}",
            fx.q("t")
        ))
        .await;
        let target = fx.target("t", &[("id", "integer", false), ("n", "integer", false)]);
        // In a statement of several rows (diagnosed) and alone.
        for rows in [
            vec![
                row(1, &[Some("1"), Some("1")]),
                row(2, &[Some("2"), Some(&huge)]),
                row(3, &[Some("3"), Some("3")]),
            ],
            vec![row(2, &[Some("2"), Some(&huge)])],
        ] {
            let batches = vec![rows];
            let out = fx
                .import_batches(target.clone(), vec![], batches)
                .await
                .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
            let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: no failure"));
            assert_eq!(failure.line, Some(2), "{k:?}");
            let message = &failure.error.message;
            assert!(
                message.len() <= MAX_MESSAGE_BYTES,
                "{k:?}: a message of {} bytes",
                message.len()
            );
            if k == DriverKind::Postgres {
                assert!(message.starts_with("invalid input syntax"), "{k:?}: {message}");
                assert!(message.ends_with('…'), "{k:?}: {message}");
            }
        }
        assert_eq!(fx.count("t").await, 0, "{k:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Cancel, a producer that stalls, a caller that goes away
// ---------------------------------------------------------------------------------------

/// A statement waiting for a lock held by another connection is cancelled: nothing is
/// written, no lock or transaction is left, and the session imports again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_rolls_back() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q("t")))
            .await;
        let id = fx.backend_id().await;
        let target = fx.target("t", &[("id", "integer", false)]);
        let holder = if fx.server() {
            Some(fx.hold_row("t", 150).await)
        } else {
            None
        };
        let import = start(&fx.s, target, vec![], BULK_QUEUE);
        import.tx.send(Ok(ids(1, 100))).await.unwrap();
        import.wait_written(k, 100).await;
        if holder.is_some() {
            // The second statement holds the key 150: it waits for the other connection.
            import.tx.send(Ok(ids(101, 200))).await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(!import.task.is_finished(), "{k:?}: the insert did not wait");
        }
        let tx = import.tx.clone();
        let err = import
            .cancel(&fx.s, k, holder.is_some())
            .await
            .expect_err("cancelled");
        assert_eq!(err.kind, ErrorKind::Cancelled, "{k:?}: {err:?}");
        assert!(!outcome_unknown(&err), "{k:?}");
        // The producer was still there: the cancel did not wait for it.
        drop(tx);
        if let Some(o) = holder {
            o.execute("ROLLBACK").await.unwrap();
            o.close().await.unwrap();
        }
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_released(id.as_deref(), "t").await;
        fx.assert_usable().await;
    }
}

/// The producer stalls and only the job's flag says "cancel" (no statement runs, so the
/// driver's canceller has nothing to interrupt): the import still ends, rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_while_the_producer_stalls_rolls_back() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q("t")))
            .await;
        let id = fx.backend_id().await;
        let import = start(&fx.s, fx.target("t", &[("id", "integer", false)]), vec![], 1);
        import.tx.send(Ok(ids(1, 100))).await.unwrap();
        import.wait_written(k, 100).await;
        let tx = import.tx.clone();
        let started = Instant::now();
        let err = import.cancel(&fx.s, k, false).await.expect_err("cancelled");
        assert_eq!(err.kind, ErrorKind::Cancelled, "{k:?}: {err:?}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{k:?}: the cancel waited for the producer"
        );
        drop(tx);
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_released(id.as_deref(), "t").await;
        fx.assert_usable().await;
    }
}

/// The producer is read only as fast as the server writes: while a statement waits for a
/// lock, the batches stay with the producer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn producer_is_not_read_faster_than_the_server_writes() {
    let mut fixtures = pg_fixtures().await;
    fixtures.extend(mysql_fixtures().await);
    for fx in fixtures {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q("t")))
            .await;
        let holder = fx.hold_row("t", 5).await;
        let import = start(&fx.s, fx.target("t", &[("id", "integer", false)]), vec![], 1);
        let sent = Arc::new(AtomicUsize::new(0));
        let producer = {
            let (tx, sent) = (import.tx.clone(), sent.clone());
            tokio::spawn(async move {
                for b in 0..50u64 {
                    if tx.send(Ok(ids(b * 10 + 1, b * 10 + 10))).await.is_err() {
                        return;
                    }
                    sent.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        // The first statement (ids 1 to 10) waits for the key 5.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let taken = sent.load(Ordering::SeqCst);
        assert!(
            taken <= 3,
            "{k:?}: {taken} batches taken while the server was not writing"
        );
        assert_eq!(import.written(), 0, "{k:?}");
        holder.execute("ROLLBACK").await.unwrap();
        holder.close().await.unwrap();
        tokio::time::timeout(DEADLINE, producer)
            .await
            .unwrap_or_else(|_| panic!("{k:?}: the producer never finished"))
            .unwrap();
        let out = import.finish(k).await;
        assert_committed(k, &out, 500);
        assert_eq!(fx.count("t").await, 500, "{k:?}");
    }
}

/// The caller's task is aborted mid-import: the transaction ends (the rows are gone, the
/// table is free), and the session is either usable or closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_aborted_import_leaves_no_transaction() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        fx.run(&format!("CREATE TABLE {t} (id integer PRIMARY KEY)")).await;
        let import = start(&fx.s, fx.target("t", &[("id", "integer", false)]), vec![], 1);
        import.tx.send(Ok(ids(1, 10))).await.unwrap();
        import.wait_written(k, 10).await;
        import.task.abort();
        assert!(import.task.await.unwrap_err().is_cancelled(), "{k:?}");
        drop(import.tx);
        if fx.server() {
            // The key 1 is free again once the server ended the transaction.
            let o = fx.other().await;
            let bound = if fx.mysql() {
                "SET SESSION innodb_lock_wait_timeout = 30"
            } else {
                "SET lock_timeout = '30s'"
            };
            o.execute(bound).await.unwrap();
            o.execute(&format!("INSERT INTO {t} (id) VALUES (1)"))
                .await
                .unwrap_or_else(|e| panic!("{k:?}: the aborted import still holds its rows: {e:?}"));
            assert_eq!(count_on(&o, &t).await, 1, "{k:?}");
            o.close().await.unwrap();
        } else {
            let c = rusqlite::Connection::open(fx.path.as_ref().unwrap()).unwrap();
            c.busy_timeout(Duration::from_secs(30)).unwrap();
            c.execute_batch("BEGIN EXCLUSIVE; COMMIT;")
                .unwrap_or_else(|e| panic!("{k:?}: database still locked: {e}"));
            let n: i64 = c.query_row("SELECT COUNT(*) FROM t", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 0, "{k:?}");
        }
        match fx.s.query(&plain("SELECT 1")).await {
            Ok(_) => {}
            Err(e) => assert_eq!(e.kind, ErrorKind::ConnectionLost, "{k:?}: {e:?}"),
        }
    }
}

/// MySQL / MariaDB: `completion_type` turns a plain `COMMIT` / `ROLLBACK` into `AND CHAIN`
/// (1: a new transaction opens at once) or `RELEASE` (2: the server closes the session). An
/// import ends its transaction whatever the session's value: the session stays open and
/// outside any transaction after a commit, and after a refused batch that is rolled back
/// then replayed row by row (the failing line is still named, #826).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_import_ignores_completion_type() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        for completion_type in [0, 1, 2] {
            let label = format!("{k:?} completion_type = {completion_type}");
            fx.run(&format!("SET SESSION completion_type = {completion_type}"))
                .await;
            let t = format!("ct_{completion_type}");
            fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q(&t)))
                .await;
            let target = fx.target(&t, &[("id", "integer", false)]);
            // COMMIT.
            let out = fx
                .import(target.clone(), ids(1, 3))
                .await
                .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            assert!(out.failure.is_none(), "{label}: {:?}", out.failure);
            assert_eq!(out.inserted, 3, "{label}");
            assert!(!fx.s.is_lost(), "{label}: commit");
            assert!(!in_transaction(&fx).await, "{label}: commit");
            // ROLLBACK, then the replay: the second batch repeats key 2 on line 5.
            let rows = vec![row(4, &[Some("10")]), row(5, &[Some("2")])];
            let out = fx
                .import(target.clone(), rows)
                .await
                .unwrap_or_else(|e| panic!("{label}: {e:?}"));
            assert_eq!(out.inserted, 0, "{label}");
            let failure = out.failure.unwrap_or_else(|| panic!("{label}: no failure"));
            assert_eq!(failure.line, Some(5), "{label}: {failure:?}");
            assert!(!fx.s.is_lost(), "{label}: rollback");
            assert!(!in_transaction(&fx).await, "{label}: rollback");
            assert_eq!(fx.count(&t).await, 3, "{label}");
        }
        fx.assert_usable().await;
    }
}

/// Whether the session is inside a transaction, asked on the session itself. MariaDB has
/// `@@in_transaction`. MySQL refuses to change the characteristics of the next transaction
/// while one is open (error 1568); outside one, `SET TRANSACTION ISOLATION LEVEL
/// REPEATABLE READ` only restates the default.
async fn in_transaction(fx: &Fx) -> bool {
    if fx.kind == DriverKind::MariaDb {
        return fx.read("SELECT @@in_transaction").await != [texts(&[Some("0")])];
    }
    match fx
        .s
        .execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await
    {
        Ok(_) => false,
        Err(e) if e.message.contains("while a transaction is in progress") => true,
        Err(e) => panic!("{}", e.message),
    }
}

// ---------------------------------------------------------------------------------------
// The commit
// ---------------------------------------------------------------------------------------

/// PostgreSQL: the backend dies inside `COMMIT` (a deferred trigger terminates it). The
/// client cannot know whether the commit went through: neither "failed" nor "done".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pg_connection_lost_during_commit_is_an_unknown_outcome() {
    for fx in pg_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        let die = fx.q("die");
        fx.run(&format!("CREATE TABLE {t} (id integer PRIMARY KEY)")).await;
        fx.run(&format!(
            "CREATE FUNCTION {die}() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN \
             PERFORM pg_terminate_backend(pg_backend_pid()); PERFORM pg_sleep(30); \
             RETURN NULL; END $f$"
        ))
        .await;
        fx.run(&format!(
            "CREATE CONSTRAINT TRIGGER die_at_commit AFTER INSERT ON {t} \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (NEW.id = 2) \
             EXECUTE FUNCTION {die}()"
        ))
        .await;
        let err = fx
            .import(fx.target("t", &[("id", "integer", false)]), ids(1, 3))
            .await
            .expect_err("the commit was interrupted");
        assert!(outcome_unknown(&err), "{k:?}: {err:?}");
        assert_eq!(err.kind, ErrorKind::Connection, "{k:?}");
        // The session is closed, not left half-way.
        let deadline = Instant::now() + DEADLINE;
        while !fx.s.is_lost() {
            assert!(Instant::now() < deadline, "{k:?}: the session is not closed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let lost = fx.s.query(&plain("SELECT 1")).await.unwrap_err();
        assert_eq!(lost.kind, ErrorKind::ConnectionLost, "{k:?}");
    }
}

/// MySQL / MariaDB: the connection is killed while its `COMMIT` waits (a global read lock
/// held by another connection blocks commits).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_connection_lost_during_commit_is_an_unknown_outcome() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id int PRIMARY KEY)", fx.q("t")))
            .await;
        let id = fx.backend_id().await.expect("connection id");
        let import = start(&fx.s, fx.target("t", &[("id", "int", false)]), vec![], 1);
        import.tx.send(Ok(ids(1, 10))).await.unwrap();
        import.wait_written(k, 10).await;
        let locker = fx.other().await;
        locker.execute("SET SESSION lock_wait_timeout = 30").await.unwrap();
        locker
            .execute("FLUSH TABLES WITH READ LOCK")
            .await
            .unwrap_or_else(|e| panic!("{k:?}: global read lock: {e:?}"));
        // No more rows: the import sends its COMMIT, which waits for the lock.
        let Import { task, tx, .. } = import;
        drop(tx);
        let watcher = fx.other().await;
        let waiting = format!(
            "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
             WHERE ID = {id} AND INFO LIKE 'COMMIT%'"
        );
        let deadline = Instant::now() + DEADLINE;
        while read_on(&watcher, &waiting).await != [texts(&[Some("1")])] {
            assert!(!task.is_finished(), "{k:?}: the commit did not wait");
            assert!(Instant::now() < deadline, "{k:?}: the commit never started");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        watcher.execute(&format!("KILL {id}")).await.unwrap();
        let out = tokio::time::timeout(DEADLINE, task)
            .await
            .unwrap_or_else(|_| panic!("{k:?}: the import did not end"))
            .unwrap();
        locker.execute("UNLOCK TABLES").await.unwrap();
        locker.close().await.unwrap();
        watcher.close().await.unwrap();
        let err = out.expect_err("the commit was interrupted");
        assert!(outcome_unknown(&err), "{k:?}: {err:?}");
        assert_eq!(err.kind, ErrorKind::Connection, "{k:?}");
        assert!(fx.s.is_lost(), "{k:?}: the session is not closed");
    }
}

/// SQLite: a reader on another connection makes `COMMIT` fail (the file is locked).
/// Nothing was written, and that is certain: a failure, rolled back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sqlite_refused_commit_is_a_failure_and_rolls_back() {
    let fx = sqlite_fixture().await;
    fx.run("CREATE TABLE t (id INTEGER PRIMARY KEY)").await;
    fx.run("INSERT INTO t (id) VALUES (-1)").await;
    let target = fx.target("t", &[("id", "integer", false)]);
    {
        let reader = rusqlite::Connection::open(fx.path.as_ref().unwrap()).unwrap();
        let mut stmt = reader.prepare("SELECT id FROM t").unwrap();
        let mut rows = stmt.query([]).unwrap();
        // A statement in the middle of its rows keeps its read lock on the file.
        assert!(rows.next().unwrap().is_some());
        let out = fx.import(target.clone(), ids(1, 10)).await.unwrap();
        let failure = out.failure.expect("the commit was refused");
        assert_eq!((failure.line, failure.lines), (None, None), "{failure:?}");
        assert_eq!(failure.error.kind, ErrorKind::Query, "{failure:?}");
        assert_eq!(out.inserted, 0);
    }
    assert_eq!(fx.count("t").await, 1, "the rows were written");
    fx.assert_released(None, "t").await;
    let out = fx.import(target, ids(1, 10)).await;
    assert_committed(fx.kind, &out, 10);
    assert_eq!(fx.count("t").await, 11);
}

// ---------------------------------------------------------------------------------------
// Bound values, quoted names
// ---------------------------------------------------------------------------------------

/// Values that would be SQL if they were ever written into the statement.
const HOSTILE_VALUES: [&str; 8] = [
    "'); DROP TABLE t; --",
    "a\\'b",
    "trailing backslash \\",
    "\"double\" `back` 'single'",
    "$1 ? :name @var",
    "line one\nline two\r\n\ttab",
    "/* comment */ -- dash # hash",
    "héllo wörld ✓",
];

/// Names that would be SQL if they were not quoted.
const HOSTILE_TABLE: &str = "we\"ird`t]a;b -- 'x'";
const HOSTILE_COLUMNS: [&str; 8] = [
    "c\"1",
    "c`2",
    "c]3 [x",
    "c\n4",
    "c;5 -- x /* y",
    "c\\6",
    "c'7 ?",
    "ünï $1",
];

async fn hostile_round_trip(fx: &Fx, table: &str, what: &str) {
    let k = fx.kind;
    let d = fx.d();
    let t = fx.q(table);
    let columns: Vec<String> = HOSTILE_COLUMNS
        .iter()
        .map(|c| format!("{} varchar(100)", quote_ident(d, c)))
        .collect();
    fx.run(&format!(
        "CREATE TABLE {t} (id integer PRIMARY KEY, {})",
        columns.join(", ")
    ))
    .await;
    let mut cols: Vec<(&str, &str, bool)> = vec![("id", "integer", false)];
    cols.extend(HOSTILE_COLUMNS.iter().map(|c| (*c, "character varying", false)));
    // Row n holds the values rotated by n: every value meets every column.
    let n = HOSTILE_VALUES.len();
    let expected: Vec<Vec<Option<String>>> = (0..n)
        .map(|r| {
            let mut vals = vec![Some((r + 1).to_string())];
            vals.extend((0..n).map(|c| Some(HOSTILE_VALUES[(r + c) % n].to_string())));
            vals
        })
        .collect();
    let rows: Vec<BulkRow> = expected
        .iter()
        .enumerate()
        .map(|(i, values)| BulkRow {
            line: i as u64 + 1,
            values: values.clone(),
        })
        .collect();
    let out = fx.import(fx.target(table, &cols), rows).await;
    assert_committed(k, &out, n as u64);
    assert_eq!(
        fx.read(&format!("SELECT * FROM {t} ORDER BY id")).await,
        expected,
        "{k:?} {what}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hostile_names_and_values_are_quoted_and_bound() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        // Something a spliced value or name would destroy.
        fx.run(&format!("CREATE TABLE {} (id integer PRIMARY KEY)", fx.q("t")))
            .await;
        fx.run(&format!("INSERT INTO {} (id) VALUES (1)", fx.q("t")))
            .await;
        if fx.mysql() {
            // Under every way the session can tokenize strings and names.
            let modes = [
                "",
                "ANSI_QUOTES",
                "NO_BACKSLASH_ESCAPES",
                "ANSI_QUOTES,NO_BACKSLASH_ESCAPES,PIPES_AS_CONCAT",
            ];
            for (i, mode) in modes.iter().enumerate() {
                fx.run(&format!("SET SESSION sql_mode = '{mode}'")).await;
                let before = fx.scalar("SELECT @@SESSION.sql_mode").await;
                let table = format!("{HOSTILE_TABLE} {i}");
                hostile_round_trip(&fx, &table, mode).await;
                // The import's own strict mode did not stay on the session.
                assert_eq!(
                    fx.scalar("SELECT @@SESSION.sql_mode").await,
                    before,
                    "{k:?} {mode}: sql_mode not restored"
                );
            }
        } else {
            hostile_round_trip(&fx, HOSTILE_TABLE, "").await;
        }
        assert_eq!(fx.count("t").await, 1, "{k:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_nul_byte_in_a_name_is_refused() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.run(&format!(
            "CREATE TABLE {} (id integer PRIMARY KEY, a integer)",
            fx.q("t")
        ))
        .await;
        let mut table = fx.target("t", &[("id", "integer", false)]);
        table.object.name = "t\0x".into();
        let mut schema = fx.target("t", &[("id", "integer", false)]);
        schema.object.schema = Some(format!("{}\0", fx.schema));
        let column = fx.target("t", &[("id", "integer", false), ("a\0b", "integer", false)]);
        for target in [table, schema, column] {
            let ncols = target.columns.len();
            let rows = vec![row(1, &vec![Some("1"); ncols])];
            let err = fx.import(target, rows).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{k:?}: {err:?}");
            assert!(err.message.contains("NUL"), "{k:?}: {}", err.message);
        }
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        fx.assert_released(fx.backend_id().await.as_deref(), "t").await;
    }
}

/// A 1 MiB name goes as far as the engine allows: SQLite has such columns; PostgreSQL
/// would cut the name to its first 63 bytes (and write to that column), so it is refused;
/// MySQL refuses it itself. Never a partial write, and the session stays usable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_1_mib_name_goes_as_far_as_the_engine_allows() {
    let long = "n".repeat(1024 * 1024);
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        match k {
            DriverKind::Sqlite => {
                fx.run(&format!(
                    "CREATE TABLE {t} (id INTEGER PRIMARY KEY, {} TEXT)",
                    quote_ident(fx.d(), &long)
                ))
                .await;
                let target = fx.target("t", &[("id", "integer", false), (long.as_str(), "text", false)]);
                let rows = vec![row(1, &[Some("1"), Some("a")]), row(2, &[Some("2"), None])];
                let out = fx.import(target, rows).await;
                assert_committed(k, &out, 2);
                assert_eq!(fx.count("t").await, 2, "{k:?}");
            }
            _ => {
                // A column named by the first 63 bytes: what PostgreSQL would cut to.
                let short = &long[..63];
                fx.run(&format!(
                    "CREATE TABLE {t} (id integer PRIMARY KEY, {} varchar(10))",
                    quote_ident(fx.d(), short)
                ))
                .await;
                let target = fx.target(
                    "t",
                    &[("id", "integer", false), (long.as_str(), "character varying", false)],
                );
                let rows = vec![row(1, &[Some("1"), Some("a")]), row(2, &[Some("2"), None])];
                match fx.import(target, rows.clone()).await {
                    Ok(out) => {
                        assert!(fx.mysql(), "{k:?}: the long name was accepted");
                        assert!(out.failure.is_some(), "{k:?}: the long name was accepted");
                    }
                    Err(e) => {
                        assert!(!outcome_unknown(&e), "{k:?}: {e:?}");
                        if k == DriverKind::Postgres {
                            assert_eq!(e.kind, ErrorKind::Invalid, "{k:?}: {e:?}");
                            assert!(e.message.contains("longer"), "{k:?}: {}", e.message);
                        }
                    }
                }
                assert_eq!(fx.count("t").await, 0, "{k:?}");
                // The longest name the engine has works.
                let target = fx.target(
                    "t",
                    &[("id", "integer", false), (short, "character varying", false)],
                );
                let out = fx.import(target, rows).await;
                assert_committed(k, &out, 2);
            }
        }
        fx.assert_usable().await;
    }
}

// ---------------------------------------------------------------------------------------
// Limits: parameters, bytes
// ---------------------------------------------------------------------------------------

/// 100 columns: the producer's batch (70,000 values) is more than any engine binds in one
/// statement (PostgreSQL and MySQL 65,535, SQLite 32,766): it is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hundred_columns_stay_under_the_parameter_limit() {
    const COLS: u64 = 100;
    const ROWS: u64 = 1400;
    assert_eq!(rows_per_batch(COLS as usize), 300);
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("wide");
        let names: Vec<String> = (1..=COLS).map(|c| format!("c{c}")).collect();
        let defs: Vec<String> = names.iter().map(|n| format!("{n} integer")).collect();
        fx.run(&format!("CREATE TABLE {t} ({})", defs.join(", "))).await;
        let cols: Vec<(&str, &str, bool)> =
            names.iter().map(|n| (n.as_str(), "integer", false)).collect();
        let rows: Vec<BulkRow> = (1..=ROWS)
            .map(|i| BulkRow {
                line: i,
                values: (1..=COLS).map(|c| Some((i * 100 + c).to_string())).collect(),
            })
            .collect();
        // Two batches of 700 rows: 70,000 values each.
        let batches: Vec<Vec<BulkRow>> = rows.chunks(700).map(<[BulkRow]>::to_vec).collect();
        let import = start(&fx.s, fx.target("wide", &cols), vec![], BULK_QUEUE);
        for batch in batches {
            import.tx.send(Ok(batch)).await.unwrap();
        }
        let progress = import.progress.clone();
        let out = import.finish(k).await;
        assert_committed(k, &out, ROWS);
        let sum_i: u64 = (1..=ROWS).sum::<u64>() * 100;
        assert_eq!(
            fx.read(&format!("SELECT COUNT(*), SUM(c1), SUM(c100) FROM {t}"))
                .await,
            [vec![
                Some(ROWS.to_string()),
                Some((sum_i + ROWS).to_string()),
                Some((sum_i + ROWS * COLS).to_string()),
            ]],
            "{k:?}"
        );
        // No statement held more than 300 rows (30,000 values).
        let progress = progress.lock().unwrap().clone();
        let mut last = 0;
        for written in progress {
            assert!(written - last <= 300, "{k:?}: {} rows in one statement", written - last);
            last = written;
        }
        assert_eq!(last, ROWS, "{k:?}");
    }
}

/// A text of `len` bytes whose every part tells where it is.
fn pattern(len: usize) -> String {
    (0..len)
        .map(|i| (b'a' + ((i / 1024 + i % 1024 * 7) % 26) as u8) as char)
        .collect()
}

/// Checks that row `id` of `t (id, v)` holds `text` whole.
async fn assert_whole(fx: &Fx, t: &str, id: u64, text: &str) {
    let k = fx.kind;
    let len = text.len();
    let mid = len / 2;
    let got = fx
        .read(&format!(
            "SELECT LENGTH(v), SUBSTR(v, 1, 32), SUBSTR(v, {}, 32), SUBSTR(v, {}, 32) \
             FROM {t} WHERE id = {id}",
            mid + 1,
            len - 31
        ))
        .await;
    assert_eq!(
        got,
        [vec![
            Some(len.to_string()),
            Some(text[..32].to_string()),
            Some(text[mid..mid + 32].to_string()),
            Some(text[len - 32..].to_string()),
        ]],
        "{k:?}: the value is not whole"
    );
}

/// A row with a 16 MiB value: written whole where the engine takes it, refused with its
/// line where it does not (MariaDB's default `max_allowed_packet` is 16 MiB). Never the
/// connection dropped mid-import, never a part of the rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_16_mib_value_is_written_whole_or_refused_with_its_line() {
    const BIG: usize = 16 * 1024 * 1024;
    let big = pattern(BIG);
    let medium = pattern(4 * 1024 * 1024 - 4096);
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        let ty = if fx.mysql() { "longtext" } else { "text" };
        fx.run(&format!("CREATE TABLE {t} (id integer PRIMARY KEY, v {ty})"))
            .await;
        let target = fx.target("t", &[("id", "integer", false), ("v", "text", false)]);
        let rows = vec![
            row(1, &[Some("1"), Some("small")]),
            row(2, &[Some("2"), Some(&big)]),
            row(3, &[Some("3"), Some("tail")]),
        ];
        let batches = batched(2, rows);
        // Bounded in bytes: the big record closes its batch.
        assert_eq!(batches.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
        let out = fx
            .import_batches(target.clone(), vec![], batches)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        match out.failure {
            None => {
                assert_eq!(out.inserted, 3, "{k:?}");
                assert_eq!(fx.count("t").await, 3, "{k:?}");
                assert_whole(&fx, &t, 2, &big).await;
            }
            Some(failure) => {
                assert!(fx.mysql(), "{k:?}: {failure:?}");
                eprintln!("{k:?}: 16 MiB value refused: {}", failure.error.message);
                assert_eq!(failure.line, Some(2), "{k:?}: {failure:?}");
                assert_eq!(fx.count("t").await, 0, "{k:?}");
                assert!(!fx.s.is_lost(), "{k:?}: the connection was dropped");
            }
        }
        // Under every server's limits: several statements of megabytes each.
        fx.run(&format!("DELETE FROM {t}")).await;
        let rows: Vec<BulkRow> = (1..=5u64)
            .map(|i| row(i, &[Some(&i.to_string()), Some(&medium)]))
            .collect();
        let batches = batched(2, rows);
        assert!(batches.len() > 1, "{k:?}: batches are bounded in bytes");
        for batch in &batches {
            let bytes: usize = batch.iter().flat_map(|r| &r.values).flatten().map(String::len).sum();
            assert!(bytes <= MAX_BATCH_BYTES + medium.len(), "{k:?}: {bytes}");
        }
        let out = fx.import_batches(target, vec![], batches).await;
        assert_committed(k, &out, 5);
        assert_whole(&fx, &t, 5, &medium).await;
        fx.assert_usable().await;
    }
}

// ---------------------------------------------------------------------------------------
// Types, defaults, warnings
// ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn types_round_trip() {
    let all_bytes: String = (0..=255u8).map(|b| format!("{b:02x}")).collect();
    let bin = format!("0x{all_bytes}");
    let bin = bin.as_str();
    let big = "9223372036854775807";
    let dec = "123456789012345678901234567890.1234567891";
    let json = r#"{"a": [1, 2, {"b": null}], "big": 12345678901234567890, "s": "x\"y"}"#;
    let text = "héllo \"q\" 'single' \\ back\nnew ✓ '); DROP TABLE t; --";
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        // (column, type in the table, base type, binary, value, what is read back)
        let ts_in = match k {
            DriverKind::Postgres => "2026-03-04 05:06:07.123456+02",
            _ => "2026-03-04 05:06:07.123456",
        };
        let ts_out = match k {
            DriverKind::Postgres => "2026-03-04 03:06:07.123456+00",
            _ => "2026-03-04 05:06:07.123456",
        };
        let spec: Vec<(&str, &str, &str, bool, &str, &str)> = match k {
            DriverKind::Postgres => vec![
                ("b", "boolean", "boolean", false, "true", "true"),
                ("big", "bigint", "bigint", false, big, big),
                ("n", "numeric(50,10)", "numeric", false, dec, dec),
                ("ts", "timestamptz", "timestamp with time zone", false, ts_in, ts_out),
                ("d", "date", "date", false, "2026-03-04", "2026-03-04"),
                ("bin", "bytea", "bytea", true, bin, bin),
                ("j", "jsonb", "jsonb", false, json, json),
                ("txt", "text", "text", false, text, text),
                ("e", "text", "text", false, "", ""),
            ],
            DriverKind::Sqlite => vec![
                ("b", "INTEGER", "INTEGER", false, "1", "1"),
                ("big", "INTEGER", "INTEGER", false, big, big),
                // NUMERIC affinity would turn it into a float: SQLite keeps exact digits
                // in a TEXT column only.
                ("n", "TEXT", "TEXT", false, dec, dec),
                ("ts", "TEXT", "TEXT", false, ts_in, ts_out),
                ("d", "TEXT", "TEXT", false, "2026-03-04", "2026-03-04"),
                ("bin", "BLOB", "BLOB", true, bin, bin),
                ("j", "TEXT", "TEXT", false, json, json),
                ("txt", "TEXT", "TEXT", false, text, text),
                ("e", "TEXT", "TEXT", false, "", ""),
            ],
            _ => vec![
                ("b", "tinyint(1)", "tinyint", false, "1", "1"),
                ("big", "bigint", "bigint", false, big, big),
                ("n", "decimal(50,10)", "decimal", false, dec, dec),
                ("ts", "datetime(6)", "datetime", false, ts_in, ts_out),
                ("d", "date", "date", false, "2026-03-04", "2026-03-04"),
                ("bin", "longblob", "longblob", true, bin, bin),
                ("j", "json", "json", false, json, json),
                ("txt", "text", "text", false, text, text),
                ("e", "text", "text", false, "", ""),
            ],
        };
        let defs: Vec<String> = spec.iter().map(|c| format!("{} {}", c.0, c.1)).collect();
        fx.run(&format!(
            "CREATE TABLE {t} (id integer PRIMARY KEY, {})",
            defs.join(", ")
        ))
        .await;
        if k == DriverKind::Postgres {
            fx.run("SET TIME ZONE 'UTC'").await;
        }
        let mut cols: Vec<(&str, &str, bool)> = vec![("id", "integer", false)];
        cols.extend(spec.iter().map(|c| (c.0, c.2, c.3)));
        let mut full = vec![Some("1")];
        full.extend(spec.iter().map(|c| Some(c.4)));
        let mut nulls = vec![Some("2")];
        nulls.extend(spec.iter().map(|_| None));
        let out = fx
            .import(fx.target("t", &cols), vec![row(1, &full), row(2, &nulls)])
            .await;
        assert_committed(k, &out, 2);
        let names: Vec<&str> = spec.iter().map(|c| c.0).collect();
        let got = fx
            .read_whole(&format!(
                "SELECT id, {} FROM {t} ORDER BY id",
                names.join(", ")
            ))
            .await;
        assert_eq!(got.len(), 2, "{k:?}");
        for (i, c) in spec.iter().enumerate() {
            let value = got[0][i + 1].as_deref();
            match c.0 {
                // The engine's own JSON text: the same document.
                "j" => {
                    let read: serde_json::Value =
                        serde_json::from_str(value.expect("json")).expect("valid json");
                    let sent: serde_json::Value = serde_json::from_str(c.5).unwrap();
                    assert_eq!(read, sent, "{k:?} {}", c.0);
                }
                "b" if k == DriverKind::Postgres => {
                    assert!(matches!(value, Some("true" | "t")), "{k:?} b: {value:?}");
                }
                _ => assert_eq!(value, Some(c.5), "{k:?} {}", c.0),
            }
            // NULL is NULL, and the empty text above is not.
            assert_eq!(got[1][i + 1], None, "{k:?} {}", c.0);
        }
    }
}

/// Columns the target does not list get what the table gives them: identity, default,
/// generated value.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn omitted_columns_get_their_default() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        let ddl = match k {
            DriverKind::Postgres => format!(
                "CREATE TABLE {t} (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                 v text, d integer DEFAULT 42, g integer GENERATED ALWAYS AS (length(v)) STORED)"
            ),
            DriverKind::Sqlite => format!(
                "CREATE TABLE {t} (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT, \
                 d INTEGER DEFAULT 42, g INTEGER GENERATED ALWAYS AS (length(v)) STORED)"
            ),
            _ => format!(
                "CREATE TABLE {t} (id int AUTO_INCREMENT PRIMARY KEY, v varchar(10), \
                 d int DEFAULT 42, g int GENERATED ALWAYS AS (CHAR_LENGTH(v)) STORED)"
            ),
        };
        fx.run(&ddl).await;
        let rows = vec![row(1, &[Some("a")]), row(2, &[Some("bcd")])];
        let out = fx.import(fx.target("t", &[("v", "text", false)]), rows).await;
        assert_committed(k, &out, 2);
        assert_eq!(
            fx.read(&format!("SELECT id, v, d, g FROM {t} ORDER BY id")).await,
            [
                texts(&[Some("1"), Some("a"), Some("42"), Some("1")]),
                texts(&[Some("2"), Some("bcd"), Some("42"), Some("3")]),
            ],
            "{k:?}"
        );
    }
}

/// The import is strict whatever the session's `sql_mode`: a value MySQL would turn into 0
/// is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_strict_refuses_bad_integer() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id int PRIMARY KEY, n int)", fx.q("t")))
            .await;
        fx.run("SET SESSION sql_mode = ''").await;
        let rows = vec![
            row(1, &[Some("1"), Some("5")]),
            row(2, &[Some("2"), Some("abc")]),
            row(3, &[Some("3"), Some("7")]),
        ];
        let out = fx
            .import(fx.target("t", &[("id", "int", false), ("n", "int", false)]), rows)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let failure = out.failure.unwrap_or_else(|| panic!("{k:?}: the bad integer was stored"));
        assert_eq!(failure.line, Some(2), "{k:?}: {failure:?}");
        assert_eq!(fx.count("t").await, 0, "{k:?}");
        // The session's own mode is back.
        assert_eq!(
            fx.scalar("SELECT @@SESSION.sql_mode").await.as_deref(),
            Some(""),
            "{k:?}"
        );
    }
}

/// Where the server adjusts a value instead of refusing it (a non-strict `sql_mode`, here
/// asked for by the prelude), the outcome says how many warnings it raised.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mysql_non_strict_adjustments_are_counted() {
    for fx in mysql_fixtures().await {
        let k = fx.kind;
        let t = fx.q("t");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, n int, v varchar(3))"
        ))
        .await;
        let before = fx.scalar("SELECT @@SESSION.sql_mode").await;
        let target = fx.target(
            "t",
            &[("id", "int", false), ("n", "int", false), ("v", "varchar", false)],
        );
        let rows = vec![
            row(1, &[Some("1"), Some("5"), Some("abc")]),
            row(2, &[Some("2"), Some("xyz"), Some("too long")]),
        ];
        let out = fx
            .import_batches(
                target.clone(),
                vec!["SET SESSION sql_mode = ''".to_string()],
                vec![rows.clone()],
            )
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(out.failure.is_none(), "{k:?}: {:?}", out.failure);
        assert_eq!(out.inserted, 2, "{k:?}");
        assert!(out.warnings >= 2, "{k:?}: {} warnings", out.warnings);
        assert!(!out.warning_samples.is_empty(), "{k:?}");
        // What the warnings are about: the values are not the ones sent.
        assert_eq!(
            fx.read(&format!("SELECT id, n, v FROM {t} ORDER BY id")).await,
            [
                texts(&[Some("1"), Some("5"), Some("abc")]),
                texts(&[Some("2"), Some("0"), Some("too")]),
            ],
            "{k:?}"
        );
        assert_eq!(fx.scalar("SELECT @@SESSION.sql_mode").await, before, "{k:?}");
        // Without that prelude the same rows are refused, and a clean import warns of nothing.
        fx.run(&format!("DELETE FROM {t}")).await;
        let out = fx.import(target.clone(), rows).await.unwrap();
        assert_eq!(out.failure.map(|f| f.line), Some(Some(2)), "{k:?}");
        let clean = vec![row(1, &[Some("1"), Some("5"), Some("abc")])];
        let out = fx.import(target, clean).await.unwrap();
        assert_eq!((out.inserted, out.warnings), (1, 0), "{k:?}");
        assert!(out.warning_samples.is_empty(), "{k:?}");
    }
}
