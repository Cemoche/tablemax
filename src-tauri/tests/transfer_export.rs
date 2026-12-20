//! File export end to end on every engine (PostgreSQL, MySQL, MariaDB, SQLite), through the
//! `SessionManager` as the `export_start` command runs it (after its save dialog):
//! `transfer::export::check`, then `start_export` with the chosen path, then the job's
//! events. Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB database,
//! SQLite file) through a separate setup connection; schemas are dropped at the end, even
//! when an assertion fails.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{clickhouse_urls, mysql_urls, params_from_url, pg_urls, ssl, unique_schema};
use tablemax_lib::driver::clickhouse::session::ClickHouseSession;
use mysql_async::prelude::Queryable;
use tablemax_lib::driver::dml::RowKey;
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::{Filter, FilterCombine, FilterOp, Statement};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, ObjectRef, PageRequest, ResultSet, Session, SortDir,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::{ExecEvent, SESSION_CLOSED_BY_EXPORT, SessionManager};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, SafeMode};
use tablemax_lib::transfer::export::{self, ExportFormat, ExportRequest, ExportSource};
use tablemax_lib::transfer::formats::{
    CsvEncoder, CsvOptions, JsonArrayWriter, LineBreak, MYSQL_FOOTER,
};
use tablemax_lib::transfer::jobs::{JobKind, TOO_MANY_JOBS};
use tablemax_lib::transfer::{EventSink, MAX_JOBS_PER_WORKSPACE, TransferEvent, TransferStart};
use tablemax_lib::value::CellValue;
use tokio::sync::mpsc;

/// Long enough for a slow CI runner to write 60,000 rows or 20 MiB values.
const WAIT: Duration = Duration::from_secs(120);
const BIG_ROWS: usize = 60_000;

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
                    DriverKind::ClickHouse => ClickHouseSession::connect(&params)
                        .await
                        .map(|s| Arc::new(s) as Arc<dyn Session>),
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
    kind: DriverKind,
    mgr: Arc<SessionManager>,
    ws: String,
    /// Setup connection (DDL, seeding, checks "from another session").
    raw: Arc<dyn Session>,
    schema: String,
    params: Option<ConnectParams>,
    /// SQLite: the database file.
    path: Option<PathBuf>,
    /// Where the exports go.
    out: tempfile::TempDir,
    _cleanup: Option<Cleanup>,
    _dir: tempfile::TempDir,
}

fn manager(dir: &tempfile::TempDir) -> Arc<SessionManager> {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    Arc::new(SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    ))
}

fn config(kind: DriverKind, p: Option<&ConnectParams>, sqlite: Option<String>) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: "export".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: p.map(|p| p.host.clone()).unwrap_or_default(),
        port: p.map(|p| p.port).unwrap_or(0),
        user: p.map(|p| p.user.clone()).unwrap_or_default(),
        database: p.and_then(|p| p.database.clone()),
        sqlite_path: sqlite,
        password_mode: if p.is_some() {
            PasswordMode::Keyring
        } else {
            PasswordMode::None
        },
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

async fn open(mgr: &SessionManager, cfg: ConnectionConfig, password: Option<String>) -> String {
    let saved = mgr.save_connection(cfg, password, None).await.unwrap();
    mgr.open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id
}

async fn server_fixture(url: &str, kind: DriverKind) -> Fx {
    let mut params = params_from_url(url, kind);
    if kind == DriverKind::ClickHouse {
        params.ssl = ssl(SslMode::Disable, None);
    }
    let schema = unique_schema();
    let (raw, create, drop) = match kind {
        DriverKind::Postgres => (
            connect_postgres(&params).await.unwrap(),
            format!("CREATE SCHEMA \"{schema}\""),
            format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
        ),
        DriverKind::ClickHouse => (
            Arc::new(ClickHouseSession::connect(&params).await.unwrap()) as Arc<dyn Session>,
            format!("CREATE DATABASE `{schema}`"),
            format!("DROP DATABASE IF EXISTS `{schema}` SYNC"),
        ),
        _ => (
            connect_mysql(&params).await.unwrap(),
            format!("CREATE DATABASE `{schema}` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"),
            format!("DROP DATABASE IF EXISTS `{schema}`"),
        ),
    };
    raw.execute(&create).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let mut cfg = config(kind, Some(&params), None);
    cfg.ssl = params.ssl.clone();
    let ws = open(&mgr, cfg, params.password.clone()).await;
    Fx {
        kind,
        mgr,
        ws,
        raw,
        schema,
        params: Some(params.clone()),
        path: None,
        out: tempfile::tempdir().unwrap(),
        _cleanup: Some(Cleanup { params, sql: drop }),
        _dir: dir,
    }
}

async fn sqlite_fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    let raw = connect_sqlite(&path).await.unwrap();
    let mgr = manager(&dir);
    let ws = open(
        &mgr,
        config(
            DriverKind::Sqlite,
            None,
            Some(path.to_string_lossy().into_owned()),
        ),
        None,
    )
    .await;
    Fx {
        kind: DriverKind::Sqlite,
        mgr,
        ws,
        raw,
        schema: "main".into(),
        params: None,
        path: Some(path),
        out: tempfile::tempdir().unwrap(),
        _cleanup: None,
        _dir: dir,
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

/// Every fixture: PostgreSQL, MySQL, MariaDB, SQLite.
async fn all_fixtures() -> Vec<Fx> {
    let mut out = Vec::new();
    for url in pg_urls() {
        out.push(server_fixture(&url, DriverKind::Postgres).await);
    }
    for (url, kind) in mysql_targets() {
        out.push(server_fixture(&url, kind).await);
    }
    out.push(sqlite_fixture().await);
    out
}

fn plain(sql: String) -> Statement {
    Statement {
        sql,
        params: vec![],
    }
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn csv_lf(null_text: &str) -> ExportFormat {
    ExportFormat::Csv {
        delimiter: ',',
        header: true,
        null_text: null_text.into(),
        line_break: LineBreak::Lf,
        bom: false,
    }
}

impl Fx {
    fn d(&self) -> Dialect {
        self.kind.dialect().expect("a SQL driver")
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

    /// Picks the engine's variant: PostgreSQL, MySQL/MariaDB, SQLite.
    fn pick<'a>(&self, pg: &'a str, my: &'a str, lite: &'a str) -> &'a str {
        match self.kind {
            DriverKind::Postgres => pg,
            DriverKind::MySql | DriverKind::MariaDb => my,
            _ => lite,
        }
    }

    async fn run(&self, sql: &str) {
        self.raw
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql:.200}: {e:?}", self.kind));
    }

    async fn query(&self, sql: &str) -> ResultSet {
        self.raw
            .query(&plain(sql.into()))
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql:.200}: {e:?}", self.kind))
    }

    /// `big`: ids 1..=BIG_ROWS, labels `row <id>`.
    async fn seed_big(&self) {
        let big = self.q("big");
        match self.kind {
            DriverKind::Postgres => {
                self.run(&format!("CREATE TABLE {big} (id integer PRIMARY KEY, label text NOT NULL)"))
                    .await;
                self.run(&format!(
                    "INSERT INTO {big} SELECT g, 'row ' || g FROM generate_series(1, {BIG_ROWS}) g"
                ))
                .await;
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let digits = self.q("digits");
                self.run(&format!("CREATE TABLE {big} (id int PRIMARY KEY, label varchar(32) NOT NULL)"))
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
                     WHERE x <= {BIG_ROWS}"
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
                     FROM numbers({BIG_ROWS})"
                ))
                .await;
            }
            _ => {
                self.run(&format!("CREATE TABLE {big} (id INTEGER PRIMARY KEY, label TEXT NOT NULL)"))
                    .await;
                self.run(&format!(
                    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
                     WHERE x < {BIG_ROWS}) INSERT INTO {big} SELECT x, 'row ' || x FROM c"
                ))
                .await;
            }
        }
    }

    /// `items (id, name, qty)`: a small table with a NULL and an empty text.
    async fn seed_items(&self) {
        let t = self.q("items");
        let text = self.pick("text", "varchar(40)", "TEXT");
        self.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, name {text}, qty int)"
        ))
        .await;
        self.run(&format!(
            "INSERT INTO {t} VALUES (1, 'apple', 5), (2, 'pear', 0), (3, NULL, 7), \
             (4, '', 2), (5, 'fig, dried', 9), (6, 'kiwi', NULL)"
        ))
        .await;
    }

    fn target(&self, name: &str) -> PathBuf {
        self.out.path().join(name)
    }

    /// Starts an export as `export_start` does once its dialog chose `target`.
    async fn start(
        &self,
        req: ExportRequest,
        target: &Path,
        sink: EventSink,
    ) -> AppResult<TransferStart> {
        let database = self.mgr.workspace_database(&self.ws)?;
        export::check(&self.mgr, &self.ws, &req, false).await?;
        export::start_export(&self.mgr, &self.ws, req, database, false, target.to_path_buf(), sink).await
    }

    /// Runs an export to its end: the final event (checked to be the only one), and the
    /// progress events before it.
    async fn export(&self, req: ExportRequest, target: &Path) -> (TransferEvent, Vec<TransferEvent>) {
        let (sink, mut rx) = collector();
        self.start(req, target, sink)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {e:?}", self.kind));
        let mut progress = Vec::new();
        let last = tokio::time::timeout(WAIT, async {
            loop {
                let e = rx.recv().await.expect("a final event");
                if matches!(e, TransferEvent::Progress { .. }) {
                    progress.push(e);
                } else {
                    return e;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{:?}: the export did not end", self.kind));
        // The job's task is over: its sink is gone, and no other event came.
        assert!(rx.recv().await.is_none(), "{:?}: one final event", self.kind);
        (last, progress)
    }

    /// The text of a finished export.
    async fn export_text(&self, req: ExportRequest, name: &str) -> String {
        let target = self.target(name);
        let (last, _) = self.export(req, &target).await;
        match last {
            TransferEvent::Finished { bytes, .. } => {
                let text = std::fs::read_to_string(&target).unwrap();
                assert_eq!(bytes, text.len() as u64, "{:?}", self.kind);
                text
            }
            other => panic!("{:?}: {other:?}", self.kind),
        }
    }

    fn table(&self, name: &str, columns: &[&str]) -> ExportSource {
        ExportSource::Table {
            object: self.obj(name),
            columns: s(columns),
            filters: vec![],
            combine: FilterCombine::And,
            sort: None,
        }
    }
}

/// An event sink that keeps the events.
fn collector() -> (EventSink, mpsc::UnboundedReceiver<TransferEvent>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    (sink, rx)
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn notes(e: &TransferEvent) -> Vec<String> {
    match e {
        TransferEvent::Finished { notes, .. } => notes.clone(),
        other => panic!("not finished: {other:?}"),
    }
}

fn finished_rows(e: &TransferEvent) -> u64 {
    match e {
        TransferEvent::Finished { rows, .. } => *rows,
        other => panic!("not finished: {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------
// What is exported
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn export_table_csv_streams_all_rows() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_big().await;
        let target = fx.target("big.csv");
        let req = ExportRequest {
            source: fx.table("big", &[]),
            format: ExportFormat::Csv {
                delimiter: ',',
                header: true,
                null_text: String::new(),
                line_break: LineBreak::Crlf,
                bom: false,
            },
        };
        let (last, progress) = fx.export(req, &target).await;
        assert_eq!(finished_rows(&last), BIG_ROWS as u64, "{k:?}");
        // Every row past the SQL tab's cap, in the grid's order, once.
        let text = std::fs::read_to_string(&target).unwrap();
        let lines: Vec<&str> = text.split_terminator("\r\n").collect();
        assert_eq!(lines.len(), BIG_ROWS + 1, "{k:?}");
        assert_eq!(lines[0], "id,label", "{k:?}");
        for (i, line) in lines[1..].iter().enumerate() {
            assert_eq!(*line, format!("{0},row {0}", i + 1), "{k:?}");
        }
        assert!(text.ends_with("\r\n"), "{k:?}");
        // Only the finished file in the folder: no part file left.
        assert_eq!(names_in(fx.out.path()), vec!["big.csv"], "{k:?}");
        // Progress, if any, is monotonic and below the total.
        let mut last_rows = 0;
        for p in &progress {
            let TransferEvent::Progress { rows, total_bytes, .. } = p else { unreachable!() };
            assert!(*rows >= last_rows && *rows <= BIG_ROWS as u64, "{k:?}");
            assert_eq!(*total_bytes, None, "{k:?}");
            last_rows = *rows;
        }
    }
}

/// ClickHouse (#366): a table to CSV through the export job (its own connection, no
/// transaction), every row past the SQL tab's cap; a filtered, sorted page; a SQL file whose
/// `INSERT`s name the table as its `SHOW CREATE` does.
#[tokio::test]
async fn clickhouse_exports_a_table() {
    for url in clickhouse_urls() {
        let fx = server_fixture(&url, DriverKind::ClickHouse).await;
        fx.seed_big().await;
        let csv = ExportFormat::Csv {
            delimiter: ',',
            header: true,
            null_text: String::new(),
            line_break: LineBreak::Lf,
            bom: false,
        };
        let text = fx
            .export_text(
                ExportRequest {
                    source: fx.table("big", &[]),
                    format: csv.clone(),
                },
                "big.csv",
            )
            .await;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), BIG_ROWS + 1);
        assert_eq!(lines[0], "id,label");
        for (i, line) in lines[1..].iter().enumerate() {
            assert_eq!(*line, format!("{0},row {0}", i + 1));
        }
        assert_eq!(names_in(fx.out.path()), vec!["big.csv"]);

        let page = fx
            .export_text(
                ExportRequest {
                    source: ExportSource::Page {
                        request: PageRequest {
                            object: fx.obj("big"),
                            limit: 3,
                            offset: 1,
                            sort: Some(("id".into(), SortDir::Desc)),
                            filters: vec![Filter {
                                column: Some("id".into()),
                                op: FilterOp::Lt,
                                values: vec!["100".into()],
                            }],
                            combine: FilterCombine::And,
                        },
                        columns: s(&["label"]),
                    },
                    format: csv,
                },
                "page.csv",
            )
            .await;
        assert_eq!(page, "label\nrow 98\nrow 97\nrow 96\n");

        let sql = fx
            .export_text(
                ExportRequest {
                    source: fx.table("big", &[]),
                    format: ExportFormat::Sql {
                        table: None,
                        rows_per_statement: 1000,
                        drop_table: false,
                        create_table: false,
                    },
                },
                "big.sql",
            )
            .await;
        let target = fx.q("big");
        assert!(sql.contains(&format!("INSERT INTO {target} ")), "{:.300}", sql);
        assert_eq!(sql.matches("INSERT INTO").count(), BIG_ROWS.div_ceil(1000));
    }
}

#[tokio::test]
async fn export_respects_filters_sort_and_columns() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        // (qty > 4 OR name = 'pear'), by name descending, two columns in another order.
        let source = ExportSource::Table {
            object: fx.obj("items"),
            columns: s(&["name", "id"]),
            filters: vec![
                Filter {
                    column: Some("qty".into()),
                    op: FilterOp::Gt,
                    values: s(&["4"]),
                },
                Filter {
                    column: Some("name".into()),
                    op: FilterOp::Eq,
                    values: s(&["pear"]),
                },
            ],
            combine: FilterCombine::Or,
            sort: Some(("name".into(), SortDir::Desc)),
        };
        let text = fx
            .export_text(
                ExportRequest {
                    source: source.clone(),
                    format: csv_lf("NULL"),
                },
                "items.csv",
            )
            .await;
        // NULL sorts first descending on PostgreSQL, last elsewhere.
        let want = match fx.d() {
            Dialect::Postgres => "name,id\nNULL,3\npear,2\n\"fig, dried\",5\napple,1\n",
            _ => "name,id\npear,2\n\"fig, dried\",5\napple,1\nNULL,3\n",
        };
        assert_eq!(text, want, "{k:?}");
        // JSON: the same rows, the same order.
        let json = fx
            .export_text(
                ExportRequest {
                    source,
                    format: ExportFormat::Json {},
                },
                "items.json",
            )
            .await;
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        let ids: Vec<i64> = parsed
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_i64().unwrap())
            .collect();
        let want_ids = match fx.d() {
            Dialect::Postgres => vec![3, 2, 5, 1],
            _ => vec![2, 5, 1, 3],
        };
        assert_eq!(ids, want_ids, "{k:?}");
        assert!(
            json.starts_with("[\n  {\n    \"name\": "),
            "{k:?}: columns in the chosen order: {json}"
        );
        // An unknown column or a bad filter is refused before anything is written.
        let bad = ExportRequest {
            source: fx.table("items", &["id", "nope"]),
            format: ExportFormat::Json {},
        };
        let e = export::check(&fx.mgr, &fx.ws, &bad, false).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{k:?}");
        assert_eq!(names_in(fx.out.path()), vec!["items.csv", "items.json"], "{k:?}");
    }
}

#[tokio::test]
async fn export_page_matches_the_grid_page() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_big().await;
        let request = PageRequest {
            object: fx.obj("big"),
            limit: 300,
            offset: 600,
            sort: Some(("label".into(), SortDir::Desc)),
            filters: vec![Filter {
                column: Some("label".into()),
                op: FilterOp::Contains,
                values: s(&["7"]),
            }],
            combine: FilterCombine::And,
        };
        let page = fx.mgr.table_page(&fx.ws, &request).await.unwrap();
        assert_eq!(page.rows.len(), 300, "{k:?}");
        let names: Vec<String> = page.columns.iter().map(|c| c.name.clone()).collect();
        // The grid page through the same writer: the file must be exactly that.
        let encoder = CsvEncoder::new(CsvOptions::default());
        let mut want = encoder.header(&names);
        for row in &page.rows {
            encoder.write_row(&mut want, row).unwrap();
        }
        let text = fx
            .export_text(
                ExportRequest {
                    source: ExportSource::Page {
                        request,
                        columns: vec![],
                    },
                    format: ExportFormat::Csv {
                        delimiter: ',',
                        header: true,
                        null_text: String::new(),
                        line_break: LineBreak::Crlf,
                        bom: false,
                    },
                },
                "page.csv",
            )
            .await;
        assert_eq!(text, want, "{k:?}");
    }
}

#[tokio::test]
async fn export_rows_by_keys_reports_missing() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_big().await;
        // One key column: the rows found again by key, in key order; a deleted one counted.
        fx.seed_items().await;
        fx.run(&format!("DELETE FROM {} WHERE id = 4", fx.q("items"))).await;
        let key = |id: i64| RowKey(vec![("id".into(), CellValue::Int(id))]);
        let req = ExportRequest {
            source: ExportSource::Rows {
                object: fx.obj("items"),
                columns: s(&["id", "name"]),
                keys: vec![key(5), key(1), key(4), key(5)],
            },
            format: csv_lf("NULL"),
        };
        let target = fx.target("picked.csv");
        let (last, _) = fx.export(req, &target).await;
        assert_eq!(notes(&last), vec!["1 selected row no longer exists"], "{k:?}");
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "id,name\n1,apple\n5,\"fig, dried\"\n",
            "{k:?}"
        );

        // Twelve key columns, 1,000 rows selected: more values than one statement binds,
        // so several statements, all in the one snapshot. Rows deleted since are counted,
        // a row added since is not exported.
        let cols: Vec<String> = (1..=12).map(|i| format!("k{i}")).collect();
        let wide = fx.q("wide");
        let int = fx.pick("integer", "int", "INTEGER");
        fx.run(&format!(
            "CREATE TABLE {wide} ({}, v {}, PRIMARY KEY ({}))",
            cols.iter().map(|c| format!("{c} {int} NOT NULL")).collect::<Vec<_>>().join(", "),
            fx.pick("text", "varchar(20)", "TEXT"),
            cols.join(", ")
        ))
        .await;
        let zeros = ["0"; 11].join(", ");
        let concat = fx.pick("'v' || id", "CONCAT('v', id)", "'v' || id");
        fx.run(&format!(
            "INSERT INTO {wide} SELECT id, {zeros}, {concat} FROM {} WHERE id <= 1000",
            fx.q("big")
        ))
        .await;
        fx.run(&format!("DELETE FROM {wide} WHERE k1 IN (10, 500, 990)")).await;
        fx.run(&format!("INSERT INTO {wide} VALUES (5000, {zeros}, 'added')")).await;
        let keys: Vec<RowKey> = (1..=1000)
            .map(|i| {
                RowKey(
                    cols.iter()
                        .enumerate()
                        .map(|(c, name)| (name.clone(), CellValue::Int(if c == 0 { i } else { 0 })))
                        .collect(),
                )
            })
            .collect();
        let req = ExportRequest {
            source: ExportSource::Rows {
                object: fx.obj("wide"),
                columns: s(&["k1", "v"]),
                keys,
            },
            format: csv_lf(""),
        };
        let target = fx.target("wide.csv");
        let (last, _) = fx.export(req, &target).await;
        assert_eq!(finished_rows(&last), 997, "{k:?}");
        assert_eq!(notes(&last), vec!["3 selected rows no longer exist"], "{k:?}");
        let text = std::fs::read_to_string(&target).unwrap();
        let want: String = std::iter::once("k1,v\n".to_string())
            .chain(
                (1..=1000)
                    .filter(|i| ![10, 500, 990].contains(i))
                    .map(|i| format!("{i},v{i}\n")),
            )
            .collect();
        assert_eq!(text, want, "{k:?}");

        // A view, or more than 1,000 rows: refused before anything is written.
        let too_many = ExportRequest {
            source: ExportSource::Rows {
                object: fx.obj("big"),
                columns: vec![],
                keys: (1..=1001).map(key).collect(),
            },
            format: ExportFormat::Json {},
        };
        let e = export::check(&fx.mgr, &fx.ws, &too_many, false).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{k:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Values
// ---------------------------------------------------------------------------------------

/// The largest value the test can build on the server: 20 MiB, or less on a MySQL /
/// MariaDB server whose `max_allowed_packet` is smaller (MariaDB's default is 16 MiB: a
/// statement cannot build a bigger value there).
async fn whole_value_size(fx: &Fx) -> usize {
    const WANT: usize = 20 * 1024 * 1024;
    if !matches!(fx.kind, DriverKind::MySql | DriverKind::MariaDb) {
        return WANT;
    }
    let rs = fx.query("SELECT @@max_allowed_packet").await;
    let packet = match &rs.rows[0][0] {
        CellValue::Int(n) => *n as usize,
        CellValue::BigInt(s) | CellValue::Decimal(s) => s.parse().unwrap(),
        other => panic!("{other:?}"),
    };
    WANT.min(packet - 1024 * 1024) / 3 * 3
}

#[tokio::test]
async fn export_values_are_whole() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let n = whole_value_size(&fx).await;
        if fx.kind == DriverKind::MySql {
            assert!(n >= 20 * 1024 * 1024 - 2, "MySQL 8 has room for 20 MiB values");
        }
        let t = fx.q("vals");
        let (text_t, bytes_t) = match fx.d() {
            Dialect::Postgres => ("text", "bytea"),
            Dialect::MySql => ("LONGTEXT", "LONGBLOB"),
            _ => ("TEXT", "BLOB"),
        };
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, t {text_t}, b {bytes_t})"
        ))
        .await;
        // `aé` is three bytes: n bytes of text, and n bytes 00 FF 7F 00 FF 7F…
        let (big_text, big_bytes, empty_bytes) = match fx.d() {
            Dialect::Postgres => (
                format!("repeat('aé', {})", n / 3),
                format!("decode(repeat('00ff7f', {}), 'hex')", n / 3),
                "'\\x'::bytea".to_string(),
            ),
            Dialect::MySql => (
                format!("REPEAT('aé', {})", n / 3),
                format!("REPEAT(X'00FF7F', {})", n / 3),
                "X''".to_string(),
            ),
            _ => (
                format!(
                    "replace(replace(hex(zeroblob({})), '00', 'x'), 'x', 'aé')",
                    n / 3
                ),
                format!("unhex(replace(hex(zeroblob({})), '00', '00FF7F'))", n / 3),
                "X''".to_string(),
            ),
        };
        // One big value per row (a MySQL row stays under max_allowed_packet).
        fx.run(&format!("INSERT INTO {t} VALUES (1, {big_text}, NULL)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (2, NULL, {big_bytes})")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (3, '', {empty_bytes})")).await;
        let text = fx
            .export_text(
                ExportRequest {
                    source: fx.table("vals", &[]),
                    format: csv_lf("\\N"),
                },
                "vals.csv",
            )
            .await;
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        assert_eq!(lines.len(), 4, "{k:?}");
        assert_eq!(lines[0], "id,t,b", "{k:?}");
        // Whole: every character and every byte, past the grid's 16 MiB cell cap.
        assert!(lines[1] == format!("1,{},\\N", "aé".repeat(n / 3)), "{k:?}: text cut or changed");
        assert!(
            lines[2] == format!("2,\\N,0x{}", "00ff7f".repeat(n / 3)),
            "{k:?}: bytes cut or changed"
        );
        // NULL and empty told apart by the NULL text.
        assert_eq!(lines[3], "3,,0x", "{k:?}");
    }
}

/// `nums`: exact numbers, floats, texts a format must escape, NULL and empty.
async fn seed_nums(fx: &Fx) {
    let t = fx.q("nums");
    let (big, amount, float, text) = match fx.d() {
        Dialect::Postgres => ("bigint", "numeric(30,9)", "double precision", "text"),
        Dialect::MySql => ("bigint", "decimal(30,9)", "double", "text"),
        _ => ("INTEGER", "TEXT", "REAL", "TEXT"),
    };
    fx.run(&format!(
        "CREATE TABLE {t} (id int PRIMARY KEY, big {big}, amount {amount}, f {float}, s {text})"
    ))
    .await;
    // SQLite keeps the decimal as text (no exact numeric type).
    fx.run(&format!(
        "INSERT INTO {t} VALUES \
         (1, 9007199254740993, '12345678901234567890.123456789', 0.1, 'it''s \"quoted\"'), \
         (2, -9223372036854775807, '-0.000000001', 1e21, 'line\nbreak, comma'), \
         (3, NULL, NULL, NULL, NULL), \
         (4, 0, '0.000000000', -1.5, '')"
    ))
    .await;
}

#[tokio::test]
async fn export_json_is_the_copy_format() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        seed_nums(&fx).await;
        let page = fx
            .mgr
            .table_page(
                &fx.ws,
                &PageRequest {
                    object: fx.obj("nums"),
                    limit: 100,
                    offset: 0,
                    sort: None,
                    filters: vec![],
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap();
        let names: Vec<String> = page.columns.iter().map(|c| c.name.clone()).collect();
        let mut writer = JsonArrayWriter::new();
        let mut want = JsonArrayWriter::start();
        for row in &page.rows {
            writer.write_object(&mut want, &names, row).unwrap();
        }
        want.push_str(&writer.end());
        let json = fx
            .export_text(
                ExportRequest {
                    source: fx.table("nums", &[]),
                    format: ExportFormat::Json {},
                },
                "nums.json",
            )
            .await;
        assert_eq!(json, want, "{k:?}");
        // Exact numbers survive any JSON reader: big integers and decimals are strings.
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed[0]["big"], "9007199254740993", "{k:?}");
        assert_eq!(parsed[1]["big"], "-9223372036854775807", "{k:?}");
        assert_eq!(parsed[0]["amount"], "12345678901234567890.123456789", "{k:?}");
        assert_eq!(parsed[2]["s"], serde_json::Value::Null, "{k:?}");
        assert_eq!(parsed[3]["s"], "", "{k:?}");
    }
}

/// Replays an exported SQL file the way a client sends one: the whole text, several
/// statements in one go.
async fn replay(fx: &Fx, file: &str) {
    replay_in(fx, None, &[], file).await;
}

/// [`replay`] on a client whose current database is `database` (MySQL / MariaDB; the
/// test's schema when `None`), after running `setup` in its session; returns what `after`
/// reads in that session once the file ran (MySQL / MariaDB: `SELECT` of one row).
async fn replay_in(fx: &Fx, database: Option<&str>, setup: &[&str], file: &str) -> Vec<String> {
    match fx.kind {
        DriverKind::Postgres => {
            let p = fx.params.as_ref().unwrap();
            let mut cfg = tokio_postgres::Config::new();
            cfg.host(&p.host)
                .port(p.port)
                .user(&p.user)
                .password(p.password.clone().unwrap_or_default())
                .dbname(p.database.as_deref().unwrap_or("postgres"));
            let (client, conn) = cfg.connect(tokio_postgres::NoTls).await.unwrap();
            let task = tokio::spawn(conn);
            client
                .batch_execute(file)
                .await
                .unwrap_or_else(|e| panic!("{:?}: replay: {e}", fx.kind));
            drop(client);
            let _ = task.await;
            Vec::new()
        }
        DriverKind::MySql | DriverKind::MariaDb => {
            let p = fx.params.as_ref().unwrap();
            let opts = mysql_async::OptsBuilder::default()
                .ip_or_hostname(p.host.clone())
                .tcp_port(p.port)
                .user(Some(p.user.clone()))
                .pass(p.password.clone())
                .db_name(Some(database.unwrap_or(&fx.schema).to_string()))
                .prefer_socket(false);
            let mut conn = mysql_async::Conn::new(opts).await.unwrap();
            for sql in setup {
                conn.query_drop(*sql).await.unwrap();
            }
            conn.query_drop(file)
                .await
                .unwrap_or_else(|e| panic!("{:?}: replay: {e}", fx.kind));
            let session: Option<(String, String, String)> = conn
                .query_first(
                    "SELECT @@SESSION.time_zone, @@SESSION.character_set_client, @@SESSION.sql_mode",
                )
                .await
                .unwrap();
            conn.disconnect().await.unwrap();
            let (tz, charset, mode) = session.unwrap();
            vec![tz, charset, mode]
        }
        _ => {
            let c = rusqlite::Connection::open(fx.path.as_ref().unwrap()).unwrap();
            c.execute_batch(file)
                .unwrap_or_else(|e| panic!("{:?}: replay: {e}", fx.kind));
            Vec::new()
        }
    }
}

/// Every row of `name` as the grid reads it, as JSON text.
async fn rows_json(fx: &Fx, name: &str) -> String {
    fx.mgr.invalidate_table_info(&fx.ws, &fx.obj(name));
    let page = fx
        .mgr
        .table_page(
            &fx.ws,
            &PageRequest {
                object: fx.obj(name),
                limit: 1000,
                offset: 0,
                sort: None,
                filters: vec![],
                combine: FilterCombine::And,
            },
        )
        .await
        .unwrap();
    let names: Vec<String> = page.columns.iter().map(|c| c.name.clone()).collect();
    let mut writer = JsonArrayWriter::new();
    let mut out = JsonArrayWriter::start();
    for row in &page.rows {
        writer.write_object(&mut out, &names, row).unwrap();
    }
    out.push_str(&writer.end());
    out
}

#[tokio::test]
async fn export_sql_round_trips() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        seed_nums(&fx).await;
        let bytes_t = fx.pick("bytea", "varbinary(16)", "BLOB");
        fx.run(&format!("ALTER TABLE {} ADD COLUMN b {bytes_t}", fx.q("nums"))).await;
        let bytes = fx.pick("'\\x00ff5c27'::bytea", "X'00FF5C27'", "X'00FF5C27'");
        fx.run(&format!("UPDATE {} SET b = {bytes} WHERE id = 1", fx.q("nums"))).await;
        let before = rows_json(&fx, "nums").await;
        let sql = fx
            .export_text(
                ExportRequest {
                    source: fx.table("nums", &[]),
                    format: ExportFormat::Sql {
                        table: None,
                        rows_per_statement: 3,
                        drop_table: true,
                        create_table: true,
                    },
                },
                "nums.sql",
            )
            .await;
        assert!(sql.contains("DROP TABLE IF EXISTS "), "{k:?}");
        if matches!(fx.kind, DriverKind::MySql | DriverKind::MariaDb) {
            // The session's sql_mode is given back at the end of a complete file.
            assert!(sql.ends_with(MYSQL_FOOTER), "{k:?}: {sql}");
        }
        // The file drops the table, creates it again and fills it: the same rows.
        replay(&fx, &sql).await;
        assert_eq!(rows_json(&fx, "nums").await, before, "{k:?}");
        // No connection is left inside a transaction by the job.
        if fx.kind == DriverKind::Postgres {
            let rs = fx
                .query(&format!(
                    "SELECT count(*) FROM pg_stat_activity WHERE query LIKE '%{}%' \
                     AND state LIKE 'idle in transaction%' AND pid <> pg_backend_pid()",
                    fx.schema
                ))
                .await;
            assert_eq!(rs.rows[0][0], CellValue::Int(0), "{k:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------
// Snapshot, back-pressure, cancel
// ---------------------------------------------------------------------------------------

/// A sink that blocks the job's task at its first progress event, until released: the
/// stream behind it stalls as on a stuck disk. Released by `release`, or when the test
/// drops it (a failed test unwinds), never by a time limit (#587). It blocks through
/// `block_in_place`: the `stalled` signal it sends just before wakes the test into this
/// worker's LIFO slot, which no other worker may steal, so a plain blocking wait could
/// starve the test until the wait ended.
struct Stall {
    sink: EventSink,
    events: mpsc::UnboundedReceiver<TransferEvent>,
    stalled: mpsc::UnboundedReceiver<()>,
    release: std::sync::mpsc::Sender<()>,
}

fn stall() -> Stall {
    let (events_tx, events) = mpsc::unbounded_channel();
    let (stalled_tx, stalled) = mpsc::unbounded_channel();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(Some(release_rx));
    let sink: EventSink = Arc::new(move |e| {
        let first_progress = matches!(e, TransferEvent::Progress { .. });
        let _ = events_tx.send(e);
        if first_progress && let Some(rx) = release_rx.lock().unwrap().take() {
            let _ = stalled_tx.send(());
            let _ = tokio::task::block_in_place(|| rx.recv());
        }
    });
    Stall {
        sink,
        events,
        stalled,
        release,
    }
}

/// `endless`: a view of 3.6 billion rows (`big` joined with itself), read as it is produced.
async fn seed_endless(fx: &Fx) {
    fx.seed_big().await;
    let big = fx.q("big");
    fx.run(&format!(
        "CREATE VIEW {} AS SELECT a.id AS a, b.id AS b FROM {big} a CROSS JOIN {big} b",
        fx.q("endless")
    ))
    .await;
}

/// The server's id of the job's connection, found by the text of its query.
async fn job_backend(fx: &Fx) -> CellValue {
    let sql = match fx.kind {
        DriverKind::Postgres => format!(
            "SELECT pid FROM pg_stat_activity WHERE query LIKE '%{}%endless%' \
             AND pid <> pg_backend_pid()",
            fx.schema
        ),
        _ => format!(
            "SELECT ID FROM information_schema.PROCESSLIST WHERE INFO LIKE '%{}%endless%' \
             AND ID <> CONNECTION_ID()",
            fx.schema
        ),
    };
    let rs = fx.query(&sql).await;
    assert_eq!(rs.rows.len(), 1, "{:?}: the job's connection: {:?}", fx.kind, rs.rows);
    rs.rows[0][0].clone()
}

/// Waits until the server has no connection with id `id` any more.
async fn assert_closed(fx: &Fx, id: &CellValue) {
    let id = match id {
        CellValue::Int(n) => *n,
        CellValue::BigInt(s) => s.parse().unwrap(),
        other => panic!("{other:?}"),
    };
    let sql = match fx.kind {
        DriverKind::Postgres => format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {id}"),
        _ => format!("SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = {id}"),
    };
    let gone = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if fx.query(&sql).await.rows[0][0] == CellValue::Int(0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await;
    assert!(gone.is_ok(), "{:?}: the job's connection is still open", fx.kind);
}

/// SQLite: whether another connection can take the database for writing at once.
fn sqlite_writable(path: &Path) -> bool {
    let c = rusqlite::Connection::open(path).unwrap();
    c.busy_timeout(Duration::ZERO).unwrap();
    c.execute_batch("BEGIN EXCLUSIVE; COMMIT;").is_ok()
}

/// The export of a view too big to finish, stalled by its sink: the read waits on the
/// server (nothing is buffered), inside the job's read-only snapshot, on its own
/// connection (the grid still answers). Cancelled: no file at the chosen name (the one
/// already there is kept), no part file, the transaction ended and the connection closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn export_cancel_leaves_no_file() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        seed_endless(&fx).await;
        let target = fx.target("endless.csv");
        std::fs::write(&target, "an earlier export").unwrap();
        let mut stall = stall();
        let start = fx
            .start(
                ExportRequest {
                    source: fx.table("endless", &[]),
                    format: csv_lf(""),
                },
                &target,
                stall.sink.clone(),
            )
            .await
            .unwrap();
        assert_eq!(start.file_name, "endless.csv", "{k:?}");
        tokio::time::timeout(WAIT, stall.stalled.recv())
            .await
            .unwrap_or_else(|_| panic!("{k:?}: no progress"));

        // Stalled: the part file next to the old file, which is untouched.
        let files = names_in(fx.out.path());
        assert_eq!(files.len(), 2, "{k:?}: {files:?}");
        assert!(files.iter().any(|f| f.starts_with(".endless.csv.") && f.ends_with(".tablemax-part")));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "an earlier export");
        let backend = match fx.kind {
            DriverKind::Sqlite => None,
            _ => Some(job_backend(&fx).await),
        };
        match fx.kind {
            DriverKind::Postgres => {
                // Still running its SELECT (waiting for us to read), inside a transaction
                // that began before it, with no transaction id (it wrote nothing).
                let rs = fx
                    .query(&format!(
                        "SELECT state, backend_xid IS NULL, xact_start < query_start \
                         FROM pg_stat_activity WHERE pid = {}",
                        match backend.as_ref().unwrap() {
                            CellValue::Int(n) => *n,
                            other => panic!("{other:?}"),
                        }
                    ))
                    .await;
                assert_eq!(
                    rs.rows[0],
                    vec![
                        CellValue::Text("active".into()),
                        CellValue::Bool(true),
                        CellValue::Bool(true)
                    ],
                    "{k:?}"
                );
            }
            DriverKind::MySql | DriverKind::MariaDb => {
                let id = match backend.as_ref().unwrap() {
                    CellValue::Int(n) => *n,
                    other => panic!("{other:?}"),
                };
                let rs = fx
                    .query(&format!(
                        "SELECT trx_isolation_level, trx_is_read_only \
                         FROM information_schema.INNODB_TRX WHERE trx_mysql_thread_id = {id}"
                    ))
                    .await;
                assert_eq!(
                    rs.rows,
                    vec![vec![
                        CellValue::Text("REPEATABLE READ".into()),
                        CellValue::Int(1)
                    ]],
                    "{k:?}: a read-only snapshot"
                );
            }
            _ => {
                // The snapshot holds the database's read lock until it ends.
                assert!(!sqlite_writable(fx.path.as_ref().unwrap()), "{k:?}");
            }
        }
        // The browse connection is free: the grid still answers.
        let page = tokio::time::timeout(
            Duration::from_secs(15),
            fx.mgr.table_page(
                &fx.ws,
                &PageRequest {
                    object: fx.obj("big"),
                    limit: 5,
                    offset: 0,
                    sort: None,
                    filters: vec![],
                    combine: FilterCombine::And,
                },
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{k:?}: the grid waited for the export"))
        .unwrap();
        assert_eq!(page.rows.len(), 5, "{k:?}");

        stall.release.send(()).unwrap();
        tokio::time::timeout(WAIT, fx.mgr.transfers().cancel(&start.job_id))
            .await
            .unwrap()
            .unwrap();
        let last = tokio::time::timeout(WAIT, async {
            loop {
                let e = stall.events.recv().await.expect("a final event");
                if !matches!(e, TransferEvent::Progress { .. }) {
                    return e;
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(last, TransferEvent::Cancelled { .. }), "{k:?}: {last:?}");
        assert_eq!(names_in(fx.out.path()), vec!["endless.csv"], "{k:?}: no part file left");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "an earlier export");
        match &backend {
            Some(id) => assert_closed(&fx, id).await,
            None => assert!(sqlite_writable(fx.path.as_ref().unwrap()), "{k:?}"),
        }
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
    }
}

/// Closing the workspace cancels its running export first: `cancelled`, no file.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_the_workspace_cancels_its_export() {
    let fx = sqlite_fixture().await;
    seed_endless(&fx).await;
    let target = fx.target("endless.json");
    let mut stall = stall();
    fx.start(
        ExportRequest {
            source: fx.table("endless", &[]),
            format: ExportFormat::Json {},
        },
        &target,
        stall.sink.clone(),
    )
    .await
    .unwrap();
    tokio::time::timeout(WAIT, stall.stalled.recv()).await.unwrap();
    let closing = {
        let (mgr, ws) = (fx.mgr.clone(), fx.ws.clone());
        tokio::spawn(async move { mgr.close_workspace(&ws).await })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    stall.release.send(()).unwrap();
    tokio::time::timeout(WAIT, closing).await.unwrap().unwrap().unwrap();
    let last = loop {
        let e = stall.events.recv().await.expect("a final event");
        if !matches!(e, TransferEvent::Progress { .. }) {
            break e;
        }
    };
    assert!(matches!(last, TransferEvent::Cancelled { .. }), "{last:?}");
    assert!(names_in(fx.out.path()).is_empty());
    assert!(sqlite_writable(fx.path.as_ref().unwrap()));
}

// ---------------------------------------------------------------------------------------
// Refusals and errors
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn export_is_refused_before_anything_is_written() {
    let fx = sqlite_fixture().await;
    fx.seed_items().await;
    let req = || ExportRequest {
        source: fx.table("items", &[]),
        format: ExportFormat::Json {},
    };
    // The job limit of the workspace.
    let held: Vec<_> = (0..MAX_JOBS_PER_WORKSPACE)
        .map(|_| fx.mgr.transfers().begin(&fx.ws, JobKind::Export).unwrap())
        .collect();
    let e = export::check(&fx.mgr, &fx.ws, &req(), false).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TOO_MANY_JOBS));
    drop(held);
    export::check(&fx.mgr, &fx.ws, &req(), false).await.unwrap();
    // An unknown table, a bad delimiter, a repeated INSERT column.
    let e = export::check(
        &fx.mgr,
        &fx.ws,
        &ExportRequest {
            source: fx.table("nope", &[]),
            format: ExportFormat::Json {},
        },
        false,
    )
    .await
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    for format in [
        ExportFormat::Csv {
            delimiter: '"',
            header: true,
            null_text: String::new(),
            line_break: LineBreak::Crlf,
            bom: false,
        },
        ExportFormat::Sql {
            table: None,
            rows_per_statement: 0,
            drop_table: false,
            create_table: false,
        },
    ] {
        let e = export::check(
            &fx.mgr,
            &fx.ws,
            &ExportRequest {
                source: fx.table("items", &[]),
                format,
            },
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }
    assert!(names_in(fx.out.path()).is_empty());
    // An unknown workspace.
    let e = export::check(&fx.mgr, "nope", &req(), false).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

/// A folder the export cannot write to: a clear `Io` error when it starts, and nothing
/// created. (Skipped when the tests run as root, who can write anywhere.)
#[cfg(unix)]
#[tokio::test]
async fn export_to_a_folder_it_cannot_write_fails_cleanly() {
    use std::os::unix::fs::PermissionsExt;
    let fx = sqlite_fixture().await;
    fx.seed_items().await;
    let dir = fx.out.path().join("locked");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    if std::fs::write(dir.join("probe"), "x").is_ok() {
        eprintln!("skipped: running as a user who can write to a read-only folder");
        return;
    }
    let (sink, _rx) = collector();
    let e = fx
        .start(
            ExportRequest {
                source: fx.table("items", &[]),
                format: ExportFormat::Json {},
            },
            &dir.join("items.json"),
            sink,
        )
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Io, "{}", e.message);
    assert!(e.message.contains("could not create the file"), "{}", e.message);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(names_in(&dir).is_empty());
    assert_eq!(fx.mgr.transfers().running(&fx.ws), 0);
}

// ---------------------------------------------------------------------------------------
// Review of #533: keys, table names, time zones, generated columns, views, database switch
// ---------------------------------------------------------------------------------------

/// 1,000 selected rows of a two-column key: within SQLite's expression depth (the keys of
/// one statement are bounded), on every engine.
#[tokio::test]
async fn export_rows_by_a_two_column_key() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_big().await;
        let pair = fx.q("pair");
        let int = fx.pick("integer", "int", "INTEGER");
        fx.run(&format!(
            "CREATE TABLE {pair} (a {int} NOT NULL, b {int} NOT NULL, v {}, PRIMARY KEY (a, b))",
            fx.pick("text", "varchar(20)", "TEXT")
        ))
        .await;
        let concat = fx.pick("'v' || id", "CONCAT('v', id)", "'v' || id");
        fx.run(&format!(
            "INSERT INTO {pair} SELECT id, id % 7, {concat} FROM {} WHERE id <= 1000",
            fx.q("big")
        ))
        .await;
        let keys: Vec<RowKey> = (1..=1000)
            .map(|i: i64| {
                RowKey(vec![
                    ("a".into(), CellValue::Int(i)),
                    ("b".into(), CellValue::Int(i % 7)),
                ])
            })
            .collect();
        let target = fx.target("pair.csv");
        let (last, _) = fx
            .export(
                ExportRequest {
                    source: ExportSource::Rows {
                        object: fx.obj("pair"),
                        columns: s(&["a", "v"]),
                        keys,
                    },
                    format: csv_lf(""),
                },
                &target,
            )
            .await;
        assert_eq!(finished_rows(&last), 1000, "{k:?}: {last:?}");
        assert!(notes(&last).is_empty(), "{k:?}");
        let want: String = std::iter::once("a,v\n".to_string())
            .chain((1..=1000).map(|i| format!("{i},v{i}\n")))
            .collect();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), want, "{k:?}");
    }
}

/// A key whose loaded value can find another row (MySQL / MariaDB FLOAT shown rounded) is
/// refused before anything is written, instead of exporting the wrong row.
#[tokio::test]
async fn selected_rows_by_a_loose_key_are_refused() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let (create, rows, loaded) = match fx.kind {
            DriverKind::MySql | DriverKind::MariaDb => (
                "(k FLOAT PRIMARY KEY, v varchar(5))",
                "(123456.789, 'a'), (123457, 'b')",
                // What the grid shows (and loads) for row 'a'.
                CellValue::Float(123457.0),
            ),
            _ => continue,
        };
        let t = fx.q("loose");
        fx.run(&format!("CREATE TABLE {t} {create}")).await;
        fx.run(&format!("INSERT INTO {t} VALUES {rows}")).await;
        let req = ExportRequest {
            source: ExportSource::Rows {
                object: fx.obj("loose"),
                columns: vec![],
                keys: vec![RowKey(vec![("k".into(), loaded)])],
            },
            format: csv_lf(""),
        };
        let e = export::check(&fx.mgr, &fx.ws, &req, false).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, tablemax_lib::driver::query::UNRELIABLE_KEY),
            "{k:?}"
        );
        // The whole table (or a filter) still exports.
        let text = fx
            .export_text(
                ExportRequest {
                    source: fx.table("loose", &["v"]),
                    format: csv_lf(""),
                },
                "loose.csv",
            )
            .await;
        assert_eq!(text, "v\na\nb\n", "{k:?}");
    }
}

/// SQLite keys compared by storage class (#529): a STRICT table's `ANY` key and a key
/// without type affinity can hold both the integer 42 and the text '42'; exporting the
/// selected integer row exports that row, never the text one (one-column `IN` list and
/// two-column key alike).
#[tokio::test]
async fn selected_rows_by_an_untyped_or_any_key_export_exactly_their_row() {
    let fx = sqlite_fixture().await;
    for (name, create) in [
        ("strict_any", "(k ANY PRIMARY KEY, v TEXT) STRICT"),
        ("untyped", "(k PRIMARY KEY, v TEXT)"),
        (
            "pair_any",
            "(k ANY, j INTEGER, v TEXT, PRIMARY KEY (k, j)) STRICT",
        ),
    ] {
        let t = fx.q(name);
        fx.run(&format!("CREATE TABLE {t} {create}")).await;
        let pair = name == "pair_any";
        let rows = if pair {
            "(42, 1, 'int'), ('42', 1, 'text'), (1.5, 1, 'real'), ('1.5', 1, 'text real')"
        } else {
            "(42, 'int'), ('42', 'text'), (1.5, 'real'), ('1.5', 'text real')"
        };
        fx.run(&format!("INSERT INTO {t} VALUES {rows}")).await;
        let key = |v: CellValue| {
            let mut k = vec![("k".to_string(), v)];
            if pair {
                k.push(("j".into(), CellValue::Int(1)));
            }
            RowKey(k)
        };
        for (loaded, want) in [
            (CellValue::Int(42), "int"),
            (CellValue::Text("42".into()), "text"),
            (CellValue::Float(1.5), "real"),
            (CellValue::Text("1.5".into()), "text real"),
        ] {
            let target = fx.target(&format!("{name}-{want}.csv"));
            let (last, _) = fx
                .export(
                    ExportRequest {
                        source: ExportSource::Rows {
                            object: fx.obj(name),
                            columns: s(&["v"]),
                            keys: vec![key(loaded.clone())],
                        },
                        format: csv_lf(""),
                    },
                    &target,
                )
                .await;
            assert_eq!(finished_rows(&last), 1, "{name} {loaded:?}: {last:?}");
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                format!("v\n{want}\n"),
                "{name} {loaded:?}"
            );
        }
    }
}

/// DROP TABLE, CREATE TABLE and INSERT name the same table: replayed by a client whose
/// current database is another one, a MySQL / MariaDB file never touches the source table
/// (as mysqldump's). PostgreSQL files name the schema everywhere (its DDL does); SQLite
/// files name the table bare everywhere (its DDL does).
#[tokio::test]
async fn sql_file_names_one_table_everywhere() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        let sql = fx
            .export_text(
                ExportRequest {
                    source: fx.table("items", &[]),
                    format: ExportFormat::Sql {
                        table: None,
                        rows_per_statement: 2,
                        drop_table: true,
                        create_table: true,
                    },
                },
                "items.sql",
            )
            .await;
        match fx.kind {
            DriverKind::Postgres => {
                let q = fx.q("items");
                assert!(sql.contains(&format!("DROP TABLE IF EXISTS {q};")), "{k:?}");
                assert!(sql.contains(&format!("INSERT INTO {q} (")), "{k:?}");
            }
            DriverKind::Sqlite => {
                assert!(sql.contains("DROP TABLE IF EXISTS \"items\";"), "{k:?}: {sql}");
                assert!(sql.contains("INSERT INTO \"items\" ("), "{k:?}");
                assert!(!sql.contains("\"main\"."), "{k:?}");
            }
            _ => {
                assert!(sql.contains("DROP TABLE IF EXISTS `items`;"), "{k:?}: {sql}");
                assert!(sql.contains("INSERT INTO `items` ("), "{k:?}");
                assert!(!sql.contains(&format!("`{}`.", fx.schema)), "{k:?}");
                // Replayed in another database of the same server.
                let other = format!("{}_b", fx.schema);
                fx.run(&format!("CREATE DATABASE `{other}` CHARACTER SET utf8mb4")).await;
                let _drop_other = Cleanup {
                    params: fx.params.clone().unwrap(),
                    sql: format!("DROP DATABASE IF EXISTS `{other}`"),
                };
                replay_in(&fx, Some(other.as_str()), &[], &sql).await;
                let count = |db: &str| format!("SELECT COUNT(*) FROM `{db}`.`items`");
                assert_eq!(fx.query(&count(&fx.schema)).await.rows[0][0], CellValue::Int(6), "{k:?}: the source table");
                assert_eq!(fx.query(&count(&other)).await.rows[0][0], CellValue::Int(6), "{k:?}: the copy");
            }
        }
    }
}

/// The server's global time zone for new sessions, set back when dropped (also when an
/// assertion fails).
struct GlobalZone {
    params: ConnectParams,
    previous: String,
}

impl Drop for GlobalZone {
    fn drop(&mut self) {
        let (params, sql) = (
            self.params.clone(),
            format!("SET GLOBAL time_zone = '{}'", self.previous),
        );
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_mysql(&params).await {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// A plain client session on the test's database, in the server's (global) time zone.
async fn mysql_client(fx: &Fx) -> mysql_async::Conn {
    let p = fx.params.as_ref().unwrap();
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname(p.host.clone())
        .tcp_port(p.port)
        .user(Some(p.user.clone()))
        .pass(p.password.clone())
        .db_name(Some(fx.schema.clone()))
        .prefer_socket(false);
    mysql_async::Conn::new(opts).await.unwrap()
}

/// MySQL / MariaDB `TIMESTAMP` values on a server whose time zone is not UTC: a SQL file
/// writes them in UTC (and says so), while the rows it exports are the ones the grid shows
/// (keys and filters compare in the server's zone, as the grid does). Replayed in a session
/// with another time zone they are the same instants, and the session gets its time zone,
/// client character set and sql_mode back at the end of the file. Under `+02:00`,
/// `Europe/Paris` (when the server has its time zone tables; with a DST-ambiguous hour)
/// and `SYSTEM`.
#[tokio::test]
async fn mysql_timestamps_replay_in_any_time_zone() {
    for fx in all_fixtures().await {
        if !matches!(fx.kind, DriverKind::MySql | DriverKind::MariaDb) {
            continue;
        }
        let k = fx.kind;
        let mut admin = mysql_client(&fx).await;
        let previous: Option<String> = admin.query_first("SELECT @@GLOBAL.time_zone").await.unwrap();
        let _restore = GlobalZone {
            params: fx.params.clone().unwrap(),
            previous: previous.unwrap(),
        };
        let paris: Option<Option<String>> = admin
            .query_first("SELECT CONVERT_TZ('2025-01-01 00:00:00', 'Europe/Paris', '+00:00')")
            .await
            .unwrap();
        let mut zones = vec!["+02:00", "SYSTEM"];
        if paris.flatten().is_some() {
            zones.insert(1, "Europe/Paris");
        } else {
            eprintln!("{k:?}: no time zone tables, Europe/Paris skipped");
        }
        for zone in zones {
            let what = format!("{k:?} at {zone}");
            admin
                .query_drop(format!("SET GLOBAL time_zone = '{zone}'"))
                .await
                .unwrap();
            // Rows written as UTC instants, whatever the zone.
            let mut setup = mysql_client(&fx).await;
            for sql in [
                "SET SESSION time_zone = '+00:00', SESSION sql_mode = ''",
                "DROP TABLE IF EXISTS tzk, tzv",
                "CREATE TABLE tzk (k TIMESTAMP(6) NOT NULL PRIMARY KEY, v varchar(5))",
                "INSERT INTO tzk VALUES ('2025-06-01 12:00:00.123456', 'a'), ('2025-06-01 14:00:00', 'b')",
                "CREATE TABLE tzv (id int PRIMARY KEY, ts TIMESTAMP(3) NULL)",
                "INSERT INTO tzv VALUES (1, '2025-06-01 12:00:00.123'), (2, '2025-10-26 00:30:00'), \
                 (3, '2025-10-26 01:30:00'), (4, NULL), (5, '0000-00-00 00:00:00')",
            ] {
                setup.query_drop(sql).await.unwrap();
            }
            setup.disconnect().await.unwrap();
            fx.mgr.invalidate_table_info(&fx.ws, &fx.obj("tzk"));
            fx.mgr.invalidate_table_info(&fx.ws, &fx.obj("tzv"));
            // Row a's key as the grid loads it: in the server's zone.
            let mut grid = mysql_client(&fx).await;
            let shown: Option<String> = grid
                .query_first("SELECT CAST(k AS CHAR) FROM tzk WHERE v = 'a'")
                .await
                .unwrap();
            grid.disconnect().await.unwrap();
            let shown = shown.unwrap();
            let rows_only = || ExportFormat::Sql {
                table: None,
                rows_per_statement: 1,
                drop_table: false,
                create_table: false,
            };
            // Selected rows: the row the user selected, its instant in UTC.
            let picked = fx
                .export_text(
                    ExportRequest {
                        source: ExportSource::Rows {
                            object: fx.obj("tzk"),
                            columns: vec![],
                            keys: vec![RowKey(vec![("k".into(), CellValue::Temporal(shown.clone()))])],
                        },
                        format: rows_only(),
                    },
                    "tzk-rows.sql",
                )
                .await;
            assert!(
                picked.contains("('2025-06-01 12:00:00.123456', 'a');") && !picked.contains("'b'"),
                "{what}: {picked}"
            );
            // A filter on the column: the same rows in a SQL file as in a CSV file.
            let filtered = |format: ExportFormat| ExportRequest {
                source: ExportSource::Table {
                    object: fx.obj("tzk"),
                    columns: s(&["v"]),
                    filters: vec![Filter {
                        column: Some("k".into()),
                        op: FilterOp::Eq,
                        values: vec![shown.clone()],
                    }],
                    combine: FilterCombine::And,
                    sort: None,
                },
                format,
            };
            let csv = fx.export_text(filtered(csv_lf("")), "tzk-filter.csv").await;
            assert_eq!(csv, "v\na\n", "{what}");
            let sql = fx.export_text(filtered(rows_only()), "tzk-filter.sql").await;
            assert!(sql.contains("('a');") && !sql.contains("'b'"), "{what}: {sql}");
            // Values: UTC clock time with the column's digits, the two instants of a
            // DST-ambiguous hour apart, NULL and the zero date as they are.
            let values = fx
                .export_text(
                    ExportRequest {
                        source: fx.table("tzv", &[]),
                        format: rows_only(),
                    },
                    "tzv-values.sql",
                )
                .await;
            for literal in [
                "(1, '2025-06-01 12:00:00.123')",
                "(2, '2025-10-26 00:30:00.000')",
                "(3, '2025-10-26 01:30:00.000')",
                "(4, NULL)",
                "(5, '0000-00-00 00:00:00.000')",
            ] {
                assert!(values.contains(literal), "{what}: {literal} in {values}");
            }
            // Replayed in another zone: the same instants; the session gets its settings back.
            fx.run(&format!("DELETE FROM {} WHERE id = 5", fx.q("tzv"))).await;
            let instants = format!("SELECT id, UNIX_TIMESTAMP(ts) FROM {} ORDER BY id", fx.q("tzv"));
            let before = fx.query(&instants).await.rows;
            let file = fx
                .export_text(
                    ExportRequest {
                        source: fx.table("tzv", &[]),
                        format: ExportFormat::Sql {
                            table: None,
                            rows_per_statement: 2,
                            drop_table: true,
                            create_table: true,
                        },
                    },
                    "tzv.sql",
                )
                .await;
            let session = replay_in(
                &fx,
                None,
                &[
                    "SET time_zone = '+05:00'",
                    "SET NAMES latin1",
                    "SET SESSION sql_mode = CONCAT(@@SESSION.sql_mode, ',NO_BACKSLASH_ESCAPES')",
                ],
                &file,
            )
            .await;
            assert_eq!(fx.query(&instants).await.rows, before, "{what}: the same instants");
            assert_eq!(session[0], "+05:00", "{what}: time zone given back");
            assert_eq!(session[1], "latin1", "{what}: client character set given back");
            assert!(session[2].contains("NO_BACKSLASH_ESCAPES"), "{what}: sql_mode given back");
            for name in ["tzk-rows.sql", "tzk-filter.csv", "tzk-filter.sql", "tzv-values.sql", "tzv.sql"] {
                let _ = std::fs::remove_file(fx.target(name));
            }
        }
        admin.disconnect().await.unwrap();
    }
}

/// Generated columns are left out of the INSERTs, identity values are kept (PostgreSQL:
/// `OVERRIDING SYSTEM VALUE`), and the table the file creates goes on numbering after them.
#[tokio::test]
async fn generated_and_identity_columns_replay() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("gen");
        let create = match fx.kind {
            DriverKind::Postgres => format!(
                "CREATE TABLE {t} (id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, a int, \
                 g int GENERATED ALWAYS AS (a * 2) STORED)"
            ),
            DriverKind::MySql | DriverKind::MariaDb => format!(
                "CREATE TABLE {t} (id int AUTO_INCREMENT PRIMARY KEY, a int, \
                 g int AS (a * 2) STORED, v int AS (a + 1) VIRTUAL)"
            ),
            _ => format!(
                "CREATE TABLE {t} (id INTEGER PRIMARY KEY, a INT, \
                 g INT GENERATED ALWAYS AS (a * 2) STORED, v INT AS (a + 1) VIRTUAL)"
            ),
        };
        fx.run(&create).await;
        fx.run(&format!("INSERT INTO {t} (a) VALUES (10), (20)")).await;
        fx.run(&format!("DELETE FROM {t} WHERE a = 10")).await;
        fx.run(&format!("INSERT INTO {t} (a) VALUES (30)")).await;
        let before = rows_json(&fx, "gen").await;
        let sql = fx
            .export_text(
                ExportRequest {
                    source: fx.table("gen", &[]),
                    format: ExportFormat::Sql {
                        table: None,
                        rows_per_statement: 5,
                        drop_table: true,
                        create_table: true,
                    },
                },
                "gen.sql",
            )
            .await;
        let insert = sql.lines().find(|l| l.starts_with("INSERT INTO")).unwrap();
        assert!(!insert.contains(&tablemax_lib::driver::sql::quote_ident(fx.d(), "g")), "{k:?}: {insert}");
        replay(&fx, &sql).await;
        assert_eq!(rows_json(&fx, "gen").await, before, "{k:?}: the same rows, ids kept");
        // The next generated id follows the rows the file brought back.
        fx.run(&format!("INSERT INTO {t} (a) VALUES (40)")).await;
        let rs = fx.query(&format!("SELECT id FROM {t} WHERE a = 40")).await;
        let id = match &rs.rows[0][0] {
            CellValue::Int(n) => *n,
            other => panic!("{other:?}"),
        };
        assert!(id > 3, "{k:?}: the new row got id {id}, which a replayed row may hold");
        if fx.kind == DriverKind::Postgres {
            // Ids of 0 and below, under an ascending identity: the sequence stays within its
            // bounds and the replay goes through.
            let neg = fx.q("gen_neg");
            fx.run(&format!(
                "CREATE TABLE {neg} (id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, a int)"
            ))
            .await;
            fx.run(&format!("INSERT INTO {neg} VALUES (0, 1), (-5, 2)")).await;
            let before = rows_json(&fx, "gen_neg").await;
            let sql = fx
                .export_text(
                    ExportRequest {
                        source: fx.table("gen_neg", &[]),
                        format: ExportFormat::Sql {
                            table: None,
                            rows_per_statement: 1,
                            drop_table: true,
                            create_table: true,
                        },
                    },
                    "gen_neg.sql",
                )
                .await;
            replay(&fx, &sql).await;
            assert_eq!(rows_json(&fx, "gen_neg").await, before, "{k:?}");
            fx.run(&format!("INSERT INTO {neg} (a) VALUES (3)")).await;
        }
    }
}

/// What a SQL file could not replay faithfully is refused before anything is written: DROP
/// or CREATE of a view (its INSERTs would write into the base tables), a view's INSERTs
/// with no table named, CREATE TABLE of a PostgreSQL table whose column takes a sequence.
#[tokio::test]
async fn sql_structure_of_views_and_sequences_is_refused() {
    use tablemax_lib::transfer::export::{SEQUENCE_DDL, VIEW_STRUCTURE, VIEW_TARGET};
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        fx.run(&format!(
            "CREATE VIEW {} AS SELECT id, name FROM {} WHERE id > 1",
            fx.q("v_items"),
            fx.q("items")
        ))
        .await;
        let sql = |table: Option<ObjectRef>, drop: bool, create: bool| ExportFormat::Sql {
            table,
            rows_per_statement: 1,
            drop_table: drop,
            create_table: create,
        };
        assert_eq!(refusal(&fx, sql(None, true, true), "v_items").await, VIEW_STRUCTURE, "{k:?}");
        assert_eq!(refusal(&fx, sql(None, false, false), "v_items").await, VIEW_TARGET, "{k:?}");
        let copy = ObjectRef {
            schema: None,
            name: "items_copy".into(),
        };
        for format in [sql(Some(copy), false, false), csv_lf(""), ExportFormat::Json {}] {
            let req = ExportRequest {
                source: fx.table("v_items", &[]),
                format,
            };
            export::check(&fx.mgr, &fx.ws, &req, false)
                .await
                .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        }
        if fx.kind == DriverKind::Postgres {
            fx.run(&format!("CREATE TABLE {} (id serial PRIMARY KEY, a int)", fx.q("ser"))).await;
            assert_eq!(refusal(&fx, sql(None, true, true), "ser").await, SEQUENCE_DDL, "{k:?}");
            let req = ExportRequest {
                source: fx.table("ser", &[]),
                format: sql(None, false, false),
            };
            export::check(&fx.mgr, &fx.ws, &req, false).await.unwrap();
        }
        assert!(names_in(fx.out.path()).is_empty(), "{k:?}");
    }
}

/// Why `export::check` refuses the export of `object` in `format`.
async fn refusal(fx: &Fx, format: ExportFormat, object: &str) -> String {
    let req = ExportRequest {
        source: fx.table(object, &[]),
        format,
    };
    export::check(&fx.mgr, &fx.ws, &req, false)
        .await
        .unwrap_err()
        .message
}

/// #542: the workspace switches database while the save dialog is open. The export reads
/// the database it was asked on, not the same-named table of the new one.
#[tokio::test]
async fn database_switch_during_the_dialog_does_not_change_the_export() {
    for url in pg_urls() {
        let fx = server_fixture(&url, DriverKind::Postgres).await;
        let p = fx.params.clone().unwrap();
        let other_db = unique_schema();
        fx.run(&format!("CREATE DATABASE \"{other_db}\"")).await;
        let _drop_db = Cleanup {
            params: p.clone(),
            sql: format!("DROP DATABASE IF EXISTS \"{other_db}\" WITH (FORCE)"),
        };
        let t = fx.q("same");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v text)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'asked')")).await;
        let mut other_params = p.clone();
        other_params.database = Some(other_db.clone());
        let other = connect_postgres(&other_params).await.unwrap();
        for sql in [
            format!("CREATE SCHEMA \"{}\"", fx.schema),
            format!("CREATE TABLE {t} (id int PRIMARY KEY, v text)"),
            format!("INSERT INTO {t} VALUES (2, 'other')"),
        ] {
            other.execute(&sql).await.unwrap();
        }
        other.close().await.unwrap();

        // `export_start`: the database read before the dialog, then the switch.
        let req = ExportRequest {
            source: fx.table("same", &[]),
            format: csv_lf(""),
        };
        let database = fx.mgr.workspace_database(&fx.ws).unwrap();
        export::check(&fx.mgr, &fx.ws, &req, false).await.unwrap();
        fx.mgr.switch_database(&fx.ws, &other_db).await.unwrap();
        let target = fx.target("same.csv");
        let (sink, mut rx) = collector();
        export::start_export(&fx.mgr, &fx.ws, req, database, false, target.clone(), sink)
            .await
            .unwrap();
        let last = loop {
            let e = tokio::time::timeout(WAIT, rx.recv()).await.unwrap().unwrap();
            if !matches!(e, TransferEvent::Progress { .. }) {
                break e;
            }
        };
        assert_eq!(finished_rows(&last), 1, "{last:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "id,v\n1,asked\n");
        // Back on its own database before the cleanup drops the other one.
        let own = p.database.clone().unwrap();
        fx.mgr.switch_database(&fx.ws, &own).await.unwrap();
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// The result of a SQL tab (Task 11)
// ---------------------------------------------------------------------------------------

impl Fx {
    /// A SQL tab's session that ran `statements` (confirmed, as after the dialog).
    async fn tab(&self, statements: &[&str]) -> String {
        let sid = self.mgr.open_sql_session(&self.ws).await.unwrap();
        self.run_in_tab(&sid, statements).await.unwrap();
        sid
    }

    /// Runs a batch in the tab `sid`: the batch's refusal or its first statement's error.
    async fn run_in_tab(&self, sid: &str, statements: &[&str]) -> AppResult<()> {
        let failed = Arc::new(Mutex::new(None));
        let f = failed.clone();
        self.mgr
            .execute_batch(sid, s(statements), true, move |e| {
                if let ExecEvent::StatementFailed { error, .. } = e {
                    *f.lock().unwrap() = Some(error);
                }
            })
            .await?;
        let failed = failed.lock().unwrap().take();
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

fn result_source(sid: &str, sql: &str, columns: Vec<usize>) -> ExportSource {
    ExportSource::SqlResult {
        session_id: sid.into(),
        sql: sql.into(),
        columns,
    }
}

/// A temporary table exists on the tab's session only: the export reads it there, with the
/// statement as written (the tab ran it with a LIMIT), columns by position, and the tab runs
/// again right after.
#[tokio::test]
async fn export_result_reruns_on_the_tab_session() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let text = fx.pick("text", "varchar(20)", "TEXT");
        // PostgreSQL and SQLite keep temporary tables in a schema of their own; MySQL /
        // MariaDB in the test database (the connection may have none selected).
        let my_tmp = fx.q("tmp_r");
        let tmp = fx.pick("tmp_r", &my_tmp, "tmp_r").to_string();
        let query = format!("SELECT id, name FROM {tmp} ORDER BY id");
        let sid = fx
            .tab(&[
                &format!("CREATE TEMPORARY TABLE {tmp} (id int, name {text})"),
                &format!("INSERT INTO {tmp} VALUES (1, 'one'), (2, NULL), (3, 'three')"),
                &format!("{query} LIMIT 1"),
            ])
            .await;
        // Not there for another connection.
        assert!(fx.raw.execute(&query).await.is_err(), "{k:?}");
        let text = fx
            .export_text(
                ExportRequest {
                    source: result_source(&sid, &query, vec![1, 0]),
                    format: csv_lf("\\N"),
                },
                "r.csv",
            )
            .await;
        assert_eq!(text, "name,id\none,1\n\\N,2\nthree,3\n", "{k:?}");
        // The tab's slot is free again, outside the export's read-only transaction: it writes.
        fx.run_in_tab(&sid, &[&format!("INSERT INTO {tmp} VALUES (4, 'four')"), "SELECT 1"])
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        // The statement must be one the tab's LAST run ran.
        let e = export::check(
            &fx.mgr,
            &fx.ws,
            &ExportRequest {
                source: result_source(&sid, &query, vec![]),
                format: ExportFormat::Json {},
            },
            false,
        )
        .await
        .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, export::RESULT_NOT_RAN), "{k:?}");
    }
}

/// The whole result, past the grid's cap and the tab's automatic LIMIT.
#[tokio::test]
async fn export_result_without_cap() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_big().await;
        let written = format!("SELECT id, label FROM {} ORDER BY id", fx.q("big"));
        let sid = fx.tab(&[&format!("{written} LIMIT 300")]).await;
        let target = fx.target("big.json");
        let (last, _) = fx
            .export(
                ExportRequest {
                    source: result_source(&sid, &written, vec![]),
                    format: ExportFormat::Json {},
                },
                &target,
            )
            .await;
        assert_eq!(finished_rows(&last), BIG_ROWS as u64, "{k:?}");
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&std::fs::read_to_string(&target).unwrap()).unwrap();
        assert_eq!(rows.len(), BIG_ROWS, "{k:?}");
        assert_eq!(rows[BIG_ROWS - 1]["label"], format!("row {BIG_ROWS}"), "{k:?}");
    }
}

/// A write the tab ran (and the user confirmed then) is never run again: refused before the
/// dialog and at the start, nothing executed, no file.
#[tokio::test]
async fn export_result_refuses_writes() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        let delete = format!("DELETE FROM {} WHERE id = 1", fx.q("items"));
        let sid = fx.tab(&[&delete]).await;
        // Put the row back: a second DELETE would remove it again.
        fx.run(&format!("INSERT INTO {} VALUES (1, 'apple', 5)", fx.q("items"))).await;
        let req = || ExportRequest {
            source: result_source(&sid, &delete, vec![]),
            format: ExportFormat::Json {},
        };
        let e = export::check(&fx.mgr, &fx.ws, &req(), true).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, export::RESULT_NOT_A_READ), "{k:?}");
        let (sink, _rx) = collector();
        let e = export::start_export(&fx.mgr, &fx.ws, req(), None, true, fx.target("w.json"), sink)
            .await
            .unwrap_err();
        assert_eq!(e.message, export::RESULT_NOT_A_READ, "{k:?}");
        let n = fx.query(&format!("SELECT COUNT(*) FROM {}", fx.q("items"))).await;
        assert_eq!(n.rows[0][0], CellValue::Int(6), "{k:?}: nothing deleted");
        assert!(names_in(fx.out.path()).is_empty(), "{k:?}");
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
    }
}

/// Under "confirm every statement" the export asks (`ConfirmationRequired`, "0"), before the
/// dialog and at the start; confirmed, it runs.
#[tokio::test]
async fn export_result_asks_under_confirm_all() {
    let fx = sqlite_fixture().await;
    fx.seed_items().await;
    let mut cfg = config(DriverKind::Sqlite, None, fx.path.as_ref().map(|p| p.to_string_lossy().into_owned()));
    cfg.safe_mode = Some(SafeMode::ConfirmAll);
    let ws = open(&fx.mgr, cfg, None).await;
    let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
    let sql = format!("SELECT id FROM {} ORDER BY id", fx.q("items"));
    fx.mgr
        .execute_batch(&sid, vec![sql.clone()], true, |_| {})
        .await
        .unwrap();
    let req = || ExportRequest {
        source: result_source(&sid, &sql, vec![]),
        format: csv_lf(""),
    };
    let e = export::check(&fx.mgr, &ws, &req(), false).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::ConfirmationRequired, "0"));
    let target = fx.target("ids.csv");
    let (sink, mut rx) = collector();
    let e = export::start_export(&fx.mgr, &ws, req(), None, false, target.clone(), sink.clone())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
    assert!(names_in(fx.out.path()).is_empty());
    export::check(&fx.mgr, &ws, &req(), true).await.unwrap();
    export::start_export(&fx.mgr, &ws, req(), None, true, target.clone(), sink)
        .await
        .unwrap();
    let last = tokio::time::timeout(WAIT, async {
        loop {
            let e = rx.recv().await.expect("a final event");
            if !matches!(e, TransferEvent::Progress { .. }) {
                return e;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(finished_rows(&last), 6);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "id\n1\n2\n3\n4\n5\n6\n");
    // Another workspace's session is not this workspace's to export.
    let e = export::check(&fx.mgr, &fx.ws, &req(), true).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

/// While the export runs, the tab is busy (a batch is refused); the tab's Cancel
/// (`sql_cancel`) stops the export: `cancelled`, no file, and the tab runs again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tab_is_busy_during_export_and_sql_cancel_stops_it() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        seed_endless(&fx).await;
        let written = format!("SELECT a, b FROM {}", fx.q("endless"));
        let sid = fx.tab(&[&format!("{written} LIMIT 10")]).await;
        let target = fx.target("endless.csv");
        let mut stall = stall();
        fx.start(
            ExportRequest {
                source: result_source(&sid, &written, vec![]),
                format: csv_lf(""),
            },
            &target,
            stall.sink.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        tokio::time::timeout(WAIT, stall.stalled.recv())
            .await
            .unwrap_or_else(|_| panic!("{k:?}: no progress"));
        let e = fx.run_in_tab(&sid, &["SELECT 1"]).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, "a query is already running"), "{k:?}");
        // A second export of the same tab is refused the same way.
        let (sink, _rx) = collector();
        let e = fx
            .start(
                ExportRequest {
                    source: result_source(&sid, &written, vec![]),
                    format: csv_lf(""),
                },
                &fx.target("again.csv"),
                sink,
            )
            .await
            .unwrap_err();
        assert_eq!(e.message, "a query is already running", "{k:?}");

        stall.release.send(()).unwrap();
        let _ = tokio::time::timeout(WAIT, fx.mgr.cancel(&sid)).await.unwrap();
        let last = tokio::time::timeout(WAIT, async {
            loop {
                let e = stall.events.recv().await.expect("a final event");
                if !matches!(e, TransferEvent::Progress { .. }) {
                    return e;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{k:?}: the export did not stop"));
        assert!(matches!(last, TransferEvent::Cancelled { .. }), "{k:?}: {last:?}");
        assert!(names_in(fx.out.path()).is_empty(), "{k:?}: no file, no part file");
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
        // The tab is free again. A MySQL / MariaDB stream stopped mid-read closes its
        // connection (`Session::stream_rows`): the tab then reopens a session, as after any
        // lost connection.
        match fx.run_in_tab(&sid, &["SELECT 1"]).await {
            Ok(()) => {}
            Err(e) if matches!(k, DriverKind::MySql | DriverKind::MariaDb) => {
                // Said as closed by the export, not as an internal error.
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::ConnectionLost, SESSION_CLOSED_BY_EXPORT),
                    "{k:?}"
                );
            }
            Err(e) => panic!("{k:?}: {e:?}"),
        }
    }
}

/// Inside the tab's open transaction: MySQL / MariaDB refuse (a stopped stream would close
/// the connection and roll it back unseen); PostgreSQL and SQLite read inside it (its
/// uncommitted row is exported) and leave it open: the tab's COMMIT still commits.
#[tokio::test]
async fn export_result_and_the_tabs_transaction() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        let items = fx.q("items");
        let select = format!("SELECT id FROM {items} ORDER BY id");
        let sid = fx
            .tab(&["BEGIN", &format!("INSERT INTO {items} VALUES (7, 'plum', 1)"), &select])
            .await;
        let req = || ExportRequest {
            source: result_source(&sid, &select, vec![]),
            format: csv_lf(""),
        };
        if matches!(k, DriverKind::MySql | DriverKind::MariaDb) {
            let e = export::check(&fx.mgr, &fx.ws, &req(), false).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, export::RESULT_IN_TRANSACTION),
                "{k:?}"
            );
            let (sink, _rx) = collector();
            let e = export::start_export(&fx.mgr, &fx.ws, req(), None, false, fx.target("t.csv"), sink)
                .await
                .unwrap_err();
            assert_eq!(e.message, export::RESULT_IN_TRANSACTION, "{k:?}");
            assert!(names_in(fx.out.path()).is_empty(), "{k:?}");
        } else {
            let text = fx.export_text(req(), "t.csv").await;
            assert_eq!(text, "id\n1\n2\n3\n4\n5\n6\n7\n", "{k:?}");
        }
        // The tab's transaction is still open: its COMMIT commits the row.
        fx.run_in_tab(&sid, &["COMMIT"]).await.unwrap();
        let n = fx.query(&format!("SELECT COUNT(*) FROM {items}")).await;
        assert_eq!(n.rows[0][0], CellValue::Int(7), "{k:?}");
    }
}

/// A statement stays exportable only while nothing but reads ran after it in its batch: a
/// write (or a `SET` / `USE`) after it could change what it reads.
#[tokio::test]
async fn export_result_only_while_reads_follow() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.seed_items().await;
        let items = fx.q("items");
        let first = format!("SELECT id FROM {items} WHERE qty > 0");
        let second = format!("SELECT name FROM {items}");
        let check = |sid: String, sql: String| {
            let fx = &fx;
            async move {
                export::check(
                    &fx.mgr,
                    &fx.ws,
                    &ExportRequest {
                        source: result_source(&sid, &sql, vec![]),
                        format: ExportFormat::Json {},
                    },
                    false,
                )
                .await
            }
        };
        let sid = fx
            .tab(&[&first, &format!("UPDATE {items} SET qty = 0 WHERE id = 1")])
            .await;
        let e = check(sid.clone(), first.clone()).await.unwrap_err();
        assert_eq!(e.message, export::RESULT_NOT_RAN, "{k:?}");
        fx.run_in_tab(&sid, &[&first, &second]).await.unwrap();
        check(sid.clone(), first.clone()).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        check(sid, second.clone()).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
    }
}

/// MySQL / MariaDB: a bare `BEGIN` (no InnoDB work yet) and autocommit off count as a
/// transaction (the OK packet's flags, no privilege needed): the export is refused, and
/// the tab's transaction is untouched (its ROLLBACK still undoes its INSERT).
#[tokio::test]
async fn mysql_bare_begin_and_autocommit_off_refuse_the_export() {
    for (url, kind) in mysql_targets() {
        let fx = server_fixture(&url, kind).await;
        fx.seed_items().await;
        let items = fx.q("items");
        let select = format!("SELECT id FROM {items} ORDER BY id");
        let refused = |sid: String| {
            let (fx, select) = (&fx, select.clone());
            async move {
                let req = || ExportRequest {
                    source: result_source(&sid, &select, vec![]),
                    format: csv_lf(""),
                };
                let e = export::check(&fx.mgr, &fx.ws, &req(), false).await.unwrap_err();
                assert_eq!(e.message, export::RESULT_IN_TRANSACTION, "{kind:?}");
                let (sink, _rx) = collector();
                let e = export::start_export(&fx.mgr, &fx.ws, req(), None, false, fx.target("b.csv"), sink)
                    .await
                    .unwrap_err();
                assert_eq!(e.message, export::RESULT_IN_TRANSACTION, "{kind:?}");
            }
        };
        let sid = fx.tab(&["BEGIN", &select]).await;
        refused(sid.clone()).await;
        fx.run_in_tab(&sid, &[&format!("INSERT INTO {items} VALUES (8, 'fig', 1)"), "ROLLBACK"])
            .await
            .unwrap();
        let n = fx.query(&format!("SELECT COUNT(*) FROM {items}")).await;
        assert_eq!(n.rows[0][0], CellValue::Int(6), "{kind:?}: the BEGIN was not committed");
        fx.run_in_tab(&sid, &["SET autocommit = 0", &select]).await.unwrap();
        refused(sid.clone()).await;
        fx.run_in_tab(&sid, &["ROLLBACK", "SET autocommit = 1"]).await.unwrap();
        assert!(names_in(fx.out.path()).is_empty(), "{kind:?}");
    }
}

/// PostgreSQL and SQLite read inside the tab's transaction under a savepoint: a cancelled
/// export leaves that transaction usable, and its COMMIT keeps the row.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_export_keeps_the_tabs_transaction() {
    let mut fixtures = Vec::new();
    for url in pg_urls() {
        fixtures.push(server_fixture(&url, DriverKind::Postgres).await);
    }
    fixtures.push(sqlite_fixture().await);
    for fx in fixtures {
        let k = fx.kind;
        fx.seed_items().await;
        seed_endless(&fx).await;
        let items = fx.q("items");
        let written = format!("SELECT a, b FROM {}", fx.q("endless"));
        let sid = fx
            .tab(&[
                "BEGIN",
                &format!("INSERT INTO {items} VALUES (7, 'plum', 1)"),
                &format!("{written} LIMIT 10"),
            ])
            .await;
        let mut stall = stall();
        let start = fx
            .start(
                ExportRequest {
                    source: result_source(&sid, &written, vec![]),
                    format: csv_lf(""),
                },
                &fx.target("e.csv"),
                stall.sink.clone(),
            )
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        tokio::time::timeout(WAIT, stall.stalled.recv()).await.unwrap();
        stall.release.send(()).unwrap();
        let _ = tokio::time::timeout(WAIT, fx.mgr.transfers().cancel(&start.job_id)).await.unwrap();
        let last = tokio::time::timeout(WAIT, async {
            loop {
                let e = stall.events.recv().await.expect("a final event");
                if !matches!(e, TransferEvent::Progress { .. }) {
                    return e;
                }
            }
        })
        .await
        .unwrap();
        assert!(matches!(last, TransferEvent::Cancelled { .. }), "{k:?}: {last:?}");
        fx.run_in_tab(&sid, &["COMMIT"]).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let n = fx.query(&format!("SELECT COUNT(*) FROM {items}")).await;
        assert_eq!(n.rows[0][0], CellValue::Int(7), "{k:?}: the tab's row is committed");
    }
}
