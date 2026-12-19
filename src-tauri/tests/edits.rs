//! Row changes end to end on every engine: `SessionManager::changes_preview_on`,
//! `changes_apply_on` (one transaction on the browse connection, exactly-one-row guard;
//! the database and target a tab was opened on, #725 / #768),
//! `cell_value`, read back through `table_page`.
//!
//! Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB database, SQLite
//! file) through a separate setup connection; schemas are dropped at the end, even when an
//! assertion fails.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::ddl::{AlterOp, ColumnPatch, StructurePreview, TableAction};
use tablemax_lib::driver::dml::{
    ApplyOutcome, EditValue, RowChange, RowKey, SERVER_CHANGED, SERVER_RESTARTED, SKIPPED_ROW, STALE_ROW,
    TABLE_REPLACED, DATABASE_STRUCTURE_CHANGED, TableGuard, bind_server, build_change, build_probe,
    render_preview, restart_bound_identity_of, server_part,
};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::{connect_postgres, connect_postgres_without_control_data};
use tablemax_lib::driver::query::{Filter, FilterCombine, FilterOp, SqlParam, Statement};
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, ObjectRef, PageRequest, ResultSet, RowCount, Session,
};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::manager::{SessionManager, TabPlace};
use tablemax_lib::manager::{
    COMMIT_ALREADY_RUNNING, DATABASE_CHANGED_DURING_READ, RECONNECT_DURING_COMMIT, SWITCH_RUNNING,
    TAB_ON_OTHER_DATABASE, TAB_ON_OTHER_TARGET, TABLE_NOT_IDENTIFIED,
};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::{CellValue, EXACT_COUNT_THRESHOLD};

const WAIT: Duration = Duration::from_secs(20);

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
    /// Setup connection (DDL, seeding, concurrent writes by "someone else").
    raw: Arc<dyn Session>,
    /// Where `raw` connects (a server engine), for more connections.
    params: Option<ConnectParams>,
    schema: String,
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
        name: "edits".into(),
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

async fn pg_fixture(url: &str) -> Fx {
    let params = params_from_url(url, DriverKind::Postgres);
    let raw = connect_postgres(&params).await.unwrap();
    let schema = unique_schema();
    raw.execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let ws = open(
        &mgr,
        config(DriverKind::Postgres, Some(&params), None),
        params.password.clone(),
    )
    .await;
    Fx {
        kind: DriverKind::Postgres,
        mgr,
        ws,
        raw,
        params: Some(params.clone()),
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
        }),
        schema,
        _dir: dir,
    }
}

async fn mysql_fixture(url: &str, kind: DriverKind) -> Fx {
    let params = params_from_url(url, kind);
    let raw = connect_mysql(&params).await.unwrap();
    let schema = unique_schema();
    raw.execute(&format!(
        "CREATE DATABASE `{schema}` CHARACTER SET utf8mb4 COLLATE utf8mb4_bin"
    ))
    .await
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let ws = open(
        &mgr,
        config(kind, Some(&params), None),
        params.password.clone(),
    )
    .await;
    Fx {
        kind,
        mgr,
        ws,
        raw,
        params: Some(params.clone()),
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP DATABASE IF EXISTS `{schema}`"),
        }),
        schema,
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
        params: None,
        schema: "main".into(),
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
        out.push(pg_fixture(&url).await);
    }
    for (url, kind) in mysql_targets() {
        out.push(mysql_fixture(&url, kind).await);
    }
    out.push(sqlite_fixture().await);
    out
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
        match self.d() {
            Dialect::Postgres => pg,
            Dialect::MySql => my,
            Dialect::Sqlite => lite,
            Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
            Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
        }
    }

    async fn run(&self, sql: &str) {
        self.raw
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{:?} {sql}: {e:?}", self.kind));
    }

    /// The table's first page through the manager (ordered by the row key).
    async fn page(&self, name: &str) -> ResultSet {
        self.mgr
            .table_page(
                &self.ws,
                &PageRequest {
                    object: self.obj(name),
                    limit: 300,
                    offset: 0,
                    sort: None,
                    filters: vec![],
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap_or_else(|e| panic!("{:?} page {name}: {e:?}", self.kind))
    }

    async fn apply(&self, name: &str, changes: Vec<RowChange>) -> ApplyOutcome {
        self.mgr
            .changes_apply(&self.ws, &self.obj(name), &changes, false)
            .await
            .unwrap_or_else(|e| panic!("{:?} apply {name}: {e:?}", self.kind))
    }

    /// Applies and asserts every change went through.
    async fn apply_ok(&self, name: &str, changes: Vec<RowChange>) {
        let o = self.apply(name, changes).await;
        assert!(o.applied, "{:?}: {o:?}", self.kind);
    }

    fn edit(&self, c: &CellValue) -> EditValue {
        match c {
            CellValue::Null => EditValue::Null,
            CellValue::Bool(b) => EditValue::Text(
                match (self.d(), b) {
                    (Dialect::Postgres, true) => "true",
                    (Dialect::Postgres, false) => "false",
                    (_, true) => "1",
                    (_, false) => "0",
                }
                .into(),
            ),
            CellValue::Int(i) => EditValue::Text(i.to_string()),
            CellValue::Float(f) => EditValue::Text(f.to_string()),
            CellValue::BigInt(s)
            | CellValue::Decimal(s)
            | CellValue::Text(s)
            | CellValue::Json(s)
            | CellValue::Temporal(s) => EditValue::Text(s.clone()),
            other => panic!("not editable as text: {other:?}"),
        }
    }
}

/// The identity a table tab reading `obj` now binds (`TableInfo::identity`, #791).
async fn identity(mgr: &SessionManager, ws: &str, obj: &ObjectRef) -> Option<String> {
    mgr.table_info(ws, obj).await.unwrap().identity.clone()
}

fn col(rs: &ResultSet, name: &str) -> usize {
    rs.columns
        .iter()
        .position(|c| c.name == name)
        .unwrap_or_else(|| panic!("no column {name}"))
}

fn cell(rs: &ResultSet, row: usize, name: &str) -> CellValue {
    rs.rows[row][col(rs, name)].clone()
}

/// The row key of page row `row`, from the loaded values (as the grid does).
fn key(rs: &ResultSet, row: usize, cols: &[&str]) -> RowKey {
    RowKey(
        cols.iter()
            .map(|c| (c.to_string(), cell(rs, row, c)))
            .collect(),
    )
}

fn text(s: &str) -> EditValue {
    EditValue::Text(s.into())
}

fn set(pairs: &[(&str, EditValue)]) -> Vec<(String, EditValue)> {
    pairs
        .iter()
        .map(|(c, v)| (c.to_string(), v.clone()))
        .collect()
}

fn update(key: RowKey, pairs: &[(&str, EditValue)]) -> RowChange {
    RowChange::Update {
        key,
        set: set(pairs),
    }
}

fn int_key(id: i64) -> RowKey {
    RowKey(vec![("id".into(), CellValue::Int(id))])
}

fn as_str(c: &CellValue) -> &str {
    match c {
        CellValue::Text(s)
        | CellValue::Temporal(s)
        | CellValue::Json(s)
        | CellValue::Decimal(s)
        | CellValue::BigInt(s) => s,
        other => panic!("not textual: {other:?}"),
    }
}

fn int(c: &CellValue) -> i64 {
    match c {
        CellValue::Int(n) => *n,
        other => panic!("not an int: {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn edits_round_trip_types() {
    for fx in all_fixtures().await {
        let t = fx.q("typed");
        let extra = fx.pick("u uuid", "e enum('small','large')", "x TEXT");
        let ddl = fx.pick(
            "id integer PRIMARY KEY, num numeric(12,2), big bigint, flag boolean, doc json, \
             d date, ts timestamp, note text",
            "id int PRIMARY KEY, num decimal(12,2), big bigint, flag boolean, doc json, \
             d date, ts datetime, note text",
            "id INTEGER PRIMARY KEY, num NUMERIC, big INTEGER, flag BOOLEAN, doc TEXT, \
             d DATE, ts DATETIME, note TEXT",
        );
        fx.run(&format!("CREATE TABLE {t} ({ddl}, {extra})")).await;
        fx.run(&format!("INSERT INTO {t} (id) VALUES (1)")).await;
        let note = "l'été ☕ \"q\" \\ fin";
        let flag = fx.pick("true", "1", "1");
        let (extra_col, extra_val) = match fx.d() {
            Dialect::Postgres => ("u", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11"),
            Dialect::MySql => ("e", "large"),
            Dialect::Sqlite => ("x", "plain"),
            Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
            Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
        };
        let rs = fx.page("typed").await;
        fx.apply_ok(
            "typed",
            vec![update(
                key(&rs, 0, &["id"]),
                &[
                    ("num", text("12.30")),
                    ("big", text("9007199254740993")),
                    ("flag", text(flag)),
                    ("doc", text(r#"{"a":[1,2]}"#)),
                    ("d", text("2024-02-29")),
                    ("ts", text("2024-02-29 13:45:01")),
                    (extra_col, text(extra_val)),
                    ("note", text(note)),
                ],
            )],
        )
        .await;
        let rs = fx.page("typed").await;
        let k = fx.kind;
        match fx.d() {
            // NUMERIC affinity: SQLite keeps a number, not the decimal text.
            Dialect::Sqlite => assert_eq!(cell(&rs, 0, "num"), CellValue::Float(12.3), "{k:?}"),
            _ => assert_eq!(
                cell(&rs, 0, "num"),
                CellValue::Decimal("12.30".into()),
                "{k:?}"
            ),
        }
        assert_eq!(
            cell(&rs, 0, "big"),
            CellValue::BigInt("9007199254740993".into()),
            "{k:?}"
        );
        match fx.d() {
            Dialect::Postgres => assert_eq!(cell(&rs, 0, "flag"), CellValue::Bool(true)),
            _ => assert_eq!(cell(&rs, 0, "flag"), CellValue::Int(1), "{k:?}"),
        }
        let doc: serde_json::Value = serde_json::from_str(as_str(&cell(&rs, 0, "doc"))).unwrap();
        assert_eq!(doc, serde_json::json!({"a": [1, 2]}), "{k:?}");
        assert_eq!(as_str(&cell(&rs, 0, "d")), "2024-02-29", "{k:?}");
        assert_eq!(as_str(&cell(&rs, 0, "ts")), "2024-02-29 13:45:01", "{k:?}");
        assert_eq!(
            cell(&rs, 0, extra_col),
            CellValue::Text(extra_val.into()),
            "{k:?}"
        );
        assert_eq!(cell(&rs, 0, "note"), CellValue::Text(note.into()), "{k:?}");

        // A composite key made of loaded text/uuid and date values finds its row.
        let kt = fx.q("keyed");
        let code = fx.pick("uuid", "varchar(40)", "TEXT");
        fx.run(&format!(
            "CREATE TABLE {kt} (code {code}, day date, v int, PRIMARY KEY (code, day))"
        ))
        .await;
        fx.run(&format!(
            "INSERT INTO {kt} VALUES ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2024-01-02', 1), \
             ('a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '2024-01-03', 2)"
        ))
        .await;
        let rs = fx.page("keyed").await;
        fx.apply_ok(
            "keyed",
            vec![update(key(&rs, 1, &["code", "day"]), &[("v", text("20"))])],
        )
        .await;
        let rs = fx.page("keyed").await;
        assert_eq!(
            (int(&cell(&rs, 0, "v")), int(&cell(&rs, 1, "v"))),
            (1, 20),
            "{k:?}"
        );
    }
}

#[tokio::test]
async fn null_empty_and_default() {
    for fx in all_fixtures().await {
        let t = fx.q("nd");
        let ddl = fx.pick(
            "id serial PRIMARY KEY, a text, b text NOT NULL DEFAULT 'dflt', c integer DEFAULT 7",
            "id int AUTO_INCREMENT PRIMARY KEY, a text, b varchar(20) NOT NULL DEFAULT 'dflt', \
             c int DEFAULT 7",
            "id INTEGER PRIMARY KEY, a TEXT, b TEXT NOT NULL DEFAULT 'dflt', c INTEGER DEFAULT 7",
        );
        fx.run(&format!("CREATE TABLE {t} ({ddl})")).await;
        let k = fx.kind;
        fx.apply_ok(
            "nd",
            vec![
                RowChange::Insert {
                    values: set(&[
                        ("id", EditValue::Default),
                        ("a", EditValue::Null),
                        ("b", EditValue::Default),
                        ("c", EditValue::Default),
                    ]),
                },
                RowChange::Insert {
                    values: set(&[("a", text(""))]),
                },
                // Every column left to its default.
                RowChange::Insert { values: vec![] },
            ],
        )
        .await;
        let rs = fx.page("nd").await;
        assert_eq!(rs.rows.len(), 3, "{k:?}");
        for row in 0..3 {
            assert_eq!(cell(&rs, row, "b"), CellValue::Text("dflt".into()), "{k:?}");
            assert_eq!(cell(&rs, row, "c"), CellValue::Int(7), "{k:?}");
        }
        assert_eq!(cell(&rs, 0, "a"), CellValue::Null, "{k:?}");
        assert_eq!(cell(&rs, 1, "a"), CellValue::Text("".into()), "{k:?}");
        assert_eq!(cell(&rs, 2, "a"), CellValue::Null, "{k:?}");

        // Empty text stays empty text, NULL stays NULL.
        fx.apply_ok(
            "nd",
            vec![
                update(key(&rs, 0, &["id"]), &[("a", text(""))]),
                update(key(&rs, 1, &["id"]), &[("a", EditValue::Null)]),
            ],
        )
        .await;
        let rs = fx.page("nd").await;
        assert_eq!(cell(&rs, 0, "a"), CellValue::Text("".into()), "{k:?}");
        assert_eq!(cell(&rs, 1, "a"), CellValue::Null, "{k:?}");
    }
}

#[tokio::test]
async fn default_in_an_update() {
    for fx in all_fixtures().await {
        let t = fx.q("ud");
        // SQLite keeps a default's text as written, a comment included: it must not reach
        // the rest of the UPDATE. A default written as one identifier (quoted or bare) is a
        // string to SQLite, never a column: "s" is not the column s, "a" not the column a.
        let ddl = fx.pick(
            "id int PRIMARY KEY, a text, b varchar(20) NOT NULL DEFAULT 'dflt', c int DEFAULT 7, \
             e int DEFAULT (2 * 3)",
            "id int PRIMARY KEY, a text, b varchar(20) NOT NULL DEFAULT 'dflt', c int DEFAULT 7, \
             e int DEFAULT (2 * 3)",
            "id INTEGER PRIMARY KEY, a TEXT, b TEXT NOT NULL DEFAULT 'dflt', c INTEGER DEFAULT 7, \
             e INTEGER DEFAULT (2 * 3 -- six\n), s TEXT DEFAULT \"s\", g TEXT DEFAULT hello, \
             h TEXT DEFAULT \"a\"",
        );
        let sqlite = fx.d() == Dialect::Sqlite;
        fx.run(&format!("CREATE TABLE {t} ({ddl})")).await;
        fx.run(&format!(
            "INSERT INTO {t} (id, a, b, c, e) VALUES (1, 'x', 'y', 1, 1), (2, 'x', 'y', 1, 1)"
        ))
        .await;
        if sqlite {
            fx.run(&format!("UPDATE {t} SET s = 'old s', g = 'old g', h = 'old h'"))
                .await;
        }
        let k = fx.kind;
        let all_default = || {
            let mut cols = vec!["a", "b", "c", "e"];
            if sqlite {
                cols.extend(["s", "g", "h"]);
            }
            let pairs: Vec<(&str, EditValue)> =
                cols.into_iter().map(|c| (c, EditValue::Default)).collect();
            update(int_key(1), &pairs)
        };
        let preview = fx
            .mgr
            .changes_preview(&fx.ws, &fx.obj("ud"), &[all_default()])
            .await
            .unwrap();
        let shown = fx.pick("= DEFAULT", "= DEFAULT", "= ('dflt')");
        assert!(preview[0].contains(shown), "{k:?} {}", preview[0]);

        fx.apply_ok("ud", vec![all_default()]).await;
        let rs = fx.page("ud").await;
        // A column without a default gets NULL, the others their default; row 2 is untouched.
        assert_eq!(cell(&rs, 0, "a"), CellValue::Null, "{k:?}");
        assert_eq!(cell(&rs, 0, "b"), CellValue::Text("dflt".into()), "{k:?}");
        assert_eq!(int(&cell(&rs, 0, "c")), 7, "{k:?}");
        assert_eq!(int(&cell(&rs, 0, "e")), 6, "{k:?}");
        assert_eq!(cell(&rs, 1, "a"), CellValue::Text("x".into()), "{k:?}");
        assert_eq!(cell(&rs, 1, "b"), CellValue::Text("y".into()), "{k:?}");
        assert_eq!(int(&cell(&rs, 1, "e")), 1, "{k:?}");
        if sqlite {
            assert_eq!(cell(&rs, 0, "s"), CellValue::Text("s".into()));
            assert_eq!(cell(&rs, 0, "g"), CellValue::Text("hello".into()));
            assert_eq!(cell(&rs, 0, "h"), CellValue::Text("a".into()));
            assert_eq!(cell(&rs, 1, "s"), CellValue::Text("old s".into()));
        }
    }
}

#[tokio::test]
async fn insert_delete_duplicate() {
    for fx in all_fixtures().await {
        let t = fx.q("dup");
        let ddl = fx.pick(
            "id integer GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, name text, \
             shout text GENERATED ALWAYS AS (upper(name)) STORED",
            "id int AUTO_INCREMENT PRIMARY KEY, name varchar(50), \
             shout varchar(50) GENERATED ALWAYS AS (upper(name)) STORED",
            "id INTEGER PRIMARY KEY, name TEXT, \
             shout TEXT GENERATED ALWAYS AS (upper(name)) VIRTUAL",
        );
        fx.run(&format!("CREATE TABLE {t} ({ddl})")).await;
        let k = fx.kind;
        fx.apply_ok(
            "dup",
            vec![RowChange::Insert {
                values: set(&[("id", EditValue::Default), ("name", text("x"))]),
            }],
        )
        .await;
        let rs = fx.page("dup").await;
        assert_eq!(rs.rows.len(), 1, "{k:?}");
        let first = int(&cell(&rs, 0, "id"));
        assert_eq!(cell(&rs, 0, "shout"), CellValue::Text("X".into()), "{k:?}");

        // Duplicate: the row's values without its auto-increment and generated columns.
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("dup")).await.unwrap();
        let values: Vec<(String, EditValue)> = info
            .columns
            .iter()
            .filter(|c| !c.auto_increment && !c.generated)
            .map(|c| (c.name.clone(), fx.edit(&cell(&rs, 0, &c.name))))
            .collect();
        assert_eq!(values, set(&[("name", text("x"))]), "{k:?}");
        fx.apply_ok("dup", vec![RowChange::Insert { values }]).await;
        let rs = fx.page("dup").await;
        assert_eq!(rs.rows.len(), 2, "{k:?}");
        let second = int(&cell(&rs, 1, "id"));
        assert_ne!(first, second, "{k:?}");
        assert_eq!(cell(&rs, 1, "name"), CellValue::Text("x".into()), "{k:?}");
        assert_eq!(cell(&rs, 1, "shout"), CellValue::Text("X".into()), "{k:?}");

        let o = fx
            .apply(
                "dup",
                vec![RowChange::Delete {
                    key: key(&rs, 0, &["id"]),
                }],
            )
            .await;
        assert!(o.applied, "{k:?}: {o:?}");
        assert_eq!(o.affected, vec![1], "{k:?}");
        let rs = fx.page("dup").await;
        assert_eq!(rs.rows.len(), 1, "{k:?}");
        assert_eq!(int(&cell(&rs, 0, "id")), second, "{k:?}");
    }
}

#[tokio::test]
async fn stale_row_rolls_back_everything() {
    for fx in all_fixtures().await {
        let t = fx.q("s");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, v varchar(20))"
        ))
        .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')"))
            .await;
        let rs = fx.page("s").await;
        // Someone else deletes row 2 after the grid loaded it.
        fx.run(&format!("DELETE FROM {t} WHERE id = 2")).await;
        let o = fx
            .apply(
                "s",
                vec![
                    update(key(&rs, 0, &["id"]), &[("v", text("changed"))]),
                    update(key(&rs, 1, &["id"]), &[("v", text("x"))]),
                ],
            )
            .await;
        let k = fx.kind;
        assert!(!o.applied, "{k:?}");
        assert_eq!(o.failed_index, Some(1), "{k:?}");
        assert_eq!(o.affected, vec![1, 0], "{k:?}");
        let e = o.error.expect("error");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Query, STALE_ROW),
            "{k:?}"
        );
        let rs = fx.page("s").await;
        assert_eq!(rs.rows.len(), 1, "{k:?}");
        assert_eq!(cell(&rs, 0, "v"), CellValue::Text("a".into()), "{k:?}");

        // A delete of the vanished row is stale too.
        let o = fx
            .apply("s", vec![RowChange::Delete { key: int_key(2) }])
            .await;
        assert_eq!(
            (o.applied, o.failed_index, o.error.map(|e| e.message)),
            (false, Some(0), Some(STALE_ROW.to_string())),
            "{k:?}"
        );
    }
}

#[tokio::test]
async fn read_only_tables_refuse_changes() {
    for fx in all_fixtures().await {
        let (t, v, n) = (fx.q("base"), fx.q("base_view"), fx.q("nokey"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, a int)"))
            .await;
        fx.run(&format!("CREATE VIEW {v} AS SELECT id, a FROM {t}"))
            .await;
        fx.run(&format!("CREATE TABLE {n} (a int, b int)")).await;
        let k = fx.kind;
        for (name, change) in [
            ("base_view", update(int_key(1), &[("a", text("2"))])),
            (
                "nokey",
                RowChange::Insert {
                    values: set(&[("a", text("1"))]),
                },
            ),
        ] {
            let obj = fx.obj(name);
            let changes = vec![change];
            let e = fx
                .mgr
                .changes_apply(&fx.ws, &obj, &changes, false)
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{k:?} {name}");
            assert!(
                e.message.starts_with("change 0: table is read-only: "),
                "{k:?} {name}: {}",
                e.message
            );
            let e = fx
                .mgr
                .changes_preview(&fx.ws, &obj, &changes)
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{k:?} {name}");
        }
    }
}

#[tokio::test]
async fn preview_renders_literals_and_names_the_bad_change() {
    for fx in all_fixtures().await {
        let t = fx.q("p");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        let obj = fx.obj("p");
        let k = fx.kind;
        let out = fx
            .mgr
            .changes_preview(
                &fx.ws,
                &obj,
                &[
                    update(int_key(1), &[("v", text("it's"))]),
                    RowChange::Delete { key: int_key(2) },
                ],
            )
            .await
            .unwrap();
        assert_eq!(out.len(), 2, "{k:?}");
        assert!(out[0].starts_with("UPDATE "), "{k:?} {}", out[0]);
        assert!(out[0].contains("'it''s'"), "{k:?} {}", out[0]);
        assert!(out[1].starts_with("DELETE FROM "), "{k:?} {}", out[1]);
        assert!(out[1].contains("'2'"), "{k:?} {}", out[1]);

        let changes = [
            RowChange::Delete { key: int_key(1) },
            update(int_key(1), &[("nope", text("1"))]),
        ];
        for e in [
            fx.mgr
                .changes_preview(&fx.ws, &obj, &changes)
                .await
                .unwrap_err(),
            fx.mgr
                .changes_apply(&fx.ws, &obj, &changes, false)
                .await
                .unwrap_err(),
        ] {
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, "change 1: unknown column nope"),
                "{k:?}"
            );
        }
    }
}

#[tokio::test]
async fn editing_long_text_keeps_full_value() {
    for fx in all_fixtures().await {
        let t = fx.q("lt");
        let body_type = fx.pick("text", "longtext", "TEXT");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, body {body_type}, v int)"
        ))
        .await;
        let body = format!("é{}ü", "x".repeat(49_998));
        fx.run(&format!("INSERT INTO {t} VALUES (1, '{body}', 0)"))
            .await;
        let k = fx.kind;
        let rs = fx.page("lt").await;
        assert!(
            matches!(
                cell(&rs, 0, "body"),
                CellValue::LongText { len: 50_000, .. }
            ),
            "{k:?}"
        );
        let obj = fx.obj("lt");
        let full = fx
            .mgr
            .cell_value(&fx.ws, &obj, &key(&rs, 0, &["id"]), "body")
            .await
            .unwrap();
        assert_eq!(full, CellValue::Text(body.clone()), "{k:?}");

        fx.apply_ok(
            "lt",
            vec![update(key(&rs, 0, &["id"]), &[("v", text("1"))])],
        )
        .await;
        let again = fx
            .mgr
            .cell_value(&fx.ws, &obj, &int_key(1), "body")
            .await
            .unwrap();
        assert_eq!(again, CellValue::Text(body), "{k:?}");
        assert_eq!(
            fx.mgr
                .cell_value(&fx.ws, &obj, &int_key(1), "v")
                .await
                .unwrap(),
            CellValue::Int(1),
            "{k:?}"
        );
        let e = fx
            .mgr
            .cell_value(&fx.ws, &obj, &int_key(99), "body")
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{k:?}");

        // Above 16 MiB the value is refused (its size is read first: nothing that large is
        // loaded).
        let huge = match fx.d() {
            Dialect::Postgres => "repeat('a', 17 * 1024 * 1024)",
            Dialect::Sqlite => "replace(hex(zeroblob(17 * 1024 * 1024 / 2)), '0', 'a')",
            Dialect::MySql => "REPEAT('a', 17 * 1024 * 1024)",
            Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
            Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
        };
        if fx.d() == Dialect::MySql {
            // REPEAT gives NULL past max_allowed_packet: MariaDB 11.4 ships 16 MiB (MySQL
            // 8.4: 64 MiB). A session reads the global value when it connects.
            let params = &fx._cleanup.as_ref().expect("server fixture").params;
            let packet = |s: Arc<dyn Session>| async move {
                let rs = s
                    .query(&Statement {
                        sql: "SELECT @@GLOBAL.max_allowed_packet".into(),
                        params: vec![],
                    })
                    .await
                    .unwrap();
                match &rs.rows[0][0] {
                    CellValue::Int(n) => *n,
                    other => as_str(other).parse::<i64>().unwrap(),
                }
            };
            let before = packet(fx.raw.clone()).await;
            if before < 64 * 1024 * 1024 {
                fx.run("SET GLOBAL max_allowed_packet = 67108864").await;
            }
            let big = connect_mysql(params).await.unwrap();
            let inserted = big
                .execute(&format!("INSERT INTO {t} VALUES (2, {huge}, 0)"))
                .await;
            let _ = big.close().await;
            if before < 64 * 1024 * 1024 {
                fx.run(&format!("SET GLOBAL max_allowed_packet = {before}"))
                    .await;
            }
            inserted.unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        } else {
            fx.run(&format!("INSERT INTO {t} VALUES (2, {huge}, 0)"))
                .await;
        }
        let e = fx
            .mgr
            .cell_value(&fx.ws, &obj, &int_key(2), "body")
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "value too large to edit (17 MB)"),
            "{k:?}"
        );
    }
}

#[tokio::test]
async fn mysql_found_rows() {
    for fx in all_fixtures().await {
        let t = fx.q("fr");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 5)")).await;
        // Writing the value the row already has still counts the row (CLIENT_FOUND_ROWS).
        let o = fx
            .apply("fr", vec![update(int_key(1), &[("v", text("5"))])])
            .await;
        assert!(o.applied, "{:?}: {o:?}", fx.kind);
        assert_eq!(o.affected, vec![1], "{:?}", fx.kind);
    }
}

#[tokio::test]
async fn too_long_value_errors_instead_of_truncating() {
    // SQLite does not enforce varchar lengths.
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("vc");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, s varchar(5))"
        ))
        .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'abc')")).await;
        let o = fx
            .apply("vc", vec![update(int_key(1), &[("s", text("abcdefgh"))])])
            .await;
        let k = fx.kind;
        assert!(!o.applied, "{k:?}");
        assert_eq!(o.failed_index, Some(0), "{k:?}");
        assert_eq!(o.error.expect("error").kind, ErrorKind::Query, "{k:?}");
        let rs = fx.page("vc").await;
        assert_eq!(cell(&rs, 0, "s"), CellValue::Text("abc".into()), "{k:?}");
    }
}

#[tokio::test]
async fn schema_change_invalidates_cached_table_info() {
    for fx in all_fixtures().await {
        let t = fx.q("sc");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, v int, w int)"
        ))
        .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1, 1)")).await;
        let obj = fx.obj("sc");
        let k = fx.kind;
        let before = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        assert!(before.column("w").is_some(), "{k:?}");
        fx.run(&format!("ALTER TABLE {t} DROP COLUMN w")).await;
        let changed = fx
            .mgr
            .changes_apply(&fx.ws, &obj, &[update(int_key(1), &[("w", text("2"))])], false)
            .await;
        // An ALTER of the column list reads as another table (#791, PostgreSQL #945).
        let e = changed.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?}");
        let after = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        assert!(after.column("w").is_none(), "{k:?}: cache not invalidated");

        // Other failures keep the cache.
        let o = fx
            .apply("sc", vec![update(int_key(9), &[("v", text("2"))])])
            .await;
        assert!(!o.applied, "{k:?}");
        let kept = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        assert!(Arc::ptr_eq(&after, &kept), "{k:?}");
    }
}

/// The refusal of a commit whose table is not the one the tab read (#791), as the engine
/// says it: SQLite only knows that the database's structure changed.
fn not_the_table(fx: &Fx) -> &'static str {
    if fx.d() == Dialect::Sqlite {
        DATABASE_STRUCTURE_CHANGED
    } else {
        TABLE_REPLACED
    }
}

/// The table's first page through the manager with the identity read with it (#791).
async fn page_identity(fx: &Fx, name: &str) -> Option<String> {
    fx.mgr
        .table_page_keyed(
            &fx.ws,
            &PageRequest {
                object: fx.obj(name),
                limit: 300,
                offset: 0,
                sort: None,
                filters: vec![],
                combine: FilterCombine::And,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{:?} page {name}: {e:?}", fx.kind))
        .table_identity
}

/// #791: a tab's pending changes never reach a table dropped and created again under the
/// same name (an UPDATE / DELETE by a key the new table also has, an INSERT): refused before
/// the safe mode question by the identity read then, and inside the commit's transaction
/// when the metadata the statements are built from still names the old table; nothing
/// written, the cached metadata dropped, and a tab that reads the table again commits. A
/// page carries the identity read with it.
#[tokio::test]
async fn a_table_created_again_under_the_same_name_refuses_the_commit() {
    for fx in all_fixtures().await {
        let (t, k, obj) = (fx.q("re"), fx.kind, fx.obj("re"));
        let create = format!("CREATE TABLE {t} (id int PRIMARY KEY, v varchar(20))");
        fx.run(&create).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'a'), (2, 'b')")).await;
        // The tab reads the table (and its rows) and makes its changes.
        let read = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
        assert_eq!(page_identity(&fx, "re").await.as_deref(), Some(read.as_str()), "{k:?}");
        let page = fx.page("re").await;
        let changes = vec![
            update(key(&page, 0, &["id"]), &[("v", text("x"))]),
            RowChange::Delete {
                key: key(&page, 1, &["id"]),
            },
            RowChange::Insert {
                values: set(&[("id", text("3")), ("v", text("c"))]),
            },
        ];
        // Someone else replaces it: same name, same columns, overlapping keys. MySQL and
        // MariaDB keep `CREATE_TIME` to the second only: a re-creation within the same
        // second with the same columns is the case their identity does not see.
        fx.run(&format!("DROP TABLE {t}")).await;
        if fx.d() == Dialect::MySql {
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        fx.run(&create).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'n1'), (2, 'n2')")).await;
        // The metadata still cached names the old table: built from it, the commit's own
        // transaction refuses (`changes_apply` names the identity of that metadata).
        let e = fx.mgr.changes_apply(&fx.ws, &obj, &changes, false).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?}");
        // The tab's identity: refused before anything, the safe mode question included.
        let e = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &changes, false, Some(&read))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?}");
        let rows = fx.page("re").await;
        let values: Vec<String> = (0..rows.rows.len())
            .map(|r| as_str(&cell(&rows, r, "v")).to_string())
            .collect();
        assert_eq!(values, ["n1", "n2"], "{k:?}: the new table was written");
        // The cached metadata was dropped: read again, it names the new table, as a page does.
        let now = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
        assert_ne!(now, read, "{k:?}");
        assert_eq!(page_identity(&fx, "re").await.as_deref(), Some(now.as_str()), "{k:?}");
        // A tab that read the new table commits into it.
        fx.mgr
            .changes_apply_with_identity(&fx.ws, &obj, &changes, false, Some(&now))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let rows = fx.page("re").await;
        let values: Vec<String> = (0..rows.rows.len())
            .map(|r| as_str(&cell(&rows, r, "v")).to_string())
            .collect();
        assert_eq!(values, ["x", "c"], "{k:?}");

        // Dropped and not created again: refused the same way, at both points.
        let read = identity(&fx.mgr, &fx.ws, &obj).await;
        fx.run(&format!("DROP TABLE {t}")).await;
        let change = [update(int_key(1), &[("v", text("y"))])];
        let e = fx.mgr.changes_apply(&fx.ws, &obj, &change, false).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?}");
        let e = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &change, false, read.as_deref())
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?}");
    }
}

/// `read` with its server part replaced: what a tab bound on another server holds (#790).
fn on_another_server(read: &str) -> String {
    let table = read.split_once('/').expect("a server part").1;
    bind_server(Some("another-server"), table)
}

/// #790: every engine reads a server identity when the browse connection opens, and folds
/// it into the table identity a tab binds. A tab bound on another server (the same saved
/// connection reaching another one: forged here) is refused before the safe mode question,
/// nothing written; the commit's own transaction refuses a guard read on another server
/// too (the session's check, reached directly); the identity read on this server commits.
#[tokio::test]
async fn a_tab_bound_on_another_server_never_commits() {
    for fx in all_fixtures().await {
        let (t, k, obj) = (fx.q("srv"), fx.kind, fx.obj("srv"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let server = fx.raw.server_identity().map(str::to_string);
        assert!(server.as_deref().is_some_and(|s| !s.is_empty()), "{k:?}: no server identity");
        let read = page_identity(&fx, "srv").await.expect("an identity");
        // The browse connection and the setup connection reach the same server.
        assert_eq!(server_part(&read), server.as_deref(), "{k:?}");
        let forged = on_another_server(&read);
        let change = [update(int_key(1), &[("v", text("2"))])];
        let e = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &change, false, Some(&forged))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_CHANGED), "{k:?}");
        assert_eq!(int(&cell(&fx.page("srv").await, 0, "v")), 1, "{k:?}: written");

        // Inside the transaction: the session the commit runs on is not the guard's server.
        let info = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        let stmt = build_change(fx.d(), &info, &change[0]).unwrap();
        let guard = |identity: String| TableGuard {
            object: info.object.clone(),
            identity,
        };
        let e = fx
            .raw
            .apply_guarded(std::slice::from_ref(&stmt), &[true], &[None], &guard(forged.clone()))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_CHANGED), "{k:?}");
        assert_eq!(int(&cell(&fx.page("srv").await, 0, "v")), 1, "{k:?}: written");
        let o = fx
            .raw
            .apply_guarded(std::slice::from_ref(&stmt), &[true], &[None], &guard(read.clone()))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(o.applied, "{k:?}: {o:?}");

        // The tab's own identity, read on this server, commits through the manager.
        let o = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &[update(int_key(1), &[("v", text("3"))])], false, Some(&read))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(o.applied, "{k:?}: {o:?}");
        assert_eq!(int(&cell(&fx.page("srv").await, 0, "v")), 3, "{k:?}");
    }
}

/// #790: the server identity is the server's, not the connection's: a second connection
/// (as after a reconnect) reads the same one on every engine, MariaDB included (its
/// identity names no host).
#[tokio::test]
async fn the_server_identity_is_the_same_on_every_connection_to_one_server() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let again = match (&fx.params, fx.d()) {
            (Some(p), Dialect::Postgres) => connect_postgres(p).await.unwrap(),
            (Some(p), _) => connect_mysql(p).await.unwrap(),
            (None, _) => connect_sqlite(&fx._dir.path().join("t.db")).await.unwrap(),
        };
        let first = fx.raw.server_identity().map(str::to_string);
        assert!(first.is_some(), "{k:?}");
        assert_eq!(again.server_identity(), first.as_deref(), "{k:?}");
        let _ = again.close().await;
    }
}

/// #790: the PostgreSQL fallback (the role may not run `pg_control_system()`): the server's
/// start time and the database's oid, the same on every connection while the server runs;
/// a tab bound before a restart (forged: another start) is refused inside the commit's
/// transaction saying the server restarted or is another one, nothing written.
#[tokio::test]
async fn the_postgres_fallback_identity_refuses_after_a_restart() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let p = fx.params.clone().expect("server params");
        let (s1, s2) = (
            connect_postgres_without_control_data(&p).await.unwrap(),
            connect_postgres_without_control_data(&p).await.unwrap(),
        );
        let fallback = s1.server_identity().expect("a fallback identity").to_string();
        assert_eq!(s2.server_identity(), Some(fallback.as_str()));
        assert_ne!(fx.raw.server_identity(), Some(fallback.as_str()));
        let (t, obj) = (fx.q("rs"), fx.obj("rs"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let info = s1.table_info(&obj).await.unwrap();
        let read = info.identity.clone().expect("an identity");
        assert_eq!(server_part(&read), Some(fallback.as_str()));
        let stmt = build_change(fx.d(), &info, &update(int_key(1), &[("v", text("2"))])).unwrap();
        let table = read.split_once('/').unwrap().1;
        let before_restart = bind_server(Some(&restart_bound_identity_of("an earlier start")), table);
        let guard = |identity: String| TableGuard {
            object: info.object.clone(),
            identity,
        };
        let e = s1
            .apply_guarded(std::slice::from_ref(&stmt), &[true], &[None], &guard(before_restart))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_RESTARTED));
        assert_eq!(int(&cell(&fx.page("rs").await, 0, "v")), 1, "written");
        let o = s2
            .apply_guarded(std::slice::from_ref(&stmt), &[true], &[None], &guard(read))
            .await
            .unwrap();
        assert!(o.applied, "{o:?}");
        let _ = s1.close().await;
        let _ = s2.close().await;
    }
}

/// #790: a SQLite file replaced by another one at the same path (same table, same schema
/// version) refuses a tab's commit, nothing written to either file: on the session still
/// open on the old file (the file at the path is read again inside the transaction), and
/// after a reconnect opened the new file. A tab that reads the new file commits into it.
#[tokio::test]
async fn a_sqlite_file_replaced_at_the_same_path_refuses_the_commit() {
    let fx = sqlite_fixture().await;
    let obj = fx.obj("f");
    let create = "CREATE TABLE f (id int PRIMARY KEY, v int)";
    fx.run(create).await;
    fx.run("INSERT INTO f VALUES (1, 1)").await;
    let read = page_identity(&fx, "f").await.expect("an identity");
    // Another file, the same schema (its schema cookie is the same too), put at the path.
    let path = fx._dir.path().join("t.db");
    let other = fx._dir.path().join("other.db");
    {
        let c = rusqlite::Connection::open(&other).unwrap();
        c.execute_batch(&format!("{create}; INSERT INTO f VALUES (1, 100);"))
            .unwrap();
    }
    std::fs::rename(&other, &path).unwrap();
    let change = [update(int_key(1), &[("v", text("2"))])];
    let e = fx
        .mgr
        .changes_apply_with_identity(&fx.ws, &obj, &change, false, Some(&read))
        .await
        .unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_CHANGED));
    // A reconnect opens the new file: refused before anything.
    fx.mgr.reconnect_workspace(&fx.ws).await.unwrap();
    let e = fx
        .mgr
        .changes_apply_with_identity(&fx.ws, &obj, &change, false, Some(&read))
        .await
        .unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_CHANGED));
    assert_eq!(int(&cell(&fx.page("f").await, 0, "v")), 100, "the new file was written");
    // The new file read: its own identity, which commits.
    let now = page_identity(&fx, "f").await.expect("an identity");
    assert_ne!(server_part(&now), server_part(&read));
    let o = fx
        .mgr
        .changes_apply_with_identity(&fx.ws, &obj, &change, false, Some(&now))
        .await
        .unwrap();
    assert!(o.applied, "{o:?}");
    assert_eq!(int(&cell(&fx.page("f").await, 0, "v")), 2);
}

/// #791: the table untouched, the commit goes through, also on a fresh connection after a
/// reconnect; a call naming no identity, or another one, is refused before anything runs.
#[tokio::test]
async fn the_same_table_commits_and_a_wrong_identity_is_refused() {
    for fx in all_fixtures().await {
        let (t, k, obj) = (fx.q("same"), fx.kind, fx.obj("same"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let read = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
        let change = [update(int_key(1), &[("v", text("2"))])];
        // Another table on the same server (#790: the server part of the identity is kept).
        let other = bind_server(server_part(&read), "not-it");
        for (given, refusal) in [(None, TABLE_NOT_IDENTIFIED), (Some(other.as_str()), not_the_table(&fx))] {
            let e = fx
                .mgr
                .changes_apply_with_identity(&fx.ws, &obj, &change, false, given)
                .await
                .unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, refusal), "{k:?}");
        }
        let o = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &change, false, Some(&read))
            .await
            .unwrap();
        assert!(o.applied, "{k:?}: {o:?}");
        assert_eq!(int(&cell(&fx.page("same").await, 0, "v")), 2, "{k:?}");
        // Read again, untouched: the same identity.
        fx.mgr.invalidate_table_info(&fx.ws, &obj);
        assert_eq!(identity(&fx.mgr, &fx.ws, &obj).await.as_deref(), Some(read.as_str()), "{k:?}");
        // A reconnect gives a fresh connection: the same table still commits.
        fx.mgr.reconnect_workspace(&fx.ws).await.unwrap();
        let o = fx
            .mgr
            .changes_apply_with_identity(&fx.ws, &obj, &[update(int_key(1), &[("v", text("3"))])], false, Some(&read))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(o.applied, "{k:?}: {o:?}");
        assert_eq!(int(&cell(&fx.page("same").await, 0, "v")), 3, "{k:?}");
    }
}

/// #791, decided: an ALTER that keeps the table (a column added, an index created).
/// PostgreSQL's identity is the oid plus the column list (#945): an index created commits,
/// a column added is refused like on the other engines. MySQL / MariaDB move `CREATE_TIME`
/// on every ALTER, and SQLite's schema cookie moves with any schema change: refused,
/// nothing written.
#[tokio::test]
async fn an_alter_since_the_read() {
    for fx in all_fixtures().await {
        let (t, k, obj) = (fx.q("alt"), fx.kind, fx.obj("alt"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let index = fx.pick(
            "CREATE INDEX alt_v ON {t} (v)",
            "CREATE INDEX alt_v ON {t} (v)",
            "CREATE INDEX alt_v ON alt (v)",
        );
        for (i, alter) in [format!("ALTER TABLE {t} ADD COLUMN w int"), index.replace("{t}", &t)]
            .into_iter()
            .enumerate()
        {
            let read = identity(&fx.mgr, &fx.ws, &obj).await;
            if fx.d() == Dialect::MySql {
                // A new `CREATE_TIME` needs another second.
                tokio::time::sleep(Duration::from_millis(1100)).await;
            }
            fx.run(&alter).await;
            let out = fx
                .mgr
                .changes_apply_with_identity(
                    &fx.ws,
                    &obj,
                    &[update(int_key(1), &[("v", text(&(10 + i).to_string()))])],
                    false,
                    read.as_deref(),
                )
                .await;
            let v = int(&cell(&fx.page("alt").await, 0, "v"));
            if fx.d() == Dialect::Postgres && alter.contains("INDEX") {
                assert!(out.unwrap().applied, "{k:?} {alter}");
                assert_eq!(v, 10 + i as i64, "{k:?} {alter}");
            } else {
                let e = out.unwrap_err();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?} {alter}");
                assert_eq!(v, 1, "{k:?} {alter}");
            }
        }
    }
}

/// #945: a PostgreSQL ALTER that keeps the relation's oid but changes its column list
/// between the tab's read and the commit — two columns swapped by renames (`first_name` ↔
/// `last_name`, then the key `id` ↔ `legacy_id`), a column retyped under its name — is
/// refused with `TABLE_REPLACED`, nothing written: the statements built from the tab's
/// metadata would write the other column, or the other row.
#[tokio::test]
async fn pg_a_column_swap_or_retype_since_the_read_is_refused() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let (t, k, obj) = (fx.q("swap"), fx.kind, fx.obj("swap"));
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, legacy_id int, first_name text, last_name text)"
        ))
        .await;
        fx.run(&format!(
            "INSERT INTO {t} VALUES (1, 2, 'Ada', 'Lovelace'), (2, 1, 'Alan', 'Turing')"
        ))
        .await;
        let swap = |a: &str, b: &str| {
            format!(
                "DO $$ BEGIN \
                 ALTER TABLE {t} RENAME COLUMN {a} TO swap_tmp; \
                 ALTER TABLE {t} RENAME COLUMN {b} TO {a}; \
                 ALTER TABLE {t} RENAME COLUMN swap_tmp TO {b}; \
                 END $$"
            )
        };
        for alter in [
            swap("first_name", "last_name"),
            swap("id", "legacy_id"),
            format!("ALTER TABLE {t} ALTER COLUMN first_name TYPE varchar(40)"),
        ] {
            fx.mgr.invalidate_table_info(&fx.ws, &obj);
            let read = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
            let before = fx.page("swap").await.rows;
            fx.run(&alter).await;
            let e = fx
                .mgr
                .changes_apply_with_identity(
                    &fx.ws,
                    &obj,
                    &[update(int_key(1), &[("first_name", text("Grace"))])],
                    false,
                    Some(&read),
                )
                .await
                .expect_err(&format!("{k:?} {alter}: committed"));
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TABLE_REPLACED), "{k:?} {alter}");
            assert_eq!(fx.page("swap").await.rows, before, "{k:?} {alter}: something was written");
        }
    }
}

/// #791, SQLite: the identity is the database file's schema cookie. DDL on another table
/// refuses the commit, saying the database's structure changed; a TEMP table or an ATTACH
/// in the browse session changes nothing of the main database's schema and does not.
#[tokio::test]
async fn sqlite_schema_changes_elsewhere_in_the_file() {
    let fx = sqlite_fixture().await;
    let obj = fx.obj("t");
    fx.run("CREATE TABLE t (id int PRIMARY KEY, v int)").await;
    fx.run("INSERT INTO t VALUES (1, 1)").await;
    let read = identity(&fx.mgr, &fx.ws, &obj).await;
    fx.run("CREATE TABLE other (a int)").await;
    let e = fx
        .mgr
        .changes_apply_with_identity(&fx.ws, &obj, &[update(int_key(1), &[("v", text("2"))])], false, read.as_deref())
        .await
        .unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, DATABASE_STRUCTURE_CHANGED));
    assert_eq!(int(&cell(&fx.page("t").await, 0, "v")), 1);

    let read = identity(&fx.mgr, &fx.ws, &obj).await;
    let browse = fx.mgr.browse(&fx.ws).await.unwrap();
    browse.execute("CREATE TEMP TABLE scratch (a int)").await.unwrap();
    browse.execute("ATTACH DATABASE ':memory:' AS aux").await.unwrap();
    browse.execute("CREATE TABLE aux.more (a int)").await.unwrap();
    let o = fx
        .mgr
        .changes_apply_with_identity(&fx.ws, &obj, &[update(int_key(1), &[("v", text("3"))])], false, read.as_deref())
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(o.applied, "{o:?}");
    assert_eq!(int(&cell(&fx.page("t").await, 0, "v")), 3);
}

/// #791: once the commit's transaction checked the table, a DROP from another connection
/// waits until the commit ends (PostgreSQL: the commit's `ACCESS SHARE` lock; MySQL /
/// MariaDB: its metadata lock). SQLite has no row lock to hold a commit open with, and its
/// `BEGIN IMMEDIATE` keeps every other writer out anyway.
#[tokio::test]
async fn a_drop_from_another_connection_waits_for_the_commit() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let (t, k, obj) = (fx.q("dw"), fx.kind, fx.obj("dw"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)")).await;
        let read = identity(&fx.mgr, &fx.ws, &obj).await;
        // Someone else holds row 1: the commit checks the table, writes row 2, then waits.
        fx.run(fx.pick("BEGIN", "START TRANSACTION", "")).await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;
        let (mgr, ws, o) = (fx.mgr.clone(), fx.ws.clone(), obj.clone());
        let changes = vec![
            update(int_key(2), &[("v", text("20"))]),
            update(int_key(1), &[("v", text("11"))]),
        ];
        let commit = tokio::spawn(async move {
            mgr.changes_apply_with_identity(&ws, &o, &changes, false, read.as_deref())
                .await
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!commit.is_finished(), "{k:?}: the commit must wait for the row");
        let params = fx.params.clone().expect("a server");
        let dropper = match fx.kind {
            DriverKind::Postgres => connect_postgres(&params).await,
            _ => connect_mysql(&params).await,
        }
        .unwrap();
        let drop_sql = format!("DROP TABLE {t}");
        let dropping = {
            let dropper = dropper.clone();
            tokio::spawn(async move { dropper.execute(&drop_sql).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!dropping.is_finished(), "{k:?}: the DROP must wait for the commit");
        fx.run("ROLLBACK").await;
        let applied = tokio::time::timeout(WAIT, commit)
            .await
            .expect("the commit ends")
            .unwrap()
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(applied.applied, "{k:?}: {applied:?}");
        tokio::time::timeout(WAIT, dropping)
            .await
            .expect("the DROP ends after the commit")
            .unwrap()
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let _ = dropper.close().await;
    }
}

/// #791: on a connection whose safe mode asks before writes, a commit for a table that is
/// not the one the tab read is refused before the question: nothing to confirm.
#[tokio::test]
async fn a_replaced_table_is_refused_before_the_safe_mode_question() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let params = fx.params.clone().expect("a server");
        let mut cfg = config(DriverKind::Postgres, Some(&params), None);
        cfg.env_tag = EnvTag::Prod;
        let ws = open(&fx.mgr, cfg, params.password.clone()).await;
        let (t, obj) = (fx.q("sm"), fx.obj("sm"));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let read = identity(&fx.mgr, &ws, &obj).await;
        let change = [update(int_key(1), &[("v", text("2"))])];
        // Untouched: the question comes.
        let e = fx
            .mgr
            .changes_apply_with_identity(&ws, &obj, &change, false, read.as_deref())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
        fx.run(&format!("DROP TABLE {t}")).await;
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)")).await;
        let e = fx
            .mgr
            .changes_apply_with_identity(&ws, &obj, &change, false, read.as_deref())
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TABLE_REPLACED));
        let _ = fx.mgr.close_workspace(&ws).await;
    }
}

/// #791 / #790 for Truncate / Drop table, on every engine (PostgreSQL, MySQL, MariaDB,
/// SQLite): a tab's table identity names the table it read. A table dropped and created
/// again under the same name, a tab bound on another server and a tab that sent no identity
/// are refused with the grid commit's messages before the safe mode question, whatever the
/// confirmation, and nothing is run: the table keeps its rows. The tab's own identity gets
/// past the checks (the structure editing capability is off here: the answer is then the
/// capability's refusal, not an identity one).
#[tokio::test]
async fn a_recreated_table_or_another_server_refuses_truncate_and_drop() {
    for fx in all_fixtures().await {
        let (t, k, obj) = (fx.q("ta"), fx.kind, fx.obj("ta"));
        let create = format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)");
        fx.run(&create).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let read = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
        let shown = StructurePreview {
            statements: vec![format!("DROP TABLE {t}")],
            transactional: true,
            notes: vec![],
        };
        let actions = [
            TableAction::Truncate {
                cascade: false,
                restart_identity: false,
            },
            TableAction::Drop { cascade: false },
        ];
        let apply = |action: &TableAction, confirmed: bool, identity: Option<&str>| {
            let (fx, obj, shown) = (&fx, &obj, &shown);
            let action = action.clone();
            let identity = identity.map(str::to_string);
            async move {
                fx.mgr
                    .table_action_apply(&fx.ws, obj, &action, confirmed, identity.as_deref(), Some(shown))
                    .await
            }
        };

        // Another server: the identity the tab holds names a server this is not.
        let forged = on_another_server(&read);
        for action in &actions {
            for confirmed in [false, true] {
                let e = apply(action, confirmed, Some(&forged)).await.unwrap_err();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SERVER_CHANGED), "{k:?} {action:?}");
            }
            // No identity at all.
            let e = apply(action, true, None).await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TABLE_NOT_IDENTIFIED), "{k:?}");
            // The tab's own identity: past both checks, stopped by the capability.
            let e = apply(action, true, Some(&read)).await.unwrap_err();
            assert_eq!(e.message, tablemax_lib::driver::ddl::not_available().message, "{k:?} {action:?}");
        }
        assert_eq!(int(&cell(&fx.page("ta").await, 0, "v")), 1, "{k:?}: the table was written");

        // Dropped and created again under the same name (MySQL and MariaDB keep
        // `CREATE_TIME` to the second only).
        fx.run(&format!("DROP TABLE {t}")).await;
        if fx.d() == Dialect::MySql {
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        fx.run(&create).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 100), (2, 200)")).await;
        for action in &actions {
            for confirmed in [false, true] {
                let e = apply(action, confirmed, Some(&read)).await.unwrap_err();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?} {action:?}");
            }
        }
        let rows = fx.page("ta").await;
        assert_eq!(rows.rows.len(), 2, "{k:?}: the new table lost rows or is gone");
        assert_eq!(int(&cell(&rows, 0, "v")), 100, "{k:?}");

        // Dropped and not created again: refused the same way.
        let now = identity(&fx.mgr, &fx.ws, &obj).await.expect("an identity");
        fx.run(&format!("DROP TABLE {t}")).await;
        for action in &actions {
            let e = apply(action, true, Some(&now)).await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, not_the_table(&fx)), "{k:?} {action:?}");
        }
    }
}

/// A statement that runs until cancelled.
fn endless(fx: &Fx, table: &str) -> Statement {
    let sql = match fx.d() {
        Dialect::Postgres => "SELECT pg_sleep(30)".to_string(),
        Dialect::MySql => "DO SLEEP(30)".to_string(),
        Dialect::Sqlite => format!(
            "UPDATE {} SET v = v WHERE id = (WITH RECURSIVE c(x) AS \
             (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c)",
            fx.q(table)
        ),
        Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
        Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
    };
    Statement {
        sql,
        params: vec![],
    }
}

#[tokio::test]
async fn apply_is_cancellable_and_rolls_back() {
    for fx in all_fixtures().await {
        let t = fx.q("cx");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let k = fx.kind;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("cx")).await.unwrap();
        let write = build_change(fx.d(), &info, &update(int_key(1), &[("v", text("2"))])).unwrap();
        let browse = fx.mgr.browse(&fx.ws).await.unwrap();
        let canceller = browse.canceller();
        let stmts = vec![write, endless(&fx, "cx")];
        let mut running = tokio::spawn(async move { browse.apply(&stmts, &[true, false]).await });
        // A cancel only stops a statement that already runs: re-send it until the commit
        // returns (as `SessionManager` does) rather than guess when the endless one starts.
        let res = tokio::time::timeout(WAIT, async {
            loop {
                canceller.cancel().await.unwrap();
                if let Ok(joined) =
                    tokio::time::timeout(Duration::from_millis(100), &mut running).await
                {
                    break joined.unwrap();
                }
            }
        })
        .await
        .expect("cancelled apply must end");
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        // Rolled back, and the browse connection is still usable.
        let rs = fx.page("cx").await;
        assert_eq!(cell(&rs, 0, "v"), CellValue::Int(1), "{k:?}");
        fx.apply_ok("cx", vec![update(int_key(1), &[("v", text("3"))])])
            .await;
        assert_eq!(
            cell(&fx.page("cx").await, 0, "v"),
            CellValue::Int(3),
            "{k:?}"
        );
    }
}

#[tokio::test]
async fn page_fetch_never_runs_inside_the_transaction() {
    // SQLite runs every call under one connection mutex: nothing to interleave.
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("iso");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, v varchar(10))"
        ))
        .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 'old')")).await;
        let k = fx.kind;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("iso")).await.unwrap();
        let change = |id: i64, v: &str| {
            build_change(fx.d(), &info, &update(int_key(id), &[("v", text(v))])).unwrap()
        };
        let pause = Statement {
            sql: fx.pick("SELECT pg_sleep(1)", "DO SLEEP(1)", "").into(),
            params: vec![],
        };
        // Writes row 1, pauses, then fails (row 999 does not exist): all rolled back.
        let stmts = vec![change(1, "new"), pause, change(999, "x")];
        let browse = fx.mgr.browse(&fx.ws).await.unwrap();
        let running = tokio::spawn(async move { browse.apply(&stmts, &[true, false, true]).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        // Issued while the transaction is open: must wait for it, never see "new".
        let rs = fx.page("iso").await;
        let o = running.await.unwrap().unwrap();
        assert_eq!(o.failed_index, Some(2), "{k:?}: {o:?}");
        assert_eq!(cell(&rs, 0, "v"), CellValue::Text("old".into()), "{k:?}");
    }
}

#[tokio::test]
async fn bytes_key_finds_its_row() {
    for fx in all_fixtures().await {
        let t = fx.q("bk");
        let bin = fx.pick("bytea", "varbinary(8)", "BLOB");
        fx.run(&format!("CREATE TABLE {t} (k {bin} PRIMARY KEY, v int)"))
            .await;
        let lit = fx.pick("'\\xdead00'", "x'dead00'", "x'dead00'");
        fx.run(&format!("INSERT INTO {t} VALUES ({lit}, 1)")).await;
        let rs = fx.page("bk").await;
        let k = fx.kind;
        assert!(
            matches!(cell(&rs, 0, "k"), CellValue::Bytes { len: 3, .. }),
            "{k:?}"
        );
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("bk")).await.unwrap();
        let stmt = build_change(
            fx.d(),
            &info,
            &update(key(&rs, 0, &["k"]), &[("v", text("2"))]),
        )
        .unwrap();
        assert_eq!(
            stmt.params.last(),
            Some(&SqlParam::Bytes(vec![0xde, 0xad, 0x00])),
            "{k:?}"
        );
        // Bytes: no size check, always a preview.
        assert_eq!(
            fx.mgr
                .cell_value(&fx.ws, &fx.obj("bk"), &key(&rs, 0, &["k"]), "k")
                .await
                .unwrap(),
            CellValue::Bytes {
                len: 3,
                hex_preview: "dead00".into()
            },
            "{k:?}"
        );
        fx.apply_ok("bk", vec![update(key(&rs, 0, &["k"]), &[("v", text("2"))])])
            .await;
        assert_eq!(
            cell(&fx.page("bk").await, 0, "v"),
            CellValue::Int(2),
            "{k:?}"
        );
    }
}

#[tokio::test]
async fn pg_char_and_bit_casts_keep_the_whole_value() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let t = fx.q("ch");
        fx.run(&format!(
            "CREATE TABLE {t} (k char(3) PRIMARY KEY, c char(5), b bit(3), v int, arr char(3)[])"
        ))
        .await;
        // 'a' would match a key cast to `character` (= char(1)) from 'abc'.
        fx.run(&format!(
            "INSERT INTO {t} VALUES ('a', 'x', B'000', 1), ('abc', 'y', B'000', 2), \
             ('abd', 'z', B'000', 3)"
        ))
        .await;
        let rs = fx.page("ch").await;
        let row = |rs: &ResultSet, k: &str| {
            (0..rs.rows.len())
                .find(|&i| as_str(&cell(rs, i, "k")) == k)
                .unwrap_or_else(|| panic!("no row {k}"))
        };
        let abc = key(&rs, row(&rs, "abc"), &["k"]);
        let o = fx
            .apply("ch", vec![update(abc.clone(), &[("c", text("hello"))])])
            .await;
        assert!(o.applied, "{o:?}");
        assert_eq!(o.affected, vec![1]);
        fx.apply_ok("ch", vec![update(abc.clone(), &[("b", text("101"))])])
            .await;
        // Arrays of char(n): `bpchar[]`, not `character[]` (= char(1)[]).
        fx.apply_ok(
            "ch",
            vec![update(abc.clone(), &[("arr", text("{abc,de}"))])],
        )
        .await;
        let rs = fx.page("ch").await;
        let (a, abc_row) = (row(&rs, "a  "), row(&rs, "abc"));
        assert_eq!(cell(&rs, abc_row, "c"), CellValue::Text("hello".into()));
        assert_eq!(cell(&rs, abc_row, "b"), CellValue::Text("101".into()));
        assert_eq!(
            cell(&rs, abc_row, "arr"),
            CellValue::Text(r#"{abc,"de "}"#.into())
        );
        assert_eq!(cell(&rs, a, "c"), CellValue::Text("x    ".into()));
        assert_eq!(cell(&rs, a, "b"), CellValue::Text("000".into()));

        // Too long for char(5): an error, never a truncation.
        let o = fx
            .apply("ch", vec![update(abc.clone(), &[("c", text("toolong"))])])
            .await;
        assert!(!o.applied);
        assert_eq!(o.error.expect("error").kind, ErrorKind::Query);
        let rs = fx.page("ch").await;
        assert_eq!(
            cell(&rs, row(&rs, "abc"), "c"),
            CellValue::Text("hello".into())
        );

        // Filters share the cast: char(3) = 'abc' finds 'abc' only.
        let rs = fx
            .mgr
            .table_page(
                &fx.ws,
                &PageRequest {
                    object: fx.obj("ch"),
                    limit: 300,
                    offset: 0,
                    sort: None,
                    filters: vec![Filter {
                        column: Some("k".into()),
                        op: FilterOp::Eq,
                        values: vec!["abc".into()],
                    }],
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap();
        assert_eq!(rs.rows.len(), 1);
        assert_eq!(cell(&rs, 0, "k"), CellValue::Text("abc".into()));
    }
}

#[tokio::test]
async fn pg_domains_with_typmod_never_truncate() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let s = quote_ident(Dialect::Postgres, &fx.schema);
        fx.run(&format!("CREATE DOMAIN {s}.d5 AS varchar(5)")).await;
        fx.run(&format!("CREATE DOMAIN {s}.d5b AS {s}.d5")).await;
        fx.run(&format!("CREATE DOMAIN {s}.c3 AS char(3)")).await;
        let t = fx.q("dom");
        fx.run(&format!(
            "CREATE TABLE {t} (k {s}.c3 PRIMARY KEY, s {s}.d5, s2 {s}.d5b, v int)"
        ))
        .await;
        fx.run(&format!(
            "INSERT INTO {t} VALUES ('a', 'abcde', 'abcde', 1), ('abc', 'x', 'x', 2)"
        ))
        .await;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("dom")).await.unwrap();
        let bases: Vec<&str> = info.columns.iter().map(|c| c.base_type.as_str()).collect();
        assert_eq!(bases, ["bpchar", "character varying", "character varying", "integer"]);

        // Too long for the domain's varchar(5) (directly and through a domain over it):
        // an error, never a cut.
        for col in ["s", "s2"] {
            let o = fx
                .apply("dom", vec![update(int_key_text("abc"), &[(col, text("abcdefg"))])])
                .await;
            assert!(!o.applied, "{col}: {o:?}");
            assert_eq!(o.error.expect("error").kind, ErrorKind::Query, "{col}");
        }
        let o = fx
            .apply(
                "dom",
                vec![RowChange::Insert {
                    values: set(&[("k", text("zz")), ("s", text("abcdefg"))]),
                }],
            )
            .await;
        assert!(!o.applied, "{o:?}");
        let rs = fx.page("dom").await;
        assert_eq!(rs.rows.len(), 2);
        assert_eq!(cell(&rs, 1, "s"), CellValue::Text("x".into()));

        // Filters compare whole values: 'abcdefg' is not 'abcde', 'abcd' is not 'abc'.
        let filtered = |column: &str, value: &str| {
            let req = PageRequest {
                object: fx.obj("dom"),
                limit: 300,
                offset: 0,
                sort: None,
                filters: vec![Filter {
                    column: Some(column.into()),
                    op: FilterOp::Eq,
                    values: vec![value.into()],
                }],
                combine: FilterCombine::And,
            };
            let (mgr, ws) = (fx.mgr.clone(), fx.ws.clone());
            async move { mgr.table_page(&ws, &req).await.unwrap().rows.len() }
        };
        assert_eq!(filtered("s", "abcdefg").await, 0);
        assert_eq!(filtered("s2", "abcdefg").await, 0);
        assert_eq!(filtered("s", "abcde").await, 1);
        assert_eq!(filtered("k", "abcd").await, 0);
        assert_eq!(filtered("k", "abc").await, 1);

        // The char(3) domain key hits exactly its row ('a' must not match 'abc').
        let rs = fx.page("dom").await;
        let abc = (0..rs.rows.len())
            .find(|&i| as_str(&cell(&rs, i, "k")) == "abc")
            .unwrap();
        let o = fx
            .apply("dom", vec![update(key(&rs, abc, &["k"]), &[("s", text("hello"))])])
            .await;
        assert!(o.applied, "{o:?}");
        assert_eq!(o.affected, vec![1]);
        let rs = fx.page("dom").await;
        let a = (0..rs.rows.len())
            .find(|&i| as_str(&cell(&rs, i, "k")) == "a  ")
            .unwrap();
        assert_eq!(cell(&rs, a, "s"), CellValue::Text("abcde".into()));
    }
}

fn int_key_text(k: &str) -> RowKey {
    RowKey(vec![("k".into(), CellValue::Text(k.into()))])
}

/// Server id of the workspace's browse connection (PG backend pid / MySQL connection id).
async fn browse_backend_id(fx: &Fx) -> String {
    let browse = fx.mgr.browse(&fx.ws).await.unwrap();
    let stmt = Statement {
        sql: fx
            .pick("SELECT pg_backend_pid()", "SELECT CONNECTION_ID()", "")
            .into(),
        params: vec![],
    };
    match browse.query(&stmt).await.unwrap().rows[0][0].clone() {
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(s) | CellValue::Decimal(s) => s,
        other => panic!("backend id {other:?}"),
    }
}

/// Terminates the browse connection's server side; returns its old id.
async fn kill_browse(fx: &Fx) -> String {
    let id = browse_backend_id(fx).await;
    let kill = match fx.d() {
        Dialect::Postgres => format!("SELECT pg_terminate_backend({id})"),
        _ => format!("KILL {id}"),
    };
    fx.run(&kill).await;
    id
}

#[tokio::test]
async fn lost_browse_connection_is_rebuilt() {
    for fx in all_fixtures().await {
        let t = fx.q("lost");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let k = fx.kind;
        assert_eq!(fx.page("lost").await.rows.len(), 1, "{k:?}");

        // Dropped by the session itself (what a failed ROLLBACK does): rebuilt.
        fx.mgr.browse(&fx.ws).await.unwrap().close().await.unwrap();
        assert_eq!(fx.page("lost").await.rows.len(), 1, "{k:?}");

        if fx.d() == Dialect::Sqlite {
            continue;
        }
        // Killed by the server: the next page, count, metadata read and write all work
        // without reopening the workspace.
        let id = kill_browse(&fx).await;
        assert_eq!(fx.page("lost").await.rows.len(), 1, "{k:?}");
        assert_ne!(browse_backend_id(&fx).await, id, "{k:?}");

        kill_browse(&fx).await;
        let n = fx
            .mgr
            .table_count(
                &fx.ws,
                &fx.obj("lost"),
                &[],
                FilterCombine::And,
                EXACT_COUNT_THRESHOLD,
            )
            .await;
        assert_eq!(n.unwrap(), RowCount::Exact(1), "{k:?}");

        kill_browse(&fx).await;
        fx.mgr.invalidate_table_info(&fx.ws, &fx.obj("lost"));
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("lost")).await;
        assert!(info.is_ok(), "{k:?}: {info:?}");
        fx.apply_ok("lost", vec![update(int_key(1), &[("v", text("2"))])])
            .await;
        assert_eq!(cell(&fx.page("lost").await, 0, "v"), CellValue::Int(2), "{k:?}");
    }
}

#[tokio::test]
async fn commit_waiting_on_a_row_lock_is_cancellable() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("lk");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)")).await;
        let k = fx.kind;
        // Someone else holds row 1.
        fx.run(fx.pick("BEGIN", "START TRANSACTION", "")).await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;
        // Nothing to cancel: a no-op.
        fx.mgr.changes_cancel(&fx.ws).await.unwrap();

        let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), fx.obj("lk"));
        let changes = vec![
            update(int_key(2), &[("v", text("20"))]),
            update(int_key(1), &[("v", text("11"))]),
        ];
        let running =
            tokio::spawn(async move { mgr.changes_apply(&ws, &obj, &changes, false).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!running.is_finished(), "{k:?}: the commit must wait for the lock");
        let started = std::time::Instant::now();
        tokio::time::timeout(WAIT, fx.mgr.changes_cancel(&fx.ws))
            .await
            .expect("cancel must return")
            .unwrap();
        let res = tokio::time::timeout(WAIT, running)
            .await
            .expect("cancelled commit must end")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(5), "{k:?}");
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        fx.run("ROLLBACK").await;
        // Everything rolled back (row 2 too), and the browse connection still works.
        let rs = fx.page("lk").await;
        assert_eq!(cell(&rs, 0, "v"), CellValue::Int(1), "{k:?}");
        assert_eq!(cell(&rs, 1, "v"), CellValue::Int(2), "{k:?}");
        fx.apply_ok("lk", vec![update(int_key(1), &[("v", text("3"))])])
            .await;
        // A cancel after the commit ended does not leak into the next one.
        fx.mgr.changes_cancel(&fx.ws).await.unwrap();
        fx.apply_ok("lk", vec![update(int_key(2), &[("v", text("4"))])])
            .await;
    }
}

/// One commit per workspace: while a commit waits on a row lock, a second one in the same
/// workspace is refused (`Invalid`) without touching the first, which stays cancellable.
#[tokio::test]
async fn second_commit_while_one_runs_is_refused() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("one");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
            .await;
        let k = fx.kind;
        // Someone else holds row 1.
        fx.run(fx.pick("BEGIN", "START TRANSACTION", "")).await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;

        let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), fx.obj("one"));
        let first = vec![update(int_key(1), &[("v", text("11"))])];
        let running =
            tokio::spawn(async move { mgr.changes_apply(&ws, &obj, &first, false).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !running.is_finished(),
            "{k:?}: the commit must wait for the lock"
        );

        let (obj, changes) = (fx.obj("one"), [update(int_key(2), &[("v", text("22"))])]);
        let second = fx.mgr.changes_apply(&fx.ws, &obj, &changes, false);
        let second = tokio::time::timeout(Duration::from_secs(2), second).await;
        let first_still_runs = !running.is_finished();

        // The first is still the workspace's commit: the cancel reaches it. Everything is
        // released before asserting, so a failure cannot leave locks behind.
        tokio::time::timeout(WAIT, fx.mgr.changes_cancel(&fx.ws))
            .await
            .expect("cancel must return")
            .unwrap();
        let res = tokio::time::timeout(WAIT, running).await;
        fx.run("ROLLBACK").await;

        let res = res.expect("cancelled commit must end").unwrap();
        let e = second
            .unwrap_or_else(|_| panic!("{k:?}: the second commit must be refused at once"))
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, COMMIT_ALREADY_RUNNING),
            "{k:?}"
        );
        assert!(
            first_still_runs,
            "{k:?}: the refused commit did not end the first"
        );
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        let rs = fx.page("one").await;
        assert_eq!(cell(&rs, 0, "v"), CellValue::Int(1), "{k:?}");
        assert_eq!(
            cell(&rs, 1, "v"),
            CellValue::Int(2),
            "{k:?}: refused commit wrote nothing"
        );

        // Lock released and slot free: the next commit runs.
        fx.apply_ok("one", vec![update(int_key(2), &[("v", text("5"))])])
            .await;
        assert_eq!(
            cell(&fx.page("one").await, 1, "v"),
            CellValue::Int(5),
            "{k:?}"
        );
    }
}

/// The unfiltered count follows the caller's exact count threshold (the user setting):
/// above it the server's estimate, else an exact count. With filters, counting stops one
/// past it.
#[tokio::test]
async fn count_follows_the_exact_count_threshold() {
    for fx in all_fixtures().await {
        let t = fx.q("cnt");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY)"))
            .await;
        let values: Vec<String> = (1..=25).map(|i| format!("({i})")).collect();
        fx.run(&format!("INSERT INTO {t} VALUES {}", values.join(",")))
            .await;
        fx.run(fx.pick(
            &format!("ANALYZE {t}"),
            &format!("ANALYZE TABLE {t}"),
            "SELECT 1",
        ))
        .await;
        let k = fx.kind;
        let obj = fx.obj("cnt");
        let count = |threshold: u64, filters: Vec<Filter>| {
            let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), obj.clone());
            async move {
                mgr.table_count(&ws, &obj, &filters, FilterCombine::And, threshold)
                    .await
                    .unwrap_or_else(|e| panic!("{k:?}: {e:?}"))
            }
        };
        assert_eq!(count(500_000, vec![]).await, RowCount::Exact(25), "{k:?}");
        let small = count(5, vec![]).await;
        if fx.d() == Dialect::Sqlite {
            // SQLite has no cheap estimate: always exact.
            assert_eq!(small, RowCount::Exact(25), "{k:?}");
        } else {
            assert!(
                matches!(small, RowCount::Estimate(e) if e > 5),
                "{k:?}: {small:?}"
            );
        }
        let id_pos = vec![Filter {
            column: Some("id".into()),
            op: FilterOp::Gt,
            values: vec!["0".into()],
        }];
        assert_eq!(
            count(5, id_pos.clone()).await,
            RowCount::Estimate(5),
            "{k:?}"
        );
        assert_eq!(count(500_000, id_pos).await, RowCount::Exact(25), "{k:?}");
    }
}

/// A count stopped by its id (`table_count_cancel`) fails with `Cancelled` and leaves the
/// browse connection usable: pages and counts go on, and on MySQL / MariaDB no bound value
/// is left in the session.
#[tokio::test]
async fn a_running_count_is_cancelled_by_its_id() {
    for fx in all_fixtures().await {
        let t = fx.q("cnt");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1), (2), (3)"))
            .await;
        let k = fx.kind;
        let obj = fx.obj("cnt");
        let slow = fx.pick(
            "pg_sleep(30) IS NOT NULL",
            "SLEEP(30) = 0",
            "(WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
             WHERE x < 1000000000) SELECT count(*) FROM c) > 0",
        );
        // A bound value too: on MySQL it travels through session variables.
        let id_pos = Filter {
            column: Some("id".into()),
            op: FilterOp::Gt,
            values: vec!["0".into()],
        };
        let filters = vec![
            id_pos.clone(),
            Filter {
                column: None,
                op: FilterOp::Raw,
                values: vec![slow.into()],
            },
        ];
        let count = {
            let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), obj.clone());
            tokio::spawn(async move {
                mgr.table_count_with_id(&ws, &obj, &filters, FilterCombine::And, 1000, Some("slow"))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let started = std::time::Instant::now();
        tokio::time::timeout(WAIT, fx.mgr.table_count_cancel(&fx.ws, "slow"))
            .await
            .expect("cancel timed out")
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let res = tokio::time::timeout(WAIT, count).await.unwrap().unwrap();
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        assert!(started.elapsed() < Duration::from_secs(8), "{k:?}");
        // Straight away: no cancel of the count is left to hit the next statements.
        assert_eq!(fx.page("cnt").await.rows.len(), 3, "{k:?}");
        let n = fx
            .mgr
            .table_count_with_id(&fx.ws, &obj, &[id_pos], FilterCombine::And, 1000, Some("next"))
            .await;
        assert_eq!(n.unwrap(), RowCount::Exact(3), "{k:?}");
        if fx.d() == Dialect::MySql {
            let browse = fx.mgr.browse(&fx.ws).await.unwrap();
            let left = browse
                .execute("SELECT @__tablemax_sql, @__tablemax_p1")
                .await
                .unwrap()
                .result
                .unwrap();
            assert_eq!(left.rows[0], [CellValue::Null, CellValue::Null], "{k:?}");
        }
    }
}

/// A count queued behind a commit (which holds the browse connection for its whole
/// transaction, here waiting on a row lock) is stopped without touching the commit: the
/// count's cancel is armed only once its own statement holds the connection.
#[tokio::test]
async fn stopping_a_count_queued_behind_a_commit_leaves_the_commit_alone() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("q");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
            .await;
        let k = fx.kind;
        let obj = fx.obj("q");
        // Someone else holds row 1.
        fx.run(fx.pick("BEGIN", "START TRANSACTION", "")).await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;

        let commit = {
            let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), obj.clone());
            let changes = vec![update(int_key(1), &[("v", text("11"))])];
            tokio::spawn(async move { mgr.changes_apply(&ws, &obj, &changes, false).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let id_pos = vec![Filter {
            column: Some("id".into()),
            op: FilterOp::Gt,
            values: vec!["0".into()],
        }];
        let count = {
            let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), obj.clone());
            tokio::spawn(async move {
                mgr.table_count_with_id(&ws, &obj, &id_pos, FilterCombine::And, 1000, Some("q"))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let cancel = {
            let (mgr, ws) = (fx.mgr.clone(), fx.ws.clone());
            tokio::spawn(async move { mgr.table_count_cancel(&ws, "q").await })
        };
        // The cancel keeps trying for a while: the commit must go on waiting meanwhile.
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let commit_waits = !commit.is_finished();
        fx.run("ROLLBACK").await;
        let applied = tokio::time::timeout(WAIT, commit).await.unwrap().unwrap();
        let counted = tokio::time::timeout(WAIT, count).await.unwrap().unwrap();
        tokio::time::timeout(WAIT, cancel)
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(commit_waits, "{k:?}: the count's cancel ended the commit");
        let o = applied.unwrap_or_else(|e| panic!("{k:?}: the commit failed: {e:?}"));
        assert!(o.applied, "{k:?}: {:?}", o.error);
        assert_eq!(o.affected, vec![1], "{k:?}");
        assert_eq!(counted.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        assert_eq!(cell(&fx.page("q").await, 0, "v"), CellValue::Int(11), "{k:?}");
    }
}

/// A grid page blocked by a lock another connection holds (#946) is stopped by its id
/// (`table_page_cancel`): it fails with `Cancelled` within a second, the browse connection
/// stays the same and usable, and once the lock is released the next page passes. A cancel
/// after the page ended (stale) does nothing to the next page. PostgreSQL: an `ACCESS
/// EXCLUSIVE` table lock in an open transaction; MySQL / MariaDB: `LOCK TABLES … WRITE` (a
/// plain InnoDB read waits on no row lock, only on the table's metadata lock); SQLite has
/// no lock wait (`busy_timeout` 0), so its page is a long statement, stopped by interrupt.
#[tokio::test]
async fn grid_page_blocked_by_a_lock_is_cancellable() {
    for fx in all_fixtures().await {
        let t = fx.q("pg_lock");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
            .await;
        let k = fx.kind;
        let obj = fx.obj("pg_lock");
        // The table's metadata is read (and cached) before anything is locked.
        assert_eq!(fx.page("pg_lock").await.rows.len(), 2, "{k:?}");
        let browse_before = fx.mgr.browse(&fx.ws).await.unwrap();
        let mut filters = vec![];
        match fx.d() {
            Dialect::Postgres => {
                fx.run("BEGIN").await;
                fx.run(&format!("LOCK TABLE {t} IN ACCESS EXCLUSIVE MODE")).await;
            }
            Dialect::MySql => fx.run(&format!("LOCK TABLES {t} WRITE")).await,
            _ => filters.push(Filter {
                column: None,
                op: FilterOp::Raw,
                values: vec![
                    "(WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
                     WHERE x < 1000000000) SELECT count(*) FROM c) > 0"
                        .into(),
                ],
            }),
        }
        let req = PageRequest {
            object: obj.clone(),
            limit: 300,
            offset: 0,
            sort: None,
            filters,
            combine: FilterCombine::And,
        };
        let page = {
            let (mgr, ws, req) = (fx.mgr.clone(), fx.ws.clone(), req.clone());
            tokio::spawn(async move { mgr.table_page_with_id(&ws, &req, Some("p1")).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        let waited = !page.is_finished();
        let started = std::time::Instant::now();
        let cancelled = tokio::time::timeout(WAIT, fx.mgr.table_page_cancel(&fx.ws, "p1")).await;
        let res = tokio::time::timeout(WAIT, page).await;
        let took = started.elapsed();
        // Released before asserting: a failure leaves no lock behind.
        match fx.d() {
            Dialect::Postgres => fx.run("ROLLBACK").await,
            Dialect::MySql => fx.run("UNLOCK TABLES").await,
            _ => {}
        }
        assert!(waited, "{k:?}: the page must wait for the lock");
        cancelled
            .expect("cancel must return")
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        let res = res.expect("the cancelled page must end").unwrap();
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled, "{k:?}");
        assert!(took < Duration::from_secs(1), "{k:?}: {took:?}");
        // The same browse connection, still usable: the next page passes.
        let browse_after = fx.mgr.browse(&fx.ws).await.unwrap();
        assert!(Arc::ptr_eq(&browse_before, &browse_after), "{k:?}: browse rebuilt");
        let next = fx
            .mgr
            .table_page_with_id(&fx.ws, &PageRequest { filters: vec![], ..req.clone() }, Some("p2"))
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert_eq!(next.result.rows.len(), 2, "{k:?}");
        // A stale cancel (its page ended) hits nothing.
        fx.mgr.table_page_cancel(&fx.ws, "p2").await.unwrap();
        assert_eq!(fx.page("pg_lock").await.rows.len(), 2, "{k:?}");
    }
}

/// A page whose cancel overtook it (two commands, the cancel arrived first) fails at once
/// with `Cancelled`; another id is not touched.
#[tokio::test]
async fn a_page_cancelled_before_it_starts_does_not_run() {
    for fx in all_fixtures().await {
        let t = fx.q("early");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY)")).await;
        fx.run(&format!("INSERT INTO {t} VALUES (1)")).await;
        let k = fx.kind;
        let req = PageRequest {
            object: fx.obj("early"),
            limit: 300,
            offset: 0,
            sort: None,
            filters: vec![],
            combine: FilterCombine::And,
        };
        fx.mgr.table_page_cancel(&fx.ws, "e1").await.unwrap();
        let e = fx.mgr.table_page_with_id(&fx.ws, &req, Some("e1")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{k:?}");
        // Forgotten once used: the same id runs next time; others are not touched.
        let rows = |r: tablemax_lib::driver::query::TablePage| r.result.rows.len();
        assert_eq!(rows(fx.mgr.table_page_with_id(&fx.ws, &req, Some("e1")).await.unwrap()), 1, "{k:?}");
        assert_eq!(rows(fx.mgr.table_page_with_id(&fx.ws, &req, Some("e2")).await.unwrap()), 1, "{k:?}");
    }
}

/// `CREATE TABLE <name> (k <ty> PRIMARY KEY, v varchar(10))` with one row per literal
/// (`v` = `r<i>`); updates then deletes the row `r<target>` by the key loaded from the
/// page, checking no neighbour is touched.
async fn key_hits_one_row(fx: &Fx, name: &str, ty: &str, literals: &[&str], target: usize) {
    let t = fx.q(name);
    let k = fx.kind;
    fx.run(&format!(
        "CREATE TABLE {t} (k {ty} PRIMARY KEY, v varchar(10))"
    ))
    .await;
    for (i, lit) in literals.iter().enumerate() {
        fx.run(&format!("INSERT INTO {t} VALUES ({lit}, 'r{i}')"))
            .await;
    }
    let tag = |i: usize| CellValue::Text(format!("r{i}"));
    let rs = fx.page(name).await;
    assert_eq!(rs.rows.len(), literals.len(), "{k:?} {ty}");
    let at = (0..rs.rows.len())
        .find(|&i| cell(&rs, i, "v") == tag(target))
        .unwrap();
    let loaded = key(&rs, at, &["k"]);
    let o = fx
        .apply(name, vec![update(loaded.clone(), &[("v", text("hit"))])])
        .await;
    assert!(o.applied, "{k:?} {ty}: {o:?} key {loaded:?}");
    assert_eq!(o.affected, vec![1], "{k:?} {ty}");
    let rs = fx.page(name).await;
    let mut seen: Vec<CellValue> = (0..rs.rows.len()).map(|i| cell(&rs, i, "v")).collect();
    seen.sort_by_key(|c| format!("{c:?}"));
    let mut want: Vec<CellValue> = (0..literals.len())
        .map(|i| {
            if i == target {
                CellValue::Text("hit".into())
            } else {
                tag(i)
            }
        })
        .collect();
    want.sort_by_key(|c| format!("{c:?}"));
    assert_eq!(seen, want, "{k:?} {ty}");

    let o = fx
        .apply(name, vec![RowChange::Delete { key: loaded }])
        .await;
    assert!(o.applied, "{k:?} {ty}: {o:?}");
    let rs = fx.page(name).await;
    assert_eq!(rs.rows.len(), literals.len() - 1, "{k:?} {ty}");
    assert!(
        (0..rs.rows.len()).all(|i| cell(&rs, i, "v") != CellValue::Text("hit".into())),
        "{k:?} {ty}"
    );
}

#[tokio::test]
async fn key_types_hit_exactly_the_intended_row() {
    for fx in all_fixtures().await {
        let big = ["9007199254740992", "9007199254740993", "9007199254740994"];
        key_hits_one_row(
            &fx,
            "k_big",
            fx.pick("bigint", "bigint", "INTEGER"),
            &big,
            1,
        )
        .await;
        let dec = ["12.29", "12.30", "12.31"];
        let dec_ty = fx.pick("numeric(12,2)", "decimal(12,2)", "NUMERIC");
        key_hits_one_row(&fx, "k_dec", dec_ty, &dec, 1).await;
        // 0.1 + 0.2 as doubles is 0.30000000000000004, between its two neighbours.
        let sum = fx.pick(
            "CAST(0.1 AS double precision) + CAST(0.2 AS double precision)",
            "0.1e0 + 0.2e0",
            "0.1 + 0.2",
        );
        let dbl = ["0.3", sum, "0.30000000000000010"];
        let dbl_ty = fx.pick("double precision", "double", "REAL");
        key_hits_one_row(&fx, "k_dbl", dbl_ty, &dbl, 1).await;
        let bools = fx.pick("false|true", "0|1", "0|1");
        let bools: Vec<&str> = bools.split('|').collect();
        key_hits_one_row(
            &fx,
            "k_bool",
            fx.pick("boolean", "bool", "BOOLEAN"),
            &bools,
            1,
        )
        .await;
        match fx.d() {
            Dialect::Postgres => {
                let ts = [
                    "'2024-01-02 03:04:05.123456+00'",
                    "'2024-01-02 03:04:05.123457+00'",
                    "'2024-01-02 05:04:05.123457+02'",
                ];
                // The last two are the same instant: a unique key cannot hold both.
                key_hits_one_row(&fx, "k_tstz", "timestamptz", &ts[..2], 1).await;
                let ch = ["'a'", "'ab'", "'abc'", "'abd'"];
                key_hits_one_row(&fx, "k_char", "char(3)", &ch, 2).await;
                let uuids = [
                    "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a10'",
                    "'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11'",
                ];
                key_hits_one_row(&fx, "k_uuid", "uuid", &uuids, 1).await;
            }
            Dialect::MySql => {
                let ts = [
                    "'2024-01-02 03:04:05.123456'",
                    "'2024-01-02 03:04:05.123457'",
                    "'2024-01-02 03:04:06'",
                ];
                key_hits_one_row(&fx, "k_ts", "timestamp(6)", &ts, 1).await;
                key_hits_one_row(&fx, "k_dt", "datetime(6)", &ts, 1).await;
                let ch = ["'a'", "'ab'", "'abc'"];
                key_hits_one_row(&fx, "k_char", "char(3)", &ch, 2).await;
            }
            Dialect::Sqlite => {
                let ts = ["'2024-01-02 03:04:05'", "'2024-01-02 03:04:06'"];
                key_hits_one_row(&fx, "k_ts", "DATETIME", &ts, 1).await;
            }
            Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
            Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
        }
    }
}

#[tokio::test]
async fn binary_columns_are_flagged_and_refuse_text() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        let t = fx.q("bin");
        let cols = match fx.d() {
            Dialect::Postgres => {
                let dom = format!("{}.bin_d", quote_ident(Dialect::Postgres, &fx.schema));
                let dom2 = format!("{}.bin_d2", quote_ident(Dialect::Postgres, &fx.schema));
                fx.run(&format!("CREATE DOMAIN {dom} AS bytea")).await;
                fx.run(&format!("CREATE DOMAIN {dom2} AS {dom}")).await;
                format!("b bytea, b2 {dom}, b3 {dom2}, n text")
            }
            Dialect::MySql => "b BIT(8), b2 varbinary(8), b3 blob, n text".to_string(),
            Dialect::Sqlite => "b BLOB, b2 blob, b3 BLOB, n TEXT".to_string(),
            Dialect::SqlServer => unreachable!("no SQL Server edits fixture"),
            Dialect::ClickHouse => unreachable!("no ClickHouse edits fixture"),
        };
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, {cols})"))
            .await;
        fx.run(&format!("INSERT INTO {t} (id) VALUES (1)")).await;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("bin")).await.unwrap();
        let flags: Vec<(String, bool)> = info
            .columns
            .iter()
            .map(|c| (c.name.clone(), c.binary))
            .collect();
        assert_eq!(
            flags,
            [
                ("id", false),
                ("b", true),
                ("b2", true),
                ("b3", true),
                ("n", false)
            ]
            .map(|(n, b)| (n.to_string(), b))
            .to_vec(),
            "{k:?}"
        );
        for col in ["b", "b2", "b3"] {
            let e = fx
                .mgr
                .changes_apply(
                    &fx.ws,
                    &fx.obj("bin"),
                    &[update(int_key(1), &[(col, text("1"))])],
                    false,
                )
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{k:?} {col}");
            assert_eq!(
                e.message, "change 0: binary columns can't be edited as text",
                "{k:?} {col}"
            );
        }
        // NULL is still allowed.
        fx.apply_ok("bin", vec![update(int_key(1), &[("b", EditValue::Null)])])
            .await;
    }
}

// ---------------------------------------------------------------------------------------
// Driver edge cases of the editing path (#46)
// ---------------------------------------------------------------------------------------

/// Arrays of a domain with a modifier (`d5[]` over `varchar(5)`) are cast to the element's
/// base type (`character varying[]`), like a plain domain: the column enforces the
/// modifier on assignment (an error, never a cut), and comparisons cast the column too (no
/// `=` exists between `d5[]` and `character varying[]`), so keys and filters keep working
/// and a too-long filter value matches nothing instead of failing. A domain over a type
/// whose name holds quotes, dots, spaces and 60 characters is named as the catalog quotes it.
#[tokio::test]
async fn pg_arrays_of_typmod_domains_cast_to_the_element_base_type() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let s = quote_ident(Dialect::Postgres, &fx.schema);
        let weird_enum = format!("my.\"enum\" type {}", "e".repeat(45));
        let weird_dom = format!("dom.\"over\" it {}", "d".repeat(47));
        assert!(weird_enum.len() >= 60 && weird_dom.len() >= 60);
        let (qe, qd) = (
            quote_ident(Dialect::Postgres, &weird_enum),
            quote_ident(Dialect::Postgres, &weird_dom),
        );
        fx.run(&format!("CREATE DOMAIN {s}.d5 AS varchar(5)")).await;
        fx.run(&format!("CREATE DOMAIN {s}.dn AS numeric(5,2)"))
            .await;
        fx.run(&format!("CREATE TYPE {s}.{qe} AS ENUM ('happy', 'sad')"))
            .await;
        fx.run(&format!("CREATE DOMAIN {s}.{qd} AS {s}.{qe}")).await;
        // A domain over an array: its arrays are left as they are (the element's base is
        // itself an array, and no cast reaches it from `character varying[]`).
        fx.run(&format!("CREATE DOMAIN {s}.darr AS varchar(5)[]"))
            .await;
        let t = fx.q("arr");
        fx.run(&format!(
            "CREATE TABLE {t} (k {s}.d5[] PRIMARY KEY, n {s}.dn[], m {s}.{qd}[], \
             dd {s}.darr[], v int)"
        ))
        .await;
        fx.run(&format!(
            "INSERT INTO {t} VALUES ('{{ab}}', '{{1.5}}', '{{happy}}', NULL, 1), \
             ('{{abc}}', '{{2.5}}', '{{sad}}', NULL, 2)"
        ))
        .await;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("arr")).await.unwrap();
        let base = |c: &str| info.column(c).unwrap().base_type.clone();
        assert_eq!(base("k"), "character varying[]");
        assert_eq!(base("n"), "numeric[]");
        let m = base("m");
        assert!(m.ends_with("[]") && !m.contains("over"), "{m}");
        assert!(m.contains(&weird_enum.replace('"', "\"\"")), "{m}");
        assert!(base("dd").contains("darr"), "{}", base("dd"));

        // Writes: the column applies the domain's modifier and checks.
        let o = fx
            .apply(
                "arr",
                vec![update(
                    RowKey(vec![("k".into(), CellValue::Text("{abc}".into()))]),
                    &[("k", text("{abcdefgh}"))],
                )],
            )
            .await;
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.error.expect("error").kind, ErrorKind::Query);
        let o = fx
            .apply(
                "arr",
                vec![update(
                    RowKey(vec![("k".into(), CellValue::Text("{abc}".into()))]),
                    &[("m", text("{nope}"))],
                )],
            )
            .await;
        assert!(!o.applied, "{o:?}");
        let rs = fx.page("arr").await;
        let at = (0..rs.rows.len())
            .find(|&i| cell(&rs, i, "v") == CellValue::Int(2))
            .unwrap();
        let loaded = key(&rs, at, &["k"]);
        let o = fx
            .apply(
                "arr",
                vec![update(
                    loaded.clone(),
                    &[("n", text("{1.005}")), ("m", text("{happy,sad}"))],
                )],
            )
            .await;
        assert!(o.applied, "{o:?}");
        assert_eq!(o.affected, vec![1]);
        let rs = fx.page("arr").await;
        let at = (0..rs.rows.len())
            .find(|&i| cell(&rs, i, "v") == CellValue::Int(2))
            .unwrap();
        assert_eq!(as_str(&cell(&rs, at, "n")), "{1.01}");
        assert_eq!(as_str(&cell(&rs, at, "m")), "{happy,sad}");
        let other = 1 - at;
        assert_eq!(as_str(&cell(&rs, other, "m")), "{happy}");

        // The preview shows the casts that run: the value written as the element's base
        // type, the key compared as the column's own type (its index stays usable).
        let own = info.column("k").unwrap().type_name.clone();
        assert!(own.ends_with(".d5[]"), "{own}");
        let preview = fx
            .mgr
            .changes_preview(
                &fx.ws,
                &fx.obj("arr"),
                &[update(loaded.clone(), &[("k", text("{xyz}"))])],
            )
            .await
            .unwrap();
        assert_eq!(
            preview,
            [format!(
                "UPDATE {t} SET \"k\" = CAST('{{xyz}}'::text AS character varying[]) WHERE \
                 \"k\" = CAST('{{abc}}'::text AS {own})"
            )]
        );

        // Filters compare whole values: a value longer than the domain matches nothing.
        let filtered = |column: &str, value: &str| {
            let req = PageRequest {
                object: fx.obj("arr"),
                limit: 300,
                offset: 0,
                sort: None,
                filters: vec![Filter {
                    column: Some(column.into()),
                    op: FilterOp::Eq,
                    values: vec![value.into()],
                }],
                combine: FilterCombine::And,
            };
            let (mgr, ws) = (fx.mgr.clone(), fx.ws.clone());
            async move { mgr.table_page(&ws, &req).await.map(|rs| rs.rows.len()) }
        };
        assert_eq!(filtered("k", "{abcdefgh}").await.unwrap(), 0);
        assert_eq!(filtered("k", "{abc}").await.unwrap(), 1);
        assert_eq!(filtered("m", "{happy}").await.unwrap(), 1);

        // Deleting by the array key hits exactly its row.
        let o = fx
            .apply("arr", vec![RowChange::Delete { key: loaded }])
            .await;
        assert!(o.applied, "{o:?}");
        assert_eq!(fx.page("arr").await.rows.len(), 1);
    }
}

/// MySQL / MariaDB show a FLOAT rounded to 6 significant digits: 123456.789, 123456.8 and
/// 123457 all read `123457`, so no comparison with the loaded value finds exactly one of
/// them (comparing with it as a FLOAT would even hit the 123457 row for the others). An
/// edit by such a key is refused before anything runs; DOUBLE keys stay editable.
#[tokio::test]
async fn mysql_float_keys_are_refused() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        let t = fx.q("fk");
        fx.run(&format!("CREATE TABLE {t} (k FLOAT PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!(
            "INSERT INTO {t} VALUES (123456.789, 1), (123456.8, 2), (123457, 3)"
        ))
        .await;
        let rs = fx.page("fk").await;
        let first = (0..rs.rows.len())
            .find(|&i| cell(&rs, i, "v") == CellValue::Int(1))
            .unwrap();
        let loaded = key(&rs, first, &["k"]);
        let e = fx
            .mgr
            .changes_apply(
                &fx.ws,
                &fx.obj("fk"),
                &[update(loaded.clone(), &[("v", text("9"))])],
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}");
        assert_eq!(
            e.message,
            "change 0: row key column k is FLOAT: its values are shown rounded, so its row \
             cannot be found exactly",
            "{kind:?}"
        );
        let e = fx
            .mgr
            .cell_value(&fx.ws, &fx.obj("fk"), &loaded, "v")
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}");
        // Nothing was written.
        let rs = fx.page("fk").await;
        let mut vs: Vec<i64> = (0..rs.rows.len())
            .map(|i| int(&cell(&rs, i, "v")))
            .collect();
        vs.sort();
        assert_eq!(vs, [1, 2, 3], "{kind:?}");
    }
}

/// A SQLite column without type affinity compares what it stores as is: an integer key is
/// found as an integer (not as the text `'42'`, another key of the same table), a real as
/// a real, a text as a text.
#[tokio::test]
async fn sqlite_untyped_keys_hit_exactly_their_row() {
    let fx = sqlite_fixture().await;
    let literals = ["42", "'42'", "1.5", "'1.5'", "-7"];
    for (i, ty) in ["", "BLOB"].into_iter().enumerate() {
        for target in 0..literals.len() {
            let name = format!("u{i}_{target}");
            key_hits_one_row(&fx, &name, ty, &literals, target).await;
        }
    }
}

/// An UPDATE / DELETE that touched no row although its row is still there was skipped by
/// the database (a PostgreSQL BEFORE trigger returning NULL, a rule, SQLite's
/// `RAISE(IGNORE)`): reported as such, not as a row deleted or re-keyed meanwhile.
#[tokio::test]
async fn rows_skipped_by_the_database_are_not_reported_as_stale() {
    let mut fixtures = Vec::new();
    for url in pg_urls() {
        fixtures.push(pg_fixture(&url).await);
    }
    fixtures.push(sqlite_fixture().await);
    for fx in fixtures {
        let k = fx.kind;
        let t = fx.q("sk");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
            .await;
        match fx.d() {
            Dialect::Postgres => {
                let s = quote_ident(Dialect::Postgres, &fx.schema);
                fx.run(&format!(
                    "CREATE FUNCTION {s}.skip() RETURNS trigger LANGUAGE plpgsql \
                     AS $$BEGIN RETURN NULL; END$$"
                ))
                .await;
                fx.run(&format!(
                    "CREATE TRIGGER skip_u BEFORE UPDATE ON {t} FOR EACH ROW \
                     WHEN (NEW.v = 99) EXECUTE FUNCTION {s}.skip()"
                ))
                .await;
                fx.run(&format!(
                    "CREATE TRIGGER skip_d BEFORE DELETE ON {t} FOR EACH ROW \
                     WHEN (OLD.v = 2) EXECUTE FUNCTION {s}.skip()"
                ))
                .await;
            }
            _ => {
                fx.run(&format!(
                    "CREATE TRIGGER skip_u BEFORE UPDATE ON {t} WHEN NEW.v = 99 \
                     BEGIN SELECT RAISE(IGNORE); END"
                ))
                .await;
                fx.run(&format!(
                    "CREATE TRIGGER skip_d BEFORE DELETE ON {t} WHEN OLD.v = 2 \
                     BEGIN SELECT RAISE(IGNORE); END"
                ))
                .await;
            }
        }
        let skipped = |o: &ApplyOutcome, index: usize, affected: &[u64]| {
            assert!(!o.applied, "{k:?}: {o:?}");
            assert_eq!(o.failed_index, Some(index), "{k:?}");
            assert_eq!(o.affected, affected, "{k:?}");
            let e = o.error.as_ref().expect("error");
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Query, SKIPPED_ROW),
                "{k:?}"
            );
        };
        // The second change is skipped: the first is rolled back with it.
        let o = fx
            .apply(
                "sk",
                vec![
                    update(int_key(2), &[("v", text("20"))]),
                    update(int_key(1), &[("v", text("99"))]),
                ],
            )
            .await;
        skipped(&o, 1, &[1, 0]);
        let o = fx
            .apply("sk", vec![RowChange::Delete { key: int_key(2) }])
            .await;
        skipped(&o, 0, &[0]);
        let rs = fx.page("sk").await;
        assert_eq!(cell(&rs, 0, "v"), CellValue::Int(1), "{k:?}");
        assert_eq!(cell(&rs, 1, "v"), CellValue::Int(2), "{k:?}");
        // A row that is gone is still a stale row.
        let o = fx
            .apply("sk", vec![update(int_key(7), &[("v", text("99"))])])
            .await;
        assert!(!o.applied, "{k:?}");
        assert_eq!(o.error.expect("error").message, STALE_ROW, "{k:?}");
        // Changes the triggers let through still apply.
        fx.apply_ok("sk", vec![update(int_key(1), &[("v", text("5"))])])
            .await;
    }
}

/// A failed change whose server error says a column or table is gone drops the cached
/// metadata by its SQLSTATE, so a server answering in another language does too.
#[tokio::test]
async fn localized_schema_change_errors_invalidate_cached_table_info() {
    for fx in all_fixtures().await {
        let k = fx.kind;
        if fx.d() == Dialect::MySql {
            // MySQL 8.4 and MariaDB 11.4 ship French messages: "Champ 'w' inconnu…".
            let browse = fx.mgr.browse(&fx.ws).await.unwrap();
            browse
                .execute("SET SESSION lc_messages = 'fr_FR'")
                .await
                .unwrap();
        }
        let t = fx.q("lsc");
        fx.run(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, v int, w int)"
        ))
        .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1, 1)")).await;
        let obj = fx.obj("lsc");
        let before = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        assert!(before.column("w").is_some(), "{k:?}");
        fx.run(&format!("ALTER TABLE {t} DROP COLUMN w")).await;
        // Without the table check (#791), which refuses this on MySQL / MariaDB and SQLite
        // before the database is asked: what the database says is what is tested here.
        let o = fx
            .mgr
            .changes_apply_unchecked(&fx.ws, &obj, &[update(int_key(1), &[("w", text("2"))])], false)
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(!o.applied, "{k:?}");
        let e = o.error.expect("error");
        assert_eq!(e.kind, ErrorKind::Query, "{k:?}");
        let want = match fx.d() {
            Dialect::Postgres => Some("42703"),
            Dialect::MySql => Some("42S22"),
            _ => None,
        };
        assert_eq!(e.sqlstate.as_deref(), want, "{k:?}: {}", e.message);
        if fx.d() == Dialect::MySql {
            assert_eq!(e.code, Some(1054), "{k:?}");
        }
        if fx.d() == Dialect::MySql {
            assert!(
                !e.message.to_ascii_lowercase().contains("unknown"),
                "{k:?}: {}",
                e.message
            );
        }
        let after = fx.mgr.table_info(&fx.ws, &obj).await.unwrap();
        assert!(after.column("w").is_none(), "{k:?}: cache not invalidated");
    }
}

/// The server closed the idle browse connection (MySQL / MariaDB only find out on the next
/// statement): the first commit learns it before sending any change, and is sent once more
/// on a fresh connection, under the confirmation already given, instead of ending with an
/// unknown outcome.
#[tokio::test]
async fn first_commit_after_an_idle_kill_runs_on_a_fresh_connection() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let k = fx.kind;
        let t = fx.q("idle");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        // Metadata cached: the commit's first contact with the server is its own.
        assert_eq!(fx.page("idle").await.rows.len(), 1, "{k:?}");
        let old = kill_browse(&fx).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let o = fx
            .mgr
            .changes_apply(
                &fx.ws,
                &fx.obj("idle"),
                &[update(int_key(1), &[("v", text("2"))])],
                true,
            )
            .await
            .unwrap_or_else(|e| panic!("{k:?}: {e:?}"));
        assert!(o.applied, "{k:?}: {o:?}");
        assert_eq!(o.affected, vec![1], "{k:?}");
        assert_ne!(browse_backend_id(&fx).await, old, "{k:?}");
        assert_eq!(
            cell(&fx.page("idle").await, 0, "v"),
            CellValue::Int(2),
            "{k:?}"
        );
    }
}

/// A connection lost once a change may have reached the server is never retried: the
/// outcome stays unknown (`ConnectionLost`), and nothing else was written.
#[tokio::test]
async fn commit_lost_after_sending_is_not_retried() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let k = fx.kind;
        let t = fx.q("mid");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1), (2, 2)"))
            .await;
        assert_eq!(fx.page("mid").await.rows.len(), 2, "{k:?}");
        let id = browse_backend_id(&fx).await;
        // Someone else holds row 1: the commit sends row 2's change, then waits.
        fx.run(fx.pick("BEGIN", "START TRANSACTION", "")).await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;
        let (mgr, ws, obj) = (fx.mgr.clone(), fx.ws.clone(), fx.obj("mid"));
        let changes = vec![
            update(int_key(2), &[("v", text("20"))]),
            update(int_key(1), &[("v", text("11"))]),
        ];
        let running =
            tokio::spawn(async move { mgr.changes_apply(&ws, &obj, &changes, false).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(
            !running.is_finished(),
            "{k:?}: the commit must wait for the lock"
        );
        let kill = match fx.d() {
            Dialect::Postgres => format!("SELECT pg_terminate_backend({id})"),
            _ => format!("KILL {id}"),
        };
        // From another connection: the setup one is inside its transaction.
        let killer = match fx.d() {
            Dialect::Postgres => connect_postgres(&fx._cleanup.as_ref().unwrap().params).await,
            _ => connect_mysql(&fx._cleanup.as_ref().unwrap().params).await,
        }
        .unwrap();
        killer.execute(&kill).await.unwrap();
        let _ = killer.close().await;
        let res = tokio::time::timeout(WAIT, running)
            .await
            .expect("the commit must end")
            .unwrap();
        fx.run("ROLLBACK").await;
        let e = res.expect_err("a commit lost after sending is not retried");
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{k:?}: {e:?}");
        let rs = fx.page("mid").await;
        assert_eq!(cell(&rs, 0, "v"), CellValue::Int(1), "{k:?}");
        assert_eq!(cell(&rs, 1, "v"), CellValue::Int(2), "{k:?}");
    }
}

/// SQLite lets a primary key that is not an INTEGER PRIMARY KEY hold NULL (in a rowid
/// table): such a row is edited by its rowid, which the page hands over apart from the
/// columns. `k IS NULL AND rowid = …` matches one row at most (the rowid is unique), and
/// never another row whose key is not NULL. WITHOUT ROWID tables refuse a rowid (their key
/// is NOT NULL); the page of a table whose key cannot hold NULL carries no rowids.
#[tokio::test]
async fn sqlite_rows_with_a_null_key_are_edited_by_rowid() {
    let fx = sqlite_fixture().await;
    let t = fx.q("nk");
    fx.run(&format!("CREATE TABLE {t} (code text PRIMARY KEY, v int)"))
        .await;
    fx.run(&format!(
        "INSERT INTO {t} VALUES (NULL, 1), (NULL, 2), ('x', 3)"
    ))
    .await;
    let req = |name: &str| PageRequest {
        object: fx.obj(name),
        limit: 300,
        offset: 0,
        sort: None,
        filters: vec![],
        combine: FilterCombine::And,
    };
    let page = fx.mgr.table_page_keyed(&fx.ws, &req("nk")).await.unwrap();
    let names: Vec<&str> = page
        .result
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(names, ["code", "v"]);
    assert!(page.result.rows.iter().all(|r| r.len() == 2));
    let ids = page.row_ids.clone().expect("rowids");
    assert_eq!(ids.column, "rowid");
    assert_eq!(ids.values.len(), 3);
    // The plain page is the same without them.
    assert_eq!(fx.page("nk").await, page.result);
    let rs = &page.result;
    let at = |v: i64| {
        (0..rs.rows.len())
            .find(|&i| cell(rs, i, "v") == CellValue::Int(v))
            .unwrap()
    };
    let with_rowid = |row: usize| {
        let mut k = key(rs, row, &["code"]);
        k.0.push((ids.column.clone(), ids.values[row].clone()));
        k
    };

    // A NULL key without its rowid cannot be found.
    let e = fx
        .mgr
        .changes_apply(
            &fx.ws,
            &fx.obj("nk"),
            &[update(key(rs, at(2), &["code"]), &[("v", text("9"))])],
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (
            ErrorKind::Invalid,
            "change 0: row has a NULL key: it cannot be edited"
        )
    );
    let two = with_rowid(at(2));
    let o = fx
        .apply("nk", vec![update(two.clone(), &[("v", text("20"))])])
        .await;
    assert!(o.applied, "{o:?}");
    assert_eq!(o.affected, vec![1]);
    // The full value of a cell is found the same way.
    assert_eq!(
        fx.mgr
            .cell_value(&fx.ws, &fx.obj("nk"), &two, "v")
            .await
            .unwrap(),
        CellValue::Int(20)
    );
    // The key column itself can be given a value.
    let one = with_rowid(at(1));
    let o = fx
        .apply("nk", vec![update(one, &[("code", text("a"))])])
        .await;
    assert!(o.applied, "{o:?}");
    let rs2 = fx.page("nk").await;
    let mut seen: Vec<(String, i64)> = (0..rs2.rows.len())
        .map(|i| {
            let code = match cell(&rs2, i, "code") {
                CellValue::Null => "NULL".to_string(),
                c => as_str(&c).to_string(),
            };
            (code, int(&cell(&rs2, i, "v")))
        })
        .collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            ("NULL".to_string(), 20),
            ("a".to_string(), 1),
            ("x".to_string(), 3)
        ]
    );
    // The rowid of a row whose key is not NULL: `code IS NULL` keeps it out.
    let mut wrong = key(rs, at(2), &["code"]);
    wrong
        .0
        .push((ids.column.clone(), ids.values[at(3)].clone()));
    let o = fx.apply("nk", vec![RowChange::Delete { key: wrong }]).await;
    assert!(!o.applied, "{o:?}");
    assert_eq!(o.error.expect("error").message, STALE_ROW);
    // The preview shows how the row is found.
    let preview = fx
        .mgr
        .changes_preview(
            &fx.ws,
            &fx.obj("nk"),
            &[RowChange::Delete { key: two.clone() }],
        )
        .await
        .unwrap();
    let id = match &two.0[1].1 {
        CellValue::Int(n) => *n,
        other => panic!("rowid {other:?}"),
    };
    assert_eq!(
        preview,
        [format!(
            "DELETE FROM {t} WHERE \"code\" IS NULL AND rowid = CAST('{id}' AS INTEGER) + 0"
        )]
    );
    fx.apply_ok("nk", vec![RowChange::Delete { key: two }])
        .await;
    assert_eq!(fx.page("nk").await.rows.len(), 2);

    // WITHOUT ROWID: no rowid to give, and none taken.
    let w = fx.q("wr");
    fx.run(&format!(
        "CREATE TABLE {w} (code text PRIMARY KEY, v int) WITHOUT ROWID"
    ))
    .await;
    fx.run(&format!("INSERT INTO {w} VALUES ('a', 1)")).await;
    let page = fx.mgr.table_page_keyed(&fx.ws, &req("wr")).await.unwrap();
    assert!(page.row_ids.is_none());
    let k = RowKey(vec![
        ("code".into(), CellValue::Text("a".into())),
        ("rowid".into(), CellValue::Int(1)),
    ]);
    let e = fx
        .mgr
        .changes_apply(
            &fx.ws,
            &fx.obj("wr"),
            &[update(k, &[("v", text("2"))])],
            false,
        )
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (
            ErrorKind::Invalid,
            "change 0: the table has no rowid (WITHOUT ROWID): its rows are found by their key only"
        )
    );
    // A key that cannot hold NULL needs no rowid.
    let ip = fx.q("ip");
    fx.run(&format!(
        "CREATE TABLE {ip} (id INTEGER PRIMARY KEY, v int)"
    ))
    .await;
    fx.run(&format!("INSERT INTO {ip} VALUES (1, 1)")).await;
    let page = fx.mgr.table_page_keyed(&fx.ws, &req("ip")).await.unwrap();
    assert!(page.row_ids.is_none());
    assert_eq!(page.result.columns.len(), 2);
}

/// Pages of the other engines carry no rowids.
#[tokio::test]
async fn server_pages_carry_no_rowids() {
    for fx in all_fixtures().await {
        if fx.d() == Dialect::Sqlite {
            continue;
        }
        let t = fx.q("pr");
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        let page = fx
            .mgr
            .table_page_keyed(
                &fx.ws,
                &PageRequest {
                    object: fx.obj("pr"),
                    limit: 300,
                    offset: 0,
                    sort: None,
                    filters: vec![],
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap();
        assert!(page.row_ids.is_none(), "{:?}", fx.kind);
    }
}

// ---------------------------------------------------------------------------------------
// Review of #46 (PR #529): a retry never changes database, rowids never leak into a page,
// STRICT `ANY` keys, domain-array keys keep their index
// ---------------------------------------------------------------------------------------

/// `SELECT v FROM public.r46 WHERE id = 1` in database `db`.
async fn v_in(params: &ConnectParams, db: &str) -> CellValue {
    let mut p = params.clone();
    p.database = Some(db.into());
    let s = connect_postgres(&p).await.unwrap();
    let rs = s
        .query(&Statement {
            sql: "SELECT v FROM public.r46 WHERE id = 1".into(),
            params: vec![],
        })
        .await
        .unwrap();
    let _ = s.close().await;
    rs.rows[0][0].clone()
}

/// Two new databases `<tag>_a` and `<tag>_b` on the server of `params`, each with
/// `public.r46 (id, v)` holding `(1, 1)`, dropped when the returned cleanups are.
async fn two_databases(
    params: &ConnectParams,
    admin: &dyn Session,
) -> (String, String, Vec<Cleanup>) {
    let tag = unique_schema();
    let (a, b) = (format!("{tag}_a"), format!("{tag}_b"));
    let mut cleanups = Vec::new();
    for db in [&a, &b] {
        admin
            .execute(&format!("CREATE DATABASE {db}"))
            .await
            .unwrap();
        cleanups.push(Cleanup {
            params: params.clone(),
            sql: format!("DROP DATABASE IF EXISTS {db} WITH (FORCE)"),
        });
        let mut p = params.clone();
        p.database = Some(db.clone());
        let s = connect_postgres(&p).await.unwrap();
        s.execute("CREATE TABLE public.r46 (id int PRIMARY KEY, v int)")
            .await
            .unwrap();
        s.execute("INSERT INTO public.r46 VALUES (1, 1)")
            .await
            .unwrap();
        let _ = s.close().await;
    }
    (a, b, cleanups)
}

/// A statement that ignores cancel requests for about 3 s (each `query_canceled` is
/// trapped), then ends: a hung read, bounded so the server never keeps it.
const STUBBORN: &str = "DO $$ BEGIN FOR i IN 1..30 LOOP BEGIN PERFORM pg_sleep(0.1); \
                        EXCEPTION WHEN query_canceled THEN NULL; END; END LOOP; END $$";

/// Waits (at most `WAIT`) until the workspace's browse connection is on `db`.
async fn until_on(mgr: &SessionManager, ws: &str, db: &str) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while mgr.workspace_database(ws).unwrap().as_deref() != Some(db) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the switch never swapped"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// #542: a switch is one step for commits. While it runs (here: swapped already, still
/// closing the old connection, whose hung statement ignores the cancel; the window during
/// which the UI still shows database A), a commit is refused, never applied to the new
/// database B; so are a second switch and a reconnect. Then the switch completes within
/// its bound, and a switch back works.
#[tokio::test]
async fn a_commit_sent_while_the_database_switches_is_refused() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        let (a, b, cleanups) = two_databases(&params, admin.as_ref()).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut pa = params.clone();
        pa.database = Some(a.clone());
        let ws = open(
            &mgr,
            config(DriverKind::Postgres, Some(&pa), None),
            pa.password.clone(),
        )
        .await;
        let obj = ObjectRef {
            schema: Some("public".into()),
            name: "r46".into(),
        };
        let browse = mgr.browse(&ws).await.unwrap();
        let hung = tokio::spawn(async move { browse.execute(STUBBORN).await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (m2, ws2, b2) = (mgr.clone(), ws.clone(), b.clone());
        let started = tokio::time::Instant::now();
        let switch = tokio::spawn(async move { m2.switch_database(&ws2, &b2).await });
        until_on(&mgr, &ws, &b).await;
        assert!(
            !switch.is_finished(),
            "the switch must still be closing the old connection"
        );
        let commit = mgr
            .changes_apply(&ws, &obj, &[update(int_key(1), &[("v", text("2"))])], true)
            .await;
        let second = mgr.switch_database(&ws, &a).await;
        let reconnect = mgr.reconnect_workspace(&ws).await;
        let switched = tokio::time::timeout(WAIT, switch)
            .await
            .expect("the switch must end")
            .unwrap();
        let took = started.elapsed();
        let _ = hung.await;
        let back = mgr.switch_database(&ws, &a).await;
        let (va, vb) = (v_in(&params, &a).await, v_in(&params, &b).await);
        let _ = mgr.close_workspace(&ws).await;
        let _ = admin.close().await;
        assert_eq!(vb, CellValue::Int(1), "database B was written: {commit:?}");
        assert_eq!(va, CellValue::Int(1), "{commit:?}");
        let refused = |r: Result<(), tablemax_lib::error::AppError>, what: &str| {
            let e = r.err().unwrap_or_else(|| panic!("{what} must be refused"));
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, SWITCH_RUNNING),
                "{what}"
            );
        };
        refused(commit.map(|_| ()), "the commit");
        refused(second.map(|_| ()), "a second switch");
        refused(reconnect.map(|_| ()), "a reconnect");
        assert_eq!(switched.unwrap().database.as_deref(), Some(b.as_str()));
        assert!(took < Duration::from_secs(12), "the switch waited {took:?}");
        assert_eq!(back.unwrap().database.as_deref(), Some(a.as_str()));
        drop(cleanups);
    }
}

/// #542: a read in flight on the browse connection when the database switches (here a hung
/// statement, then `current_database()`) is never answered from the new database: not
/// retried there when the old connection is closed under it, its answer dropped
/// (`Cancelled`, [`DATABASE_CHANGED_DURING_READ`]). The switch does not wait for it.
#[tokio::test]
async fn a_read_in_flight_during_a_switch_is_not_answered_from_the_new_database() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        let (a, b, cleanups) = two_databases(&params, admin.as_ref()).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut pa = params.clone();
        pa.database = Some(a.clone());
        let ws = open(
            &mgr,
            config(DriverKind::Postgres, Some(&pa), None),
            pa.password.clone(),
        )
        .await;
        let (m2, ws2) = (mgr.clone(), ws.clone());
        let read = tokio::spawn(async move {
            m2.on_browse(&ws2, |s| async move {
                s.execute(STUBBORN).await?;
                let rs = s
                    .query(&Statement {
                        sql: "SELECT current_database()::text".into(),
                        params: vec![],
                    })
                    .await?;
                Ok(rs.rows[0][0].clone())
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let started = tokio::time::Instant::now();
        let switched = mgr.switch_database(&ws, &b).await;
        let took = started.elapsed();
        let got = tokio::time::timeout(WAIT, read)
            .await
            .expect("the read must end")
            .unwrap();
        // The workspace reads database B now.
        let now = mgr
            .on_browse(&ws, |s| async move {
                let rs = s
                    .query(&Statement {
                        sql: "SELECT current_database()::text".into(),
                        params: vec![],
                    })
                    .await?;
                Ok(rs.rows[0][0].clone())
            })
            .await;
        let _ = mgr.close_workspace(&ws).await;
        let _ = admin.close().await;
        switched.unwrap();
        assert!(took < Duration::from_secs(12), "the switch waited {took:?}");
        let e = got.expect_err("a read started on A must not be answered from B");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Cancelled, DATABASE_CHANGED_DURING_READ)
        );
        assert_eq!(now.unwrap(), CellValue::Text(b.clone()));
        drop(cleanups);
    }
}

/// #725: after a switch from A to B, a commit (rows or structure) or a preview from a tab
/// opened on A is refused before anything is built or run, so B's same-named table keeps
/// its rows; one that names no database is refused too. A commit naming B is applied there.
#[tokio::test]
async fn a_commit_for_the_database_switched_from_is_refused() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        let (a, b, cleanups) = two_databases(&params, admin.as_ref()).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut pa = params.clone();
        pa.database = Some(a.clone());
        let ws = open(
            &mgr,
            config(DriverKind::Postgres, Some(&pa), None),
            pa.password.clone(),
        )
        .await;
        let obj = ObjectRef {
            schema: Some("public".into()),
            name: "r46".into(),
        };
        let set_v = |v: &str| [update(int_key(1), &[("v", text(v))])];
        let comment = [AlterOp::AlterColumn {
            name: "v".into(),
            patch: ColumnPatch {
                comment: Some("725".into()),
                ..ColumnPatch::default()
            },
        }];
        let switched = mgr.switch_database(&ws, &b).await.unwrap();
        assert_eq!(switched.database.as_deref(), Some(b.as_str()));
        // The same server: the tabs of both databases record the same target.
        let target = Some(switched.target.as_str());
        let mut refusals = Vec::new();
        for tab in [Some(a.as_str()), None] {
            refusals.push(
                mgr.changes_apply_on(&ws, &TabPlace::new(tab, target), &obj, &set_v("2"), true, None)
                    .await
                    .map(drop),
            );
            refusals.push(
                mgr.changes_preview_on(&ws, &TabPlace::new(tab, target), &obj, &set_v("2"))
                    .await
                    .map(drop),
            );
            refusals.push(
                mgr.structure_apply_on(&ws, &TabPlace::new(tab, target), &obj, &comment, false, None)
                    .await
                    .map(drop),
            );
            refusals.push(
                mgr.structure_preview_on(&ws, &TabPlace::new(tab, target), &obj, &comment)
                    .await
                    .map(drop),
            );
        }
        let (va, vb) = (v_in(&params, &a).await, v_in(&params, &b).await);
        // The tab of database B: its commit is applied there, its structure commit gets past
        // the database check (PostgreSQL structure editing decides the rest).
        let id = identity(&mgr, &ws, &obj).await;
        let applied = mgr
            .changes_apply_on(&ws, &TabPlace::new(Some(b.as_str()), target), &obj, &set_v("3"), true, id.as_deref())
            .await;
        let vb_after = v_in(&params, &b).await;
        let structure = mgr
            .structure_preview_on(&ws, &TabPlace::new(Some(b.as_str()), target), &obj, &comment)
            .await;
        let va_after = v_in(&params, &a).await;
        let _ = mgr.close_workspace(&ws).await;
        let _ = admin.close().await;
        for (i, r) in refusals.into_iter().enumerate() {
            let e = r.expect_err("a call for database A must be refused");
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, TAB_ON_OTHER_DATABASE),
                "call {i}"
            );
        }
        assert_eq!(vb, CellValue::Int(1), "database B was written");
        assert_eq!(va, CellValue::Int(1));
        assert!(applied.unwrap().applied);
        assert_eq!(vb_after, CellValue::Int(3));
        assert_eq!(va_after, CellValue::Int(1));
        if let Err(e) = structure {
            assert_ne!(e.message, TAB_ON_OTHER_DATABASE);
        }
        drop(cleanups);
    }
}

/// #725 for Truncate / Drop table: after a switch from A to B, the preview and the apply from
/// a table opened on A (or naming no database) are refused before anything is read or run,
/// so the same-named table of B keeps its rows and still exists.
#[tokio::test]
async fn a_truncate_or_drop_for_the_database_switched_from_is_refused() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        let (a, b, cleanups) = two_databases(&params, admin.as_ref()).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut pa = params.clone();
        pa.database = Some(a.clone());
        let ws = open(
            &mgr,
            config(DriverKind::Postgres, Some(&pa), None),
            pa.password.clone(),
        )
        .await;
        let obj = ObjectRef {
            schema: Some("public".into()),
            name: "r46".into(),
        };
        let shown = StructurePreview {
            statements: vec!["TRUNCATE TABLE \"public\".\"r46\"".into()],
            transactional: true,
            notes: vec![],
        };
        let truncate = TableAction::Truncate {
            cascade: false,
            restart_identity: false,
        };
        let drop_table = TableAction::Drop { cascade: false };
        let switched = mgr.switch_database(&ws, &b).await.unwrap();
        let target = Some(switched.target.as_str());
        let mut refusals = Vec::new();
        for tab in [Some(a.as_str()), None] {
            let place = TabPlace::new(tab, target);
            for action in [&truncate, &drop_table] {
                refusals.push(
                    mgr.table_action_preview_on(&ws, &place, &obj, action)
                        .await
                        .map(drop),
                );
                for confirmed in [true, false] {
                    refusals.push(
                        mgr.table_action_apply_on(
                            &ws,
                            &place,
                            &obj,
                            action,
                            confirmed,
                            Some("x/1"),
                            Some(&shown),
                        )
                        .await
                        .map(drop),
                    );
                }
            }
        }
        let (va, vb) = (v_in(&params, &a).await, v_in(&params, &b).await);
        // The tab of database B gets past the database check.
        let on_b = mgr
            .table_action_preview_on(&ws, &TabPlace::new(Some(b.as_str()), target), &obj, &truncate)
            .await;
        let _ = mgr.close_workspace(&ws).await;
        let _ = admin.close().await;
        for (i, r) in refusals.into_iter().enumerate() {
            let e = r.expect_err("a call for database A must be refused");
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, TAB_ON_OTHER_DATABASE),
                "call {i}"
            );
        }
        assert_eq!(vb, CellValue::Int(1), "database B lost its row or its table");
        assert_eq!(va, CellValue::Int(1));
        if let Err(e) = on_b {
            assert_ne!(e.message, TAB_ON_OTHER_DATABASE);
        }
        drop(cleanups);
    }
}

/// A database switch while a commit waits for the browse connection (queued behind a
/// read) is refused: the commit can never end up on the other database's connection
/// (found closed, it would count as "nothing sent" and be sent again there).
#[tokio::test]
async fn switching_database_during_a_commit_is_refused() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        let (a, b, cleanups) = two_databases(&params, admin.as_ref()).await;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut pa = params.clone();
        pa.database = Some(a.clone());
        let ws = open(
            &mgr,
            config(DriverKind::Postgres, Some(&pa), None),
            pa.password.clone(),
        )
        .await;
        let obj = ObjectRef {
            schema: Some("public".into()),
            name: "r46".into(),
        };
        let req = PageRequest {
            object: obj.clone(),
            limit: 300,
            offset: 0,
            sort: None,
            filters: vec![],
            combine: FilterCombine::And,
        };
        mgr.table_page(&ws, &req).await.unwrap();
        // A read in flight on the browse connection: the commit waits behind it.
        let browse = mgr.browse(&ws).await.unwrap();
        let sleeper = tokio::spawn(async move {
            browse
                .query(&Statement {
                    sql: "SELECT pg_sleep(3)".into(),
                    params: vec![],
                })
                .await
        });
        tokio::time::sleep(Duration::from_millis(400)).await;
        let (m2, ws2, o2) = (mgr.clone(), ws.clone(), obj.clone());
        let commit = tokio::spawn(async move {
            m2.changes_apply(&ws2, &o2, &[update(int_key(1), &[("v", text("2"))])], true)
                .await
        });
        tokio::time::sleep(Duration::from_millis(400)).await;
        let switched = mgr.switch_database(&ws, &b).await;
        let out = tokio::time::timeout(WAIT, commit)
            .await
            .expect("the commit must end")
            .unwrap();
        let _ = sleeper.await;
        let (va, vb) = (v_in(&params, &a).await, v_in(&params, &b).await);
        let _ = mgr.close_workspace(&ws).await;
        let _ = admin.close().await;
        assert_eq!(vb, CellValue::Int(1), "database B was written: {out:?}");
        let e = switched.expect_err("the switch must be refused while the commit runs");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_DURING_COMMIT)
        );
        let o = out.unwrap();
        assert!(o.applied, "{o:?}");
        assert_eq!(va, CellValue::Int(2));
        drop(cleanups);
    }
}

/// SQLite reports any rowid name as `rowid` in a result: the page's rowid comes under a
/// fixed alias and is taken out by position, so a column named `rowid`, `_rowid_` or `oid`
/// never loses its values to it and the rowid never shows as a column. With all three
/// names taken, no rowid is reachable: a row whose key is NULL is refused.
#[tokio::test]
async fn shadowed_rowid_names_never_leak_into_the_page() {
    let fx = sqlite_fixture().await;
    let shadows: [&[&str]; 4] = [
        &["rowid"],
        &["_rowid_"],
        &["oid"],
        &["rowid", "_rowid_", "oid"],
    ];
    for (n, names) in shadows.into_iter().enumerate() {
        let name = format!("sh{n}");
        let t = fx.q(&name);
        let extra: Vec<String> = names.iter().map(|c| format!("\"{c}\" text")).collect();
        fx.run(&format!(
            "CREATE TABLE {t} ({}, code text PRIMARY KEY, v int)",
            extra.join(", ")
        ))
        .await;
        let vals = |code: &str, v: i64| {
            let own: Vec<String> = names.iter().map(|c| format!("'{c}-{v}'")).collect();
            format!("({}, {code}, {v})", own.join(", "))
        };
        fx.run(&format!(
            "INSERT INTO {t} VALUES {}, {}, {}",
            vals("NULL", 1),
            vals("NULL", 2),
            vals("'k'", 3)
        ))
        .await;
        let page = fx
            .mgr
            .table_page_keyed(
                &fx.ws,
                &PageRequest {
                    object: fx.obj(&name),
                    limit: 300,
                    offset: 0,
                    sort: None,
                    filters: vec![],
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap();
        let mut want: Vec<String> = names.iter().map(|c| c.to_string()).collect();
        want.extend(["code".to_string(), "v".to_string()]);
        let got: Vec<String> = page.result.columns.iter().map(|c| c.name.clone()).collect();
        assert_eq!(got, want, "{names:?}");
        let rs = &page.result;
        assert!(rs.rows.iter().all(|r| r.len() == want.len()), "{names:?}");
        let at = |v: i64| {
            (0..rs.rows.len())
                .find(|&i| cell(rs, i, "v") == CellValue::Int(v))
                .unwrap()
        };
        // The user's own columns keep their values.
        for c in names {
            assert_eq!(
                cell(rs, at(2), c),
                CellValue::Text(format!("{c}-2")),
                "{names:?}"
            );
        }
        let null_key = key(rs, at(2), &["code"]);
        if names.len() == 3 {
            assert!(page.row_ids.is_none(), "{names:?}");
            let e = fx
                .mgr
                .changes_apply(
                    &fx.ws,
                    &fx.obj(&name),
                    &[update(null_key, &[("v", text("9"))])],
                    false,
                )
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(
                e.message,
                "change 0: row has a NULL key, and columns named rowid, _rowid_ and oid hide \
                 its rowid: it cannot be edited"
            );
            continue;
        }
        let ids = page.row_ids.clone().expect("rowids");
        assert!(
            !names.contains(&ids.column.as_str()),
            "{names:?}: {}",
            ids.column
        );
        let mut k = null_key;
        k.0.push((ids.column.clone(), ids.values[at(2)].clone()));
        // Writing the user's own `rowid`-named column and `v` of the NULL-key row 2.
        let c0 = names[0];
        let o = fx
            .apply(
                &name,
                vec![update(k, &[(c0, text("mine")), ("v", text("20"))])],
            )
            .await;
        assert!(o.applied, "{names:?}: {o:?}");
        assert_eq!(o.affected, vec![1]);
        let rs2 = fx.page(&name).await;
        let at2 = |v: i64| {
            (0..rs2.rows.len())
                .find(|&i| cell(&rs2, i, "v") == CellValue::Int(v))
                .unwrap()
        };
        assert_eq!(
            cell(&rs2, at2(20), c0),
            CellValue::Text("mine".into()),
            "{names:?}"
        );
        assert_eq!(
            cell(&rs2, at2(1), c0),
            CellValue::Text(format!("{c0}-1")),
            "{names:?}"
        );
        assert_eq!(
            cell(&rs2, at2(3), c0),
            CellValue::Text(format!("{c0}-3")),
            "{names:?}"
        );
    }
}

/// A STRICT table's `ANY` column keeps each value's storage class (the integer 42 and the
/// text '42' can both be keys), and a non-STRICT `ANY` column has NUMERIC affinity: both
/// are compared by the storage class the key was loaded with.
#[tokio::test]
async fn sqlite_any_keys_hit_exactly_their_row() {
    let fx = sqlite_fixture().await;
    let t = fx.q("strict_any");
    fx.run(&format!(
        "CREATE TABLE {t} (k ANY PRIMARY KEY, v TEXT) STRICT"
    ))
    .await;
    let literals = ["42", "'42'", "1.5", "'1.5'", "-7"];
    for (i, lit) in literals.iter().enumerate() {
        fx.run(&format!("INSERT INTO {t} VALUES ({lit}, 'r{i}')"))
            .await;
    }
    for target in 0..literals.len() {
        let rs = fx.page("strict_any").await;
        let at = (0..rs.rows.len())
            .find(|&i| cell(&rs, i, "v") == CellValue::Text(format!("r{target}")))
            .unwrap();
        let o = fx
            .apply(
                "strict_any",
                vec![update(
                    key(&rs, at, &["k"]),
                    &[("v", text(&format!("hit{target}")))],
                )],
            )
            .await;
        assert!(o.applied, "{target}: {o:?}");
        assert_eq!(o.affected, vec![1]);
        let rs = fx.page("strict_any").await;
        let hits: Vec<String> = (0..rs.rows.len())
            .map(|i| as_str(&cell(&rs, i, "v")).to_string())
            .filter(|v| v.starts_with("hit"))
            .collect();
        assert_eq!(hits.len(), target + 1, "{target}: {hits:?}");
        assert!(hits.contains(&format!("hit{target}")), "{target}: {hits:?}");
    }
    // Not STRICT: `ANY` gives NUMERIC affinity.
    let literals = ["42", "'abc'", "1.5", "-7"];
    for target in 0..literals.len() {
        key_hits_one_row(&fx, &format!("any_{target}"), "ANY", &literals, target).await;
    }
}

/// A key of an array of a domain is compared with the value cast to the column's own type:
/// the column stays bare, so its primary key index serves the UPDATE, the probe and the
/// cell read (a cast of the column would hide it).
#[tokio::test]
async fn pg_domain_array_keys_use_their_index() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let s = quote_ident(Dialect::Postgres, &fx.schema);
        fx.run(&format!("CREATE DOMAIN {s}.d5 AS varchar(5)")).await;
        let t = fx.q("dk");
        fx.run(&format!("CREATE TABLE {t} (k {s}.d5[] PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!(
            "INSERT INTO {t} SELECT ARRAY['a' || g], g FROM generate_series(1, 2000) g"
        ))
        .await;
        fx.run(&format!("ANALYZE {t}")).await;
        let info = fx.mgr.table_info(&fx.ws, &fx.obj("dk")).await.unwrap();
        let k = RowKey(vec![("k".into(), CellValue::Text("{a7}".into()))]);
        let upd = update(k.clone(), &[("v", text("70"))]);
        let probe = build_probe(Dialect::Postgres, &info, &upd)
            .unwrap()
            .unwrap();
        let change = build_change(Dialect::Postgres, &info, &upd).unwrap();
        fx.run("SET enable_seqscan = off").await;
        for stmt in [&probe, &change] {
            let sql = format!(
                "EXPLAIN (COSTS OFF) {}",
                render_preview(Dialect::Postgres, stmt, true)
            );
            let plan = fx
                .raw
                .query(&Statement {
                    sql: sql.clone(),
                    params: vec![],
                })
                .await
                .unwrap();
            let text: Vec<String> = plan
                .rows
                .iter()
                .map(|r| as_str(&r[0]).to_string())
                .collect();
            let text = text.join("\n");
            assert!(text.contains("Index"), "{sql}\n{text}");
            assert!(!text.contains("Seq Scan"), "{sql}\n{text}");
        }
        fx.run("SET enable_seqscan = on").await;
        let o = fx.apply("dk", vec![upd]).await;
        assert!(o.applied, "{o:?}");
        assert_eq!(o.affected, vec![1]);
        assert_eq!(
            fx.mgr
                .cell_value(&fx.ws, &fx.obj("dk"), &k, "v")
                .await
                .unwrap(),
            CellValue::Int(70)
        );
    }
}

/// #768: a database `<schema>` holding `t (id, v)` with `(1, 'a')` on the MySQL / MariaDB
/// server of `params`, dropped with the returned cleanup.
async fn mysql_table_a(params: &ConnectParams, schema: &str) -> Cleanup {
    let s = connect_mysql(params).await.unwrap();
    for sql in [
        format!("CREATE DATABASE `{schema}`"),
        format!("CREATE TABLE `{schema}`.t (id INT PRIMARY KEY, v VARCHAR(20))"),
        format!("INSERT INTO `{schema}`.t VALUES (1, 'a')"),
    ] {
        s.execute(&sql).await.unwrap();
    }
    let _ = s.close().await;
    Cleanup {
        params: params.clone(),
        sql: format!("DROP DATABASE IF EXISTS `{schema}`"),
    }
}

/// #768: `v` of row 1 of `<schema>.t` on the server of `params`.
async fn mysql_v(params: &ConnectParams, schema: &str) -> CellValue {
    let s = connect_mysql(params).await.unwrap();
    let rs = s
        .query(&Statement {
            sql: format!("SELECT v FROM `{schema}`.t WHERE id = 1"),
            params: vec![],
        })
        .await
        .unwrap();
    let _ = s.close().await;
    rs.rows[0][0].clone()
}

/// #768: a table tab's change was made on the MySQL server; the workspace is closed
/// (disconnected), the saved connection's port is edited to the MariaDB server (same user,
/// same database names) and the workspace opened again. The tab's commit and previews name
/// the same database but the target it was opened on: refused, nothing reaches MariaDB's
/// table of the same name. Before that, the same edit while the workspace is connected
/// changes nothing for it: a Reconnect keeps the config it was opened with (same target,
/// commits still go to MySQL). The tab of the new target commits on MariaDB, and once the
/// connection points at MySQL again, the first tab's target is the workspace's again.
#[tokio::test]
async fn a_commit_prepared_on_another_server_is_refused() {
    let mut targets = mysql_targets().into_iter();
    let (Some((first, _)), Some((second, _))) = (targets.next(), targets.next()) else {
        panic!("two MySQL / MariaDB servers are needed (TABLEMAX_TEST_MYSQL_URLS)");
    };
    let (p1, p2) = (
        params_from_url(&first, DriverKind::MySql),
        params_from_url(&second, DriverKind::MySql),
    );
    let schema = unique_schema();
    let _c1 = mysql_table_a(&p1, &schema).await;
    let _c2 = mysql_table_a(&p2, &schema).await;
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let saved = mgr
        .save_connection(
            config(DriverKind::MySql, Some(&p1), None),
            p1.password.clone(),
            None,
        )
        .await
        .unwrap();
    let open_saved = || mgr.open_workspace(&saved.id, p1.password.clone(), None, None);
    let save_port = |port: u16| {
        let mut edited = saved.clone();
        edited.port = port;
        mgr.save_connection(edited, p1.password.clone(), None)
    };
    let obj = ObjectRef {
        schema: Some(schema.clone()),
        name: "t".into(),
    };
    let set_v = |v: &str| [update(int_key(1), &[("v", text(v))])];
    let comment = [AlterOp::AlterColumn {
        name: "v".into(),
        patch: ColumnPatch {
            comment: Some("768".into()),
            ..ColumnPatch::default()
        },
    }];

    let opened = open_saved().await.unwrap();
    let ws1 = opened.workspace_id.clone();
    // What a table tab opened now records.
    let (tab_db, tab_target) = (opened.database.clone(), opened.target.clone());
    // Edited while connected: a Reconnect keeps the opened config, so the same target.
    save_port(p2.port).await.unwrap();
    let reconnected = mgr.reconnect_workspace(&ws1).await.unwrap();
    assert_eq!(reconnected.target, tab_target);
    let id = identity(&mgr, &ws1, &obj).await;
    let kept = mgr
        .changes_apply_on(&ws1, &TabPlace::new(tab_db.as_deref(), Some(&tab_target)), &obj, &set_v("r"), true, id.as_deref())
        .await;
    mgr.close_workspace(&ws1).await.unwrap();
    assert!(kept.unwrap().applied);
    assert_eq!(mysql_v(&p1, &schema).await, CellValue::Text("r".into()));
    assert_eq!(mysql_v(&p2, &schema).await, CellValue::Text("a".into()));

    // Connected again: the saved connection now reaches the other server.
    let again = open_saved().await.unwrap();
    let ws2 = again.workspace_id.clone();
    assert_eq!(again.database, tab_db, "the same database name");
    assert_ne!(again.target, tab_target);
    let mut refusals = Vec::new();
    for target in [Some(tab_target.as_str()), None] {
        let db = tab_db.as_deref();
        refusals.push(
            mgr.changes_apply_on(&ws2, &TabPlace::new(db, target), &obj, &set_v("x"), true, None)
                .await
                .map(drop),
        );
        refusals.push(
            mgr.changes_preview_on(&ws2, &TabPlace::new(db, target), &obj, &set_v("x"))
                .await
                .map(drop),
        );
        refusals.push(
            mgr.structure_apply_on(&ws2, &TabPlace::new(db, target), &obj, &comment, false, None)
                .await
                .map(drop),
        );
        refusals.push(
            mgr.structure_preview_on(&ws2, &TabPlace::new(db, target), &obj, &comment)
                .await
                .map(drop),
        );
    }
    let untouched = mysql_v(&p2, &schema).await;
    // A tab opened on this workspace commits here.
    let id = identity(&mgr, &ws2, &obj).await;
    let applied = mgr
        .changes_apply_on(&ws2, &TabPlace::new(tab_db.as_deref(), Some(&again.target)), &obj, &set_v("x"), true, id.as_deref())
        .await;
    mgr.close_workspace(&ws2).await.unwrap();
    for (i, r) in refusals.into_iter().enumerate() {
        let e = r.expect_err("a call prepared on the other server must be refused");
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, TAB_ON_OTHER_TARGET),
            "call {i}"
        );
    }
    assert_eq!(untouched, CellValue::Text("a".into()), "the other server was written");
    assert!(applied.unwrap().applied);
    assert_eq!(mysql_v(&p2, &schema).await, CellValue::Text("x".into()));
    assert_eq!(mysql_v(&p1, &schema).await, CellValue::Text("r".into()));

    // Pointed back at the first server: the first tab's target is the workspace's again.
    save_port(p1.port).await.unwrap();
    let back = open_saved().await.unwrap();
    assert_eq!(back.target, tab_target);
    let id = identity(&mgr, &back.workspace_id, &obj).await;
    let r = mgr
        .changes_apply_on(
            &back.workspace_id,
            &TabPlace::new(tab_db.as_deref(), Some(&tab_target)),
            &obj,
            &set_v("y"),
            true,
            id.as_deref(),
        )
        .await;
    let _ = mgr.close_workspace(&back.workspace_id).await;
    assert!(r.unwrap().applied);
    assert_eq!(mysql_v(&p1, &schema).await, CellValue::Text("y".into()));
    assert_eq!(mysql_v(&p2, &schema).await, CellValue::Text("x".into()));
}
