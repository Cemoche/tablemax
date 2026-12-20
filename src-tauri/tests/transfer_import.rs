//! CSV import end to end on every engine (PostgreSQL, MySQL, MariaDB, SQLite), through the
//! `SessionManager` as the `import_csv_*` commands run it: `pick_preview` with the path the
//! open dialog gave, then `sql_preview` / `start_import` with the opaque import id, then the
//! job's events. Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB
//! database, SQLite file); schemas are dropped at the end, even when an assertion fails.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::{FilterCombine, Statement};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{ConnectParams, Dialect, DriverKind, ObjectRef, Session};
use tablemax_lib::error::{AppError, AppResult, ErrorKind};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::transfer::csv_in::{CsvEncoding, CsvReadOptions};
use tablemax_lib::transfer::ddl::NewColumn;
use tablemax_lib::transfer::export::{self, ExportFormat, ExportRequest, ExportSource};
use tablemax_lib::transfer::formats::LineBreak;
use tablemax_lib::transfer::import::{
    self, ColumnMapping, CsvPick, ImportRequest, ImportTarget, VIEW_TARGET,
};
use tablemax_lib::transfer::jobs::PICK_EXPIRED;
use tablemax_lib::transfer::{EventSink, TransferEvent, TransferStart};
use tablemax_lib::value::CellValue;
use tokio::sync::mpsc;

const WAIT: Duration = Duration::from_secs(180);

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
    kind: DriverKind,
    mgr: Arc<SessionManager>,
    ws: String,
    /// Setup connection (DDL, checks "from another session").
    raw: Arc<dyn Session>,
    schema: String,
    params: Option<ConnectParams>,
    config: ConnectionConfig,
    /// Where the CSV files go.
    files: tempfile::TempDir,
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
        name: "import".into(),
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
    let params = params_from_url(url, kind);
    let schema = unique_schema();
    let (raw, create, drop) = match kind {
        DriverKind::Postgres => (
            connect_postgres(&params).await.unwrap(),
            format!("CREATE SCHEMA \"{schema}\""),
            format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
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
    let cfg = config(kind, Some(&params), None);
    let ws = open(&mgr, cfg.clone(), params.password.clone()).await;
    Fx {
        kind,
        mgr,
        ws,
        raw,
        schema,
        params: Some(params.clone()),
        config: cfg,
        files: tempfile::tempdir().unwrap(),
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
    let cfg = config(
        DriverKind::Sqlite,
        None,
        Some(path.to_string_lossy().into_owned()),
    );
    let ws = open(&mgr, cfg.clone(), None).await;
    Fx {
        kind: DriverKind::Sqlite,
        mgr,
        ws,
        raw,
        schema: "main".into(),
        params: None,
        config: cfg,
        files: tempfile::tempdir().unwrap(),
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

fn plain(sql: &str) -> Statement {
    Statement {
        sql: sql.into(),
        params: vec![],
    }
}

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

/// An event sink that keeps the events.
fn collector() -> (EventSink, mpsc::UnboundedReceiver<TransferEvent>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    (sink, rx)
}

/// The final event of a job (checked to be the only one).
async fn final_event(k: DriverKind, rx: &mut mpsc::UnboundedReceiver<TransferEvent>) -> TransferEvent {
    let last = tokio::time::timeout(WAIT, async {
        loop {
            let e = rx.recv().await.expect("a final event");
            if !matches!(e, TransferEvent::Progress { .. }) {
                return e;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{k:?}: the import did not end"));
    assert!(rx.recv().await.is_none(), "{k:?}: one final event");
    last
}

fn utf8_commas() -> CsvReadOptions {
    CsvReadOptions {
        delimiter: ',',
        quote: '"',
        encoding: CsvEncoding::Utf8,
        header: true,
    }
}

impl Fx {
    fn d(&self) -> Dialect {
        self.kind.dialect().expect("a SQL driver")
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

    async fn rows(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let rs = self
            .raw
            .query(&plain(sql))
            .await
            .unwrap_or_else(|e| panic!("{:?}: {sql:.200}: {e:?}", self.kind));
        rs.rows
            .iter()
            .map(|r| r.iter().map(text_of).collect())
            .collect()
    }

    async fn count(&self, table: &str, cond: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) FROM {} WHERE {cond}", self.q(table));
        self.rows(&sql).await[0][0]
            .as_deref()
            .expect("a count")
            .parse()
            .expect("a number")
    }

    /// Writes `bytes` to a CSV file and picks it, as `import_csv_pick` does once its dialog
    /// chose the file.
    async fn pick_file(&self, name: &str, bytes: &[u8]) -> CsvPick {
        self.pick_for(&self.ws, name, bytes).await
    }

    async fn pick_for(&self, ws: &str, name: &str, bytes: &[u8]) -> CsvPick {
        let path = self.files.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let database = self.mgr.workspace_database_name(ws).unwrap();
        import::pick_preview(&self.mgr.transfers(), ws, self.d(), database, path)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {e:?}", self.kind))
    }

    fn request(&self, table: &str, mapping: &[(&str, usize)]) -> ImportRequest {
        ImportRequest {
            options: utf8_commas(),
            null_text: "\\N".into(),
            target: ImportTarget::Existing {
                object: self.obj(table),
            },
            mapping: mapping
                .iter()
                .map(|(c, f)| ColumnMapping {
                    column: (*c).into(),
                    field: *f,
                })
                .collect(),
        }
    }

    async fn start(
        &self,
        ws: &str,
        id: &str,
        req: ImportRequest,
        confirmed: bool,
    ) -> AppResult<(TransferStart, mpsc::UnboundedReceiver<TransferEvent>)> {
        let (sink, rx) = collector();
        let start = import::start_import(&self.mgr, ws, id, req, confirmed, sink).await?;
        Ok((start, rx))
    }

    /// Runs an import to its end and returns the final event.
    async fn import(&self, id: &str, req: ImportRequest) -> TransferEvent {
        let (_, mut rx) = self
            .start(&self.ws, id, req, false)
            .await
            .unwrap_or_else(|e| panic!("{:?}: {e:?}", self.kind));
        final_event(self.kind, &mut rx).await
    }

    /// A second workspace on the same database, tagged `prod` (safe mode confirms writes).
    async fn open_prod(&self) -> String {
        let mut cfg = self.config.clone();
        cfg.name = "import prod".into();
        cfg.env_tag = EnvTag::Prod;
        let password = self.params.as_ref().and_then(|p| p.password.clone());
        open(&self.mgr, cfg, password).await
    }

    /// Another connection holding an uncommitted row `id` of `table`.
    async fn hold_row(&self, table: &str, id: i64) -> Arc<dyn Session> {
        let p = self.params.as_ref().expect("a server engine");
        let o = match self.kind {
            DriverKind::Postgres => connect_postgres(p).await.unwrap(),
            _ => connect_mysql(p).await.unwrap(),
        };
        o.execute(if self.mysql() { "START TRANSACTION" } else { "BEGIN" })
            .await
            .unwrap();
        o.execute(&format!("INSERT INTO {} (id) VALUES ({id})", self.q(table)))
            .await
            .unwrap();
        o
    }

    async fn create_nums(&self) {
        let label = self.pick("text", "varchar(64)", "TEXT");
        let id = self.pick("integer PRIMARY KEY", "int PRIMARY KEY", "INTEGER PRIMARY KEY");
        self.run(&format!("CREATE TABLE {} (id {id}, label {label})", self.q("nums")))
            .await;
    }
}

fn database_of(fx: &Fx) -> Option<String> {
    fx.mgr.workspace_database_name(&fx.ws).unwrap()
}

fn finished_rows(k: DriverKind, e: &TransferEvent) -> u64 {
    match e {
        TransferEvent::Finished { rows, .. } => *rows,
        other => panic!("{k:?}: {other:?}"),
    }
}

fn failure(k: DriverKind, e: TransferEvent) -> (Option<u64>, AppError) {
    match e {
        TransferEvent::Failed {
            rows, line, error, ..
        } => {
            assert_eq!(rows, 0, "{k:?}");
            (line, error)
        }
        other => panic!("{k:?}: {other:?}"),
    }
}

const ITEMS_CSV: &str = "id,amount,day,label,doc,data\n\
1,12.50,2024-02-29,\"apple, red\",\"{\"\"a\"\":1}\",0x00ff\n\
2,\\N,2024-03-01,,\\N,\\N\n\
3,-3.25,2024-03-02,\"two\nlines\",[1],0x5c27\n";

const ITEMS_MAPPING: [(&str, usize); 6] = [
    ("id", 0),
    ("amount", 1),
    ("day", 2),
    ("label", 3),
    ("doc", 4),
    ("data", 5),
];

async fn create_items(fx: &Fx) {
    let ddl = fx.pick(
        "id integer PRIMARY KEY, amount numeric(12,2), day date, label text, doc json, \
         data bytea, extra integer DEFAULT 42",
        "id int PRIMARY KEY, amount decimal(12,2), day date, label varchar(100), doc json, \
         data varbinary(16), extra int DEFAULT 42",
        "id INTEGER PRIMARY KEY, amount NUMERIC, day TEXT, label TEXT, doc TEXT, data BLOB, \
         extra INTEGER DEFAULT 42",
    );
    fx.run(&format!("CREATE TABLE {} ({ddl})", fx.q("items"))).await;
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn imports_csv_into_existing_table() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        create_items(&fx).await;
        let pick = fx.pick_file("items.csv", ITEMS_CSV.as_bytes()).await;
        assert_eq!(pick.file_name, "items.csv");
        assert_eq!(pick.preview.headers, ["id", "amount", "day", "label", "doc", "data"]);
        assert_eq!(pick.preview.lines, [2, 3, 4]);
        assert_eq!(pick.preview.options, utf8_commas());
        let last = fx.import(&pick.import_id, fx.request("items", &ITEMS_MAPPING)).await;
        assert_eq!(finished_rows(k, &last), 3);
        let t = fx.q("items");
        assert_eq!(
            fx.rows(&format!("SELECT id, label, extra FROM {t} ORDER BY id")).await,
            vec![
                vec![Some("1".into()), Some("apple, red".into()), Some("42".into())],
                vec![Some("2".into()), Some(String::new()), Some("42".into())],
                vec![Some("3".into()), Some("two\nlines".into()), Some("42".into())],
            ],
            "{k:?}"
        );
        let doc_a = fx.pick(
            "doc::jsonb = '{\"a\":1}'::jsonb",
            "JSON_EXTRACT(doc, '$.a') = 1",
            "doc = '{\"a\":1}'",
        );
        let bytes = fx.pick("data = '\\x00ff'::bytea", "data = X'00FF'", "data = X'00FF'");
        for (cond, n) in [
            ("amount IS NULL AND doc IS NULL AND data IS NULL", 1),
            ("id = 1 AND amount = 12.5", 1),
            ("id = 3 AND amount = -3.25", 1),
            ("id = 1 AND day = '2024-02-29'", 1),
            (&format!("id = 1 AND {doc_a}") as &str, 1),
            (&format!("id = 1 AND {bytes}"), 1),
        ] {
            assert_eq!(fx.count("items", cond).await, n, "{k:?}: {cond}");
        }
        // A finished import forgets its file.
        let err = import::preview_again(&fx.mgr.transfers(), &fx.ws, fx.d(), &pick.import_id, utf8_commas())
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{k:?}");
    }
}

#[tokio::test]
async fn semicolon_windows_1252_file() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let pick = fx
            .pick_file("excel.csv", b"id;label\r\n1;caf\xe9\r\n2;na\xefve \x80\r\n")
            .await;
        let options = &pick.preview.options;
        assert_eq!(
            (options.delimiter, options.encoding),
            (';', CsvEncoding::Windows1252),
            "{k:?}"
        );
        assert!(!pick.encoding_certain, "{k:?}");
        let mut req = fx.request("nums", &[("id", 0), ("label", 1)]);
        req.options = options.clone();
        let last = fx.import(&pick.import_id, req).await;
        assert_eq!(finished_rows(k, &last), 2);
        assert_eq!(
            fx.rows(&format!("SELECT label FROM {} ORDER BY id", fx.q("nums"))).await,
            vec![vec![Some("café".into())], vec![Some("naïve €".into())]],
            "{k:?}"
        );
    }
}

/// The physical line of the refused record, after records spanning several lines; nothing
/// written.
#[tokio::test]
async fn type_error_reports_line_and_writes_nothing() {
    const BAD_LINE: u64 = 7_431;
    let mut csv = String::from("id,label\n");
    let mut line = 2u64;
    let mut found = false;
    for i in 1..=10_000u64 {
        let id = if line == BAD_LINE {
            found = true;
            "abc".to_string()
        } else {
            i.to_string()
        };
        if i <= 10 {
            csv.push_str(&format!("{id},\"a\nb\nc\"\n"));
            line += 3;
        } else {
            csv.push_str(&format!("{id},x\n"));
            line += 1;
        }
    }
    assert!(found);
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let pick = fx.pick_file("nums.csv", csv.as_bytes()).await;
        let last = fx
            .import(&pick.import_id, fx.request("nums", &[("id", 0), ("label", 1)]))
            .await;
        let (line, error) = failure(k, last);
        assert_eq!(line, Some(BAD_LINE), "{k:?}: {error:?}");
        assert!(error.message.len() <= 1_100, "{k:?}: bounded");
        assert_eq!(fx.count("nums", "1 = 1").await, 0, "{k:?}");
        // A failed import keeps its file for another try.
        import::preview_again(&fx.mgr.transfers(), &fx.ws, fx.d(), &pick.import_id, utf8_commas())
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
    }
}

#[tokio::test]
async fn field_count_error_reports_line() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let pick = fx
            .pick_file("short.csv", b"id,label\n1,a\n2,b\n3,c,extra\n4,d\n")
            .await;
        let last = fx
            .import(&pick.import_id, fx.request("nums", &[("id", 0), ("label", 1)]))
            .await;
        let (line, error) = failure(k, last);
        assert_eq!(line, Some(4), "{k:?}");
        assert_eq!(error.message, "line 4: 3 fields, expected 2", "{k:?}");
        assert_eq!(fx.count("nums", "1 = 1").await, 0, "{k:?}");
    }
}

/// MySQL / MariaDB would round `1.5` into an integer and store the text's bytes in a BIT
/// column: refused with the line and the column, never the value.
#[tokio::test]
async fn mysql_values_that_would_change_are_refused() {
    for fx in all_fixtures().await {
        if !fx.mysql() {
            continue;
        }
        let k = fx.kind;
        fx.run(&format!("CREATE TABLE {} (id int, b bit(8))", fx.q("bits")))
            .await;
        for (csv, line, message) in [
            ("id,b\n1,0x01\n1.5,0x01\n", 3, "line 3, column id: not a whole number"),
            (
                "id,b\n2,1\n",
                2,
                "line 2, column b: a BIT value must be written 0x followed by hex digits",
            ),
        ] {
            let pick = fx.pick_file("bits.csv", csv.as_bytes()).await;
            let last = fx
                .import(&pick.import_id, fx.request("bits", &[("id", 0), ("b", 1)]))
                .await;
            let (got, error) = failure(k, last);
            assert_eq!((got, error.message.as_str()), (Some(line), message), "{k:?}");
            assert_eq!(fx.count("bits", "1 = 1").await, 0, "{k:?}");
        }
        let pick = fx.pick_file("bits.csv", b"id,b\n7,0x0f\n").await;
        let last = fx
            .import(&pick.import_id, fx.request("bits", &[("id", 0), ("b", 1)]))
            .await;
        assert_eq!(finished_rows(k, &last), 1);
        assert_eq!(fx.count("bits", "id = 7 AND b = 15").await, 1, "{k:?}");
    }
}

/// Imports `value` into `column` of `table` alone (one-record file) and expects a refusal
/// naming line 2 and the column, with nothing written.
async fn refused_value(fx: &Fx, table: &str, column: &str, value: &str) {
    let k = fx.kind;
    let csv = format!("{column}\n\"{}\"\n", value.replace('"', "\"\""));
    let pick = fx.pick_file("one.csv", csv.as_bytes()).await;
    let last = fx.import(&pick.import_id, fx.request(table, &[(column, 0)])).await;
    let (line, error) = failure(k, last);
    assert_eq!(line, Some(2), "{k:?} {column} {value:?}: {error:?}");
    assert!(
        error.message.starts_with(&format!("line 2, column {column}: ")),
        "{k:?} {column} {value:?}: {}",
        error.message
    );
    if value.len() >= 4 {
        assert!(!error.message.contains(value), "{k:?}: the value is not echoed");
    }
    assert_eq!(fx.count(table, "1 = 1").await, 0, "{k:?} {column} {value:?}");
}

/// Imports `value` into `column` of `table` and expects it written.
async fn accepted_value(fx: &Fx, table: &str, column: &str, value: &str) {
    let k = fx.kind;
    let csv = format!("{column}\n\"{}\"\n", value.replace('"', "\"\""));
    let pick = fx.pick_file("one.csv", csv.as_bytes()).await;
    let last = fx.import(&pick.import_id, fx.request(table, &[(column, 0)])).await;
    assert_eq!(finished_rows(k, &last), 1, "{k:?} {column} {value:?}");
    fx.run(&format!("DELETE FROM {}", fx.q(table))).await;
}

/// MySQL / MariaDB change these values without an error even in strict mode: an ENUM
/// index, SET bits, rounded fractional seconds and float decimals, a two-digit YEAR.
#[tokio::test]
async fn mysql_types_that_would_change_values_are_refused() {
    for fx in all_fixtures().await {
        if !fx.mysql() {
            continue;
        }
        fx.run(&format!(
            "CREATE TABLE {} (e enum('a','b','c'), s set('x','y'), dt datetime, t time, \
             ts3 datetime(3), ts timestamp NULL, f float(7,2), d double(10,3), y year)",
            fx.q("vals")
        ))
        .await;
        for (column, value) in [
            ("e", "2"),
            ("e", "B"),
            ("e", "d"),
            ("s", "3"),
            ("s", "y,x"),
            ("s", "x,x"),
            ("dt", "2024-01-01 10:00:00.6"),
            ("t", "10:00:00.6"),
            ("ts3", "2024-01-01 10:00:00.1234"),
            // Fractions without a colon: seconds, `HHMMSS`, `YYYYMMDDHHMMSS`.
            ("t", "1.5"),
            ("t", "100000.7"),
            ("dt", "20240101100000.6"),
            ("ts", "20240101100000.6"),
            ("f", "1.23456"),
            ("d", "1.2345"),
            ("y", "69"),
        ] {
            refused_value(&fx, "vals", column, value).await;
        }
        for (column, value) in [
            ("e", "b"),
            ("s", "x,y"),
            ("s", ""),
            ("dt", "2024-01-01 10:00:00"),
            ("t", "10:00:00"),
            ("ts3", "2024-01-01 10:00:00.123"),
            ("ts", "2024-01-01 10:00:00"),
            ("t", "100000"),
            ("f", "1.23"),
            ("d", "-1.5"),
            ("y", "2069"),
        ] {
            accepted_value(&fx, "vals", column, value).await;
        }
    }
}

/// PostgreSQL casts to the type without its modifier, then the column rounds to its scale
/// or precision: refused instead.
#[tokio::test]
async fn pg_modifiers_that_would_round_are_refused() {
    for fx in all_fixtures().await {
        if fx.kind != DriverKind::Postgres {
            continue;
        }
        fx.run(&format!(
            "CREATE TABLE {} (n numeric(10,2), ts0 timestamp(0), t3 time(3), ts timestamptz, \
             iv interval(2), iv0 interval(0), t0 time(0))",
            fx.q("vals")
        ))
        .await;
        for (column, value) in [
            ("n", "1.255"),
            ("ts0", "2024-01-01 10:00:00.6"),
            ("t3", "10:00:00.1234"),
            ("ts", "2024-01-01 10:00:00.1234567+00"),
            ("iv", "00:00:01.123"),
            // Fractions without a colon.
            ("iv0", "1.5 seconds"),
            ("iv0", "2.5 seconds 1.0 minutes"),
            ("ts0", "20240101T100000.6"),
            ("t0", "100000.6"),
        ] {
            refused_value(&fx, "vals", column, value).await;
        }
        for (column, value) in [
            ("n", "1.25"),
            ("ts0", "2024-01-01 10:00:00"),
            ("t3", "10:00:00.123"),
            ("ts", "2024-01-01 10:00:00.123456+00"),
            ("iv", "00:00:01.12"),
            ("iv0", "1 second"),
            ("t0", "100000"),
        ] {
            accepted_value(&fx, "vals", column, value).await;
        }
        // A new table typed with the aliases: the same rules (#916 review).
        for (ty, value) in [
            ("timestamptz(0)", "2024-01-01 10:00:00.6+00"),
            ("timetz(0)", "10:00:00.6+00"),
        ] {
            let pick = fx.pick_file("alias.csv", format!("c\n{value}\n").as_bytes()).await;
            let req = fx.new_request("alias", &["c"], &[ty.to_string()], false);
            let (line, error) = failure(fx.kind, fx.import(&pick.import_id, req).await);
            assert_eq!(line, Some(2), "{ty}: {error:?}");
            assert!(error.message.starts_with("line 2, column c: "), "{ty}: {}", error.message);
            assert!(!fx.exists("alias").await, "{ty}");
            let pick = fx.pick_file("alias.csv", b"c\n2024-01-01 10:00:00+00\n").await;
            if ty == "timestamptz(0)" {
                let req = fx.new_request("alias", &["c"], &[ty.to_string()], false);
                assert_eq!(finished_rows(fx.kind, &fx.import(&pick.import_id, req).await), 1);
                fx.run(&format!("DROP TABLE {}", fx.q("alias"))).await;
            }
        }
        // Types whose values round where no rule looks: refused as types.
        let pick = fx.pick_file("money.csv", b"c\n1.255\n").await;
        for ty in ["money", "numeric(10,2)[]"] {
            let req = fx.new_request("alias", &["c"], &[ty.to_string()], false);
            let e = fx.start(&fx.ws, &pick.import_id, req, false).await.err().unwrap_or_else(|| panic!("{ty}: refused"));
            assert_eq!(e.kind, ErrorKind::Invalid, "{ty}: {e:?}");
            assert!(!fx.exists("alias").await, "{ty}");
        }
    }
}

/// SQLite stores an integer above the 64-bit range as a lossy REAL in an INTEGER column.
#[tokio::test]
async fn sqlite_integer_out_of_range_is_refused() {
    for fx in all_fixtures().await {
        if fx.kind != DriverKind::Sqlite {
            continue;
        }
        fx.run(&format!(
            "CREATE TABLE {} (n INTEGER, big BIGINT, num NUMERIC, dec DECIMAL(30,0), \
             r REAL, t TEXT)",
            fx.q("vals")
        ))
        .await;
        for (column, value) in [
            ("n", "18446744073709551616"),
            ("big", "-9223372036854775809"),
            // SQLite trims spaces before converting.
            ("n", " 99999999999999999999"),
            // NUMERIC affinity converts the same way.
            ("num", "18446744073709551616"),
            ("dec", "1234567890123456789012345"),
            ("num", "0.1234567890123456789"),
            ("num", "1e400"),
            // INTEGER affinity converts real literals the same way.
            ("n", "0.1234567890123456789"),
            ("n", "9007199254740993.0"),
            ("n", "12345678901234567890.0"),
            ("n", "1e400"),
            // SQLite trims a vertical tab too.
            ("n", "\u{b}99999999999999999999"),
        ] {
            refused_value(&fx, "vals", column, value).await;
        }
        for (column, value) in [
            ("n", "9223372036854775807"),
            ("big", "-9223372036854775808"),
            ("num", "123.25"),
            ("dec", "12345"),
            ("num", "abc"),
            // TEXT keeps the text; REAL is a float column by declaration.
            ("t", "18446744073709551616"),
            ("r", "0.1234567890123456789"),
        ] {
            accepted_value(&fx, "vals", column, value).await;
        }
    }
}

/// One pick, two starts at once (a double click, a retry): one import runs, the other is
/// refused, and the rows are written once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_pick_imports_once() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let mut csv = String::from("id,label\n");
        for i in 1..=2_000 {
            csv.push_str(&format!("{i},row {i}\n"));
        }
        let pick = fx.pick_file("nums.csv", csv.as_bytes()).await;
        let req = fx.request("nums", &[("id", 0), ("label", 1)]);
        let (a, b) = tokio::join!(
            fx.start(&fx.ws, &pick.import_id, req.clone(), false),
            fx.start(&fx.ws, &pick.import_id, req.clone(), false),
        );
        let (mut started, refused): (Vec<_>, Vec<_>) = [a, b].into_iter().partition(|r| r.is_ok());
        assert_eq!((started.len(), refused.len()), (1, 1), "{k:?}");
        let err = refused.into_iter().next().unwrap().err().unwrap();
        assert!(
            (err.kind, err.message.as_str()) == (ErrorKind::Invalid, import::IMPORT_RUNNING)
                || (err.kind, err.message.as_str()) == (ErrorKind::NotFound, PICK_EXPIRED),
            "{k:?}: {err:?}"
        );
        let (_, mut rx) = started.pop().unwrap().unwrap();
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 2_000);
        assert_eq!(fx.count("nums", "1 = 1").await, 2_000, "{k:?}: written once");
        // While an import of a pick runs, another start of it is refused; once it failed,
        // the pick can be tried again.
        let pick = fx.pick_file("nums.csv", b"id,label\n1,dup\n").await;
        let (_, mut rx) = fx.start(&fx.ws, &pick.import_id, req.clone(), false).await.unwrap();
        let _ = failure(k, final_event(k, &mut rx).await);
        fx.run(&format!("DELETE FROM {}", fx.q("nums"))).await;
        let (_, mut rx) = fx.start(&fx.ws, &pick.import_id, req, false).await.unwrap();
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 1, "{k:?}");
    }
}

/// The file was picked (and previewed, and confirmed) on one database: after the workspace
/// switched to another, nothing reads or writes the other one.
#[tokio::test]
async fn a_database_switch_after_the_pick_is_refused() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        // Only PostgreSQL workspaces switch database (MySQL / MariaDB use schemas, SQLite
        // has one).
        if fx.kind != DriverKind::Postgres {
            continue;
        }
        let params = fx.params.as_ref().expect("a server");
        fx.create_nums().await;
        let own = params.database.clone().expect("the URL names a database");
        let other = "postgres".to_string();
        let pick = fx.pick_file("nums.csv", b"id,label\n1,a\n").await;
        let req = fx.request("nums", &[("id", 0), ("label", 1)]);
        fx.mgr.switch_database(&fx.ws, &other).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let switched = |e: AppError| {
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, import::PICKED_ON_OTHER_DATABASE),
                "{k:?}"
            );
        };
        switched(import::sql_preview(&fx.mgr, &fx.ws, &pick.import_id, &req).await.unwrap_err());
        switched(fx.start(&fx.ws, &pick.import_id, req.clone(), true).await.err().unwrap());
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
        // Back on the database it was picked on: the import runs there.
        fx.mgr.switch_database(&fx.ws, &own).await.unwrap();
        let (_, mut rx) = fx.start(&fx.ws, &pick.import_id, req, true).await.unwrap();
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 1, "{k:?}");
        assert_eq!(fx.count("nums", "id = 1").await, 1, "{k:?}");
    }
}

/// On a `prod` connection an unconfirmed import is refused before any job or connection,
/// and nothing is written; confirmed, it runs.
#[tokio::test]
async fn import_needs_confirmation_on_prod() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let prod = fx.open_prod().await;
        let pick = fx.pick_for(&prod, "nums.csv", b"id,label\n1,a\n").await;
        let req = fx.request("nums", &[("id", 0), ("label", 1)]);
        let err = fx
            .start(&prod, &pick.import_id, req.clone(), false)
            .await
            .err()
            .unwrap_or_else(|| panic!("{k:?}: started without confirmation"));
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::ConfirmationRequired, "0"), "{k:?}");
        assert_eq!(fx.mgr.transfers().running(&prod), 0, "{k:?}: no job");
        assert_eq!(fx.count("nums", "1 = 1").await, 0, "{k:?}");
        // The local workspace on the same database does not ask.
        let local = fx.pick_file("nums.csv", b"id,label\n1,a\n").await;
        let (_, mut rx) = fx.start(&fx.ws, &local.import_id, req.clone(), false).await.unwrap();
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 1);
        fx.run(&format!("DELETE FROM {}", fx.q("nums"))).await;
        // Confirmed.
        let (_, mut rx) = fx
            .start(&prod, &pick.import_id, req, true)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 1);
        assert_eq!(fx.count("nums", "id = 1").await, 1, "{k:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_cancel_rolls_back() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        let rows = if fx.params.is_some() { 10_000 } else { 400_000 };
        let mut csv = String::from("id,label\n");
        for i in 1..=rows {
            csv.push_str(&format!("{i},row {i}\n"));
        }
        let pick = fx.pick_file("big.csv", csv.as_bytes()).await;
        // Servers: another connection holds a row the import needs, so it waits there.
        let holder = if fx.params.is_some() {
            Some(fx.hold_row("nums", 5_000).await)
        } else {
            None
        };
        let req = fx.request("nums", &[("id", 0), ("label", 1)]);
        let (start, mut rx) = fx.start(&fx.ws, &pick.import_id, req, false).await.unwrap();
        if holder.is_some() {
            tokio::time::sleep(Duration::from_millis(800)).await;
        }
        fx.mgr
            .transfers()
            .cancel(&start.job_id)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let last = final_event(k, &mut rx).await;
        assert!(matches!(last, TransferEvent::Cancelled { rows: 0 }), "{k:?}: {last:?}");
        if let Some(o) = holder {
            o.execute("ROLLBACK").await.unwrap();
            o.close().await.unwrap();
        }
        assert_eq!(fx.count("nums", "1 = 1").await, 0, "{k:?}");
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
    }
}

/// An export to CSV with `\N` for NULL, imported into an empty copy, gives the same rows.
#[tokio::test]
async fn csv_round_trip_is_identical() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let ddl = fx.pick(
            "id bigint PRIMARY KEY, name text, qty numeric(10,2), note text, data bytea",
            "id bigint PRIMARY KEY, name varchar(64), qty decimal(10,2), note text, data varbinary(16)",
            "id INTEGER PRIMARY KEY, name TEXT, qty NUMERIC, note TEXT, data BLOB",
        );
        for t in ["src", "dst"] {
            fx.run(&format!("CREATE TABLE {} ({ddl})", fx.q(t))).await;
        }
        let bytes = fx.pick("'\\x00ff5c27'::bytea", "X'00FF5C27'", "X'00FF5C27'");
        fx.run(&format!(
            "INSERT INTO {} VALUES (9007199254740993, 'a, \"quoted\"', 12.34, 'multi\nline', {bytes}), \
             (2, '', NULL, NULL, NULL), (3, NULL, -0.5, 'N', NULL), (4, 'é ü 😀', 0, '\\N!', {bytes})",
            fx.q("src")
        ))
        .await;
        let target = fx.files.path().join("src.csv");
        let req = ExportRequest {
            source: ExportSource::Table {
                object: fx.obj("src"),
                columns: vec![],
                filters: vec![],
                combine: FilterCombine::And,
                sort: None,
            },
            format: ExportFormat::Csv {
                delimiter: ',',
                header: true,
                null_text: "\\N".into(),
                line_break: LineBreak::Lf,
                bom: false,
            },
        };
        let (sink, mut rx) = collector();
        let database = fx.mgr.workspace_database(&fx.ws).unwrap();
        export::start_export(&fx.mgr, &fx.ws, req, database, false, target.clone(), sink)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 4);
        let pick = import::pick_preview(&fx.mgr.transfers(), &fx.ws, fx.d(), database_of(&fx), target)
            .await
            .unwrap();
        let mapping: Vec<(&str, usize)> = ["id", "name", "qty", "note", "data"]
            .into_iter()
            .enumerate()
            .map(|(i, c)| (c, i))
            .collect();
        let last = fx.import(&pick.import_id, fx.request("dst", &mapping)).await;
        assert_eq!(finished_rows(k, &last), 4);
        let all = |t: &str| format!("SELECT * FROM {} ORDER BY id", fx.q(t));
        assert_eq!(fx.rows(&all("dst")).await, fx.rows(&all("src")).await, "{k:?}");
    }
}

#[tokio::test]
async fn sql_preview_shows_first_insert() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        create_items(&fx).await;
        let pick = fx.pick_file("items.csv", ITEMS_CSV.as_bytes()).await;
        let req = fx.request("items", &ITEMS_MAPPING);
        let sql = import::sql_preview(&fx.mgr, &fx.ws, &pick.import_id, &req)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(sql.len(), 2, "{k:?}: {sql:?}");
        assert!(sql[0].starts_with("INSERT INTO"), "{k:?}: {}", sql[0]);
        assert!(sql[0].contains("'apple, red'"), "{k:?}: {}", sql[0]);
        assert!(!sql[0].contains("two"), "{k:?}: the first row only");
        assert_eq!(sql[1], "-- and the other rows of items.csv in the same transaction");
        // Display only: nothing was written.
        assert_eq!(fx.count("items", "1 = 1").await, 0, "{k:?}");
    }
}

/// Refused before anything: an expired or unknown id, another workspace's pick, a view, an
/// unknown table, a mapping the table or the file cannot take.
#[tokio::test]
async fn expired_pick_is_not_found() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        fx.run(&format!("CREATE VIEW {} AS SELECT id FROM {}", fx.q("v"), fx.q("nums")))
            .await;
        let req = fx.request("nums", &[("id", 0), ("label", 1)]);
        let not_found = |e: AppError| {
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::NotFound, PICK_EXPIRED), "{k:?}");
        };
        not_found(fx.start(&fx.ws, "unknown", req.clone(), true).await.err().unwrap());
        not_found(import::sql_preview(&fx.mgr, &fx.ws, "unknown", &req).await.unwrap_err());
        // Another workspace's pick (another window's, for the window guard).
        let prod = fx.open_prod().await;
        let theirs = fx.pick_for(&prod, "nums.csv", b"id,label\n1,a\n").await;
        not_found(fx.start(&fx.ws, &theirs.import_id, req.clone(), true).await.err().unwrap());
        not_found(
            import::preview_again(&fx.mgr.transfers(), &fx.ws, fx.d(), &theirs.import_id, utf8_commas())
                .await
                .unwrap_err(),
        );
        import::discard(&fx.mgr.transfers(), &fx.ws, &theirs.import_id);
        import::preview_again(&fx.mgr.transfers(), &prod, fx.d(), &theirs.import_id, utf8_commas())
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        // A discarded pick is gone.
        let mine = fx.pick_file("nums.csv", b"id,label\n1,a\n").await;
        import::discard(&fx.mgr.transfers(), &fx.ws, &mine.import_id);
        not_found(fx.start(&fx.ws, &mine.import_id, req.clone(), true).await.err().unwrap());
        // Refusals of the request, before any job.
        let mine = fx.pick_file("nums.csv", b"id,label\n1,a\n").await;
        let view = fx
            .start(&fx.ws, &mine.import_id, fx.request("v", &[("id", 0)]), true)
            .await
            .err()
            .unwrap();
        assert_eq!((view.kind, view.message.as_str()), (ErrorKind::Invalid, VIEW_TARGET), "{k:?}");
        let unknown = fx
            .start(&fx.ws, &mine.import_id, fx.request("nope", &[("id", 0)]), true)
            .await
            .err()
            .unwrap();
        assert_ne!(unknown.kind, ErrorKind::Invalid, "{k:?}: {unknown:?}");
        let beyond = fx
            .start(&fx.ws, &mine.import_id, fx.request("nums", &[("id", 2)]), true)
            .await
            .err()
            .unwrap();
        assert_eq!(beyond.message, "field 3 is beyond the file's 2 fields", "{k:?}");
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
        assert_eq!(fx.count("nums", "1 = 1").await, 0, "{k:?}");
    }
}

// ---------------------------------------------------------------------------------------
// Task 13: a new table
// ---------------------------------------------------------------------------------------

const PEOPLE_CSV: &str = "name,qty,big,price,day,at\n\
Ann,1,3000000000,12.50,2024-02-29,2024-01-01 10:00:00\n\
Bob,\\N,-4,-3.25,2024-03-01,2024-01-02 11:30:00.5\n";

impl Fx {
    /// A request for the new table `table`: every field of the file under `names`, with
    /// `types`.
    fn new_request(&self, table: &str, names: &[&str], types: &[String], id_column: bool) -> ImportRequest {
        ImportRequest {
            options: utf8_commas(),
            null_text: "\\N".into(),
            target: ImportTarget::New {
                object: self.obj(table),
                columns: names
                    .iter()
                    .zip(types)
                    .map(|(n, t)| NewColumn { name: (*n).into(), type_sql: t.clone() })
                    .collect(),
                id_column,
            },
            mapping: names
                .iter()
                .enumerate()
                .map(|(i, n)| ColumnMapping { column: (*n).into(), field: i })
                .collect(),
        }
    }

    async fn exists(&self, table: &str) -> bool {
        match self.raw.table_info(&self.obj(table)).await {
            Ok(_) => true,
            Err(e) if e.kind == ErrorKind::NotFound => false,
            Err(e) => panic!("{:?}: {e:?}", self.kind),
        }
    }
}

const PEOPLE: [&str; 6] = ["name", "qty", "big", "price", "day", "at"];

#[tokio::test]
async fn import_into_new_table_creates_and_fills() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let pick = fx.pick_file("people.csv", PEOPLE_CSV.as_bytes()).await;
        let expected: Vec<&str> = match k {
            DriverKind::Postgres => vec!["text", "integer", "bigint", "numeric", "date", "timestamp"],
            DriverKind::Sqlite => vec!["TEXT", "INTEGER", "INTEGER", "NUMERIC", "TEXT", "TEXT"],
            _ => vec!["LONGTEXT", "INT", "BIGINT", "DECIMAL(4,2)", "DATE", "DATETIME(6)"],
        };
        assert_eq!(pick.preview.inferred, expected, "{k:?}");
        let req = fx.new_request("people", &PEOPLE, &pick.preview.inferred, false);
        let sql = import::sql_preview(&fx.mgr, &fx.ws, &pick.import_id, &req)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(sql[0].starts_with("CREATE TABLE"), "{k:?}: {sql:?}");
        assert_eq!(sql.iter().any(|l| l.contains("DROP TABLE")), fx.mysql(), "{k:?}: {sql:?}");
        assert!(!fx.exists("people").await, "{k:?}: the preview creates nothing");
        let last = fx.import(&pick.import_id, req).await;
        assert_eq!(finished_rows(k, &last), 2, "{k:?}");
        let t = fx.q("people");
        assert_eq!(
            fx.rows(&format!("SELECT name, qty, big FROM {t} ORDER BY name")).await,
            vec![
                vec![Some("Ann".into()), Some("1".into()), Some("3000000000".into())],
                vec![Some("Bob".into()), None, Some("-4".into())],
            ],
            "{k:?}"
        );
        for cond in ["price = 12.5 AND day = '2024-02-29'", "price = -3.25 AND qty IS NULL"] {
            assert_eq!(fx.count("people", cond).await, 1, "{k:?}: {cond}");
        }
        let info = fx.raw.table_info(&fx.obj("people")).await.unwrap();
        let types: Vec<String> = info.columns.iter().map(|c| c.type_name.to_lowercase()).collect();
        assert_eq!(types.len(), 6, "{k:?}");
        assert!(types[1].contains("int"), "{k:?}: {types:?}");
        assert_eq!(info.row_key, None, "{k:?}: no id column asked");
    }
}

#[tokio::test]
async fn id_column_makes_the_table_editable() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let pick = fx.pick_file("people.csv", PEOPLE_CSV.as_bytes()).await;
        let text = fx.pick("text", "LONGTEXT", "TEXT").to_string();
        let req = fx.new_request("people", &PEOPLE, &vec![text; 6], true);
        assert_eq!(finished_rows(k, &fx.import(&pick.import_id, req).await), 2, "{k:?}");
        let info = fx.raw.table_info(&fx.obj("people")).await.unwrap();
        assert_eq!(info.row_key, Some(vec!["id".to_string()]), "{k:?}");
        assert_eq!(info.columns[0].name, "id", "{k:?}");
        assert_eq!(fx.count("people", "id IS NOT NULL").await, 2, "{k:?}");
        // All text: the values exactly as written.
        assert_eq!(fx.count("people", "price = '12.50'").await, 1, "{k:?}");
    }
}

#[tokio::test]
async fn new_table_rolled_back_on_error() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let int = fx.pick("integer", "INT", "INTEGER").to_string();
        let text = fx.pick("text", "LONGTEXT", "TEXT").to_string();
        // A record the reader refuses (one field too many), on every engine.
        let pick = fx.pick_file("bad.csv", b"a,b\n1,x\n2,y\n3,z,extra\n").await;
        let req = fx.new_request("bad", &["a", "b"], &[int.clone(), text.clone()], true);
        let (line, error) = failure(k, fx.import(&pick.import_id, req).await);
        assert_eq!(line, Some(4), "{k:?}: {error:?}");
        assert!(!fx.exists("bad").await, "{k:?}: the new table is gone");
        assert_eq!(error.message.contains("was dropped"), fx.mysql(), "{k:?}: {}", error.message);
        if fx.params.is_none() {
            continue;
        }
        // A value the database refuses, after a full batch was written.
        let mut csv = String::from("a,b\n");
        for i in 1..=600 {
            csv.push_str(&format!("{i},row\n"));
        }
        csv.push_str("3000000000,row\n");
        let pick = fx.pick_file("big.csv", csv.as_bytes()).await;
        let req = fx.new_request("big", &["a", "b"], &[int.clone(), text.clone()], false);
        let (line, error) = failure(k, fx.import(&pick.import_id, req).await);
        assert_eq!(line, Some(602), "{k:?}: {error:?}");
        assert!(!fx.exists("big").await, "{k:?}: the new table is gone");
        // The name is free again: a retry with a wider type works.
        let req = fx.new_request("big", &["a", "b"], &[fx.pick("bigint", "BIGINT", "").to_string(), text.clone()], false);
        assert_eq!(finished_rows(k, &fx.import(&pick.import_id, req).await), 601, "{k:?}");
    }
}

#[tokio::test]
async fn existing_name_is_refused() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        fx.create_nums().await;
        fx.run(&format!("INSERT INTO {} (id, label) VALUES (7, 'kept')", fx.q("nums"))).await;
        fx.run(&format!("CREATE VIEW {} AS SELECT id FROM {}", fx.q("v"), fx.q("nums"))).await;
        let pick = fx.pick_file("nums.csv", b"id,label\n1,a\n").await;
        let text = fx.pick("text", "LONGTEXT", "TEXT").to_string();
        for name in ["nums", "v"] {
            let req = fx.new_request(name, &["id", "label"], &[text.clone(), text.clone()], false);
            let e = import::sql_preview(&fx.mgr, &fx.ws, &pick.import_id, &req).await.unwrap_err();
            assert_eq!((e.kind, e.message.clone()), (ErrorKind::Invalid, format!("table {name} already exists")), "{k:?}");
            let e = fx.start(&fx.ws, &pick.import_id, req, true).await.err().unwrap_or_else(|| panic!("{k:?}: refused"));
            assert_eq!(e.message, format!("table {name} already exists"), "{k:?}");
        }
        assert_eq!(fx.mgr.transfers().running(&fx.ws), 0, "{k:?}");
        assert_eq!(
            fx.rows(&format!("SELECT id, label FROM {}", fx.q("nums"))).await,
            vec![vec![Some("7".into()), Some("kept".into())]],
            "{k:?}: no append, no replace"
        );
    }
}

#[tokio::test]
async fn new_table_needs_confirmation_on_prod() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let prod = fx.open_prod().await;
        let pick = fx.pick_for(&prod, "p.csv", b"a\n1\n").await;
        let text = fx.pick("text", "LONGTEXT", "TEXT").to_string();
        let req = fx.new_request("p", &["a"], &[text], false);
        let e = fx.start(&prod, &pick.import_id, req.clone(), false).await.err().unwrap_or_else(|| panic!("{k:?}: asks"));
        assert_eq!(e.kind, ErrorKind::ConfirmationRequired, "{k:?}");
        assert!(!fx.exists("p").await, "{k:?}: nothing created before the confirmation");
        let sql = import::sql_preview(&fx.mgr, &prod, &pick.import_id, &req).await.unwrap();
        assert!(sql[0].starts_with("CREATE TABLE"), "{k:?}: the confirmation shows the DDL");
        let (_, mut rx) = fx.start(&prod, &pick.import_id, req, true).await.unwrap();
        assert_eq!(finished_rows(k, &final_event(k, &mut rx).await), 1, "{k:?}");
        assert!(fx.exists("p").await, "{k:?}");
    }
}

#[tokio::test]
async fn hostile_names_are_quoted_or_refused() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let text = fx.pick("text", "LONGTEXT", "TEXT").to_string();
        let table = "we\"ird`b[r]ack'; DROP TABLE x;--";
        let cols = ["\"", "`", "select", "a]b", "it's"];
        let pick = fx.pick_file("h.csv", b"h1,h2,h3,h4,h5\n1,2,3,4,5\n").await;
        let req = fx.new_request(table, &cols, &vec![text.clone(); 5], false);
        assert_eq!(finished_rows(k, &fx.import(&pick.import_id, req).await), 1, "{k:?}");
        let info = fx.raw.table_info(&fx.obj(table)).await.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(info.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), cols, "{k:?}");
        // Refused before anything: NUL, a name PostgreSQL would cut, a type that is not one.
        let pick = fx.pick_file("h2.csv", b"a\n1\n").await;
        for (name, col, ty) in [
            ("t\0x", "a", text.as_str()),
            ("t", "a\0", text.as_str()),
            (&"x".repeat(256) as &str, "a", text.as_str()),
            ("t", "a", "int DEFAULT 1"),
            ("t", "a", "int) AS SELECT 1"),
        ] {
            let req = fx.new_request(name, &[col], &[ty.to_string()], false);
            let e = fx.start(&fx.ws, &pick.import_id, req, false).await.err().unwrap_or_else(|| panic!("{k:?}: refused"));
            assert_eq!(e.kind, ErrorKind::Invalid, "{k:?}: {name:.20} {col} {ty}: {e:?}");
        }
        assert!(!fx.exists("t").await, "{k:?}");
    }
}
