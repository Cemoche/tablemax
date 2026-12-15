//! Truncate and drop a table (plan 2026-12-08-tablemax-structure-editing-01, Task 11):
//! `Session::ddl_context`, `ddl::table_action::plan_table_action` and `Session::apply_ddl`,
//! the path `SessionManager::table_action_apply` takes, against the real servers.
//!
//! Structure editing is not switched on yet (`structure_editing_ready` is false for every
//! driver until the activation pull request, #560): PostgreSQL and MySQL / MariaDB sessions
//! come from their test-only `connect_*_editing_structure`. SQLite has no `apply_ddl` yet
//! (Task 10, #210): its tests run the generated statements as they are on a real database
//! file, to check what they do, and check that the session refuses a table action.
//!
//! Each test creates its own schema / database and drops it at the end.

mod common;

use std::sync::Arc;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::ddl::sqlite::SqliteContext;
use tablemax_lib::driver::ddl::table_action::plan_table_action;
use tablemax_lib::driver::ddl::{
    DdlContext, DdlNote, DdlPlan, DialectContext, StructureOutcome, TableAction,
    set_ddl_lock_timeout_secs,
};
use tablemax_lib::driver::mysql::{connect_mysql, connect_mysql_editing_structure};
use tablemax_lib::driver::postgres::{connect_postgres, connect_postgres_editing_structure};
use tablemax_lib::driver::sql::qualified;
use tablemax_lib::driver::sqlite::{connect_sqlite, connect_sqlite_read_only};
use tablemax_lib::driver::{ConnectParams, Dialect, DriverKind, ObjectRef, Session};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::value::CellValue;

const TRUNCATE: TableAction = TableAction::Truncate {
    cascade: false,
    restart_identity: false,
};
const DROP: TableAction = TableAction::Drop { cascade: false };

/// A table name with a double quote, a backtick, a dot, spaces, a semicolon, a newline and
/// non-ASCII letters.
const ODD: &str = "we\"ird`. na;me\nété ✓";

fn cell(v: &CellValue) -> String {
    match v {
        CellValue::Text(t) | CellValue::Json(t) | CellValue::Temporal(t) => t.clone(),
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(n) | CellValue::Decimal(n) => n.clone(),
        CellValue::Null => "NULL".into(),
        other => panic!("not text: {other:?}"),
    }
}

/// The first cell of `sql`.
async fn first(s: &dyn Session, sql: &str) -> String {
    let out = s
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    cell(&out.result.expect("rows").rows[0][0])
}

async fn run(s: &dyn Session, sql: &str) {
    s.execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
}

/// Plans `action` on the table as `s` reads it now, then runs the plan: the manager's path.
async fn act(s: &dyn Session, obj: &ObjectRef, action: &TableAction) -> AppResult<StructureOutcome> {
    let ctx = s.ddl_context(obj).await?;
    let plan = plan_table_action(&ctx, action)?;
    s.apply_ddl(&ctx, &plan).await
}

/// `act` that must report a refusal of the server: not applied, with its message.
async fn refused_by_server(s: &dyn Session, obj: &ObjectRef, action: &TableAction) -> String {
    let o = act(s, obj, action).await.expect("an outcome");
    assert!(!o.applied, "{action:?}: {o:?}");
    assert_eq!(o.failed_index, Some(0), "{o:?}");
    assert_eq!(o.committed, 0, "{o:?}");
    o.error.expect("the server's error").message
}

fn applied(o: &StructureOutcome) {
    assert!(o.applied && o.error.is_none(), "{o:?}");
}

// ---------------------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------------------

/// Drops the test schema when dropped, on its own runtime (even after a failed assertion).
struct DropSchema {
    params: ConnectParams,
    sql: String,
    mysql: bool,
}

impl Drop for DropSchema {
    fn drop(&mut self) {
        let (params, sql, mysql) = (self.params.clone(), self.sql.clone(), self.mysql);
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                let s = if mysql {
                    connect_mysql(&params).await
                } else {
                    connect_postgres(&params).await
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

struct Pg {
    raw: Arc<dyn Session>,
    s: Arc<dyn Session>,
    schema: String,
    _drop: DropSchema,
}

async fn pg(url: &str) -> Pg {
    set_ddl_lock_timeout_secs(3);
    let params = params_from_url(url, DriverKind::Postgres);
    let raw = connect_postgres(&params).await.unwrap();
    let schema = format!("{}\"; x", unique_schema());
    let quoted = qualified(Dialect::Postgres, &ObjectRef { schema: None, name: schema.clone() });
    run(&*raw, &format!("CREATE SCHEMA {quoted}")).await;
    Pg {
        s: connect_postgres_editing_structure(&params).await.unwrap(),
        raw,
        _drop: DropSchema {
            params,
            sql: format!("DROP SCHEMA IF EXISTS {quoted} CASCADE"),
            mysql: false,
        },
        schema,
    }
}

impl Pg {
    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.schema.clone()),
            name: name.into(),
        }
    }
    fn q(&self, name: &str) -> String {
        qualified(Dialect::Postgres, &self.obj(name))
    }
    async fn count(&self, name: &str) -> String {
        first(&*self.raw, &format!("SELECT count(*)::text FROM {}", self.q(name))).await
    }
    async fn exists(&self, name: &str) -> bool {
        let reg = self.q(name).replace('\'', "''");
        first(&*self.raw, &format!("SELECT (to_regclass('{reg}') IS NOT NULL)::text")).await
            == "true"
    }
}

#[tokio::test]
async fn pg_truncate_empties_and_keeps_the_table() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let t = db.q(ODD);
        run(&*db.raw, &format!("CREATE TABLE {t} (id serial PRIMARY KEY, v text)")).await;
        // A neighbour whose name is a prefix of the odd one: never touched.
        let n = db.q("we");
        run(&*db.raw, &format!("CREATE TABLE {n} (v text)")).await;
        run(&*db.raw, &format!("INSERT INTO {n} VALUES ('keep')")).await;
        run(&*db.raw, &format!("INSERT INTO {t} (v) VALUES ('a'), ('b')")).await;

        let ctx = db.s.ddl_context(&db.obj(ODD)).await.unwrap();
        let plan = plan_table_action(&ctx, &TRUNCATE).unwrap();
        assert_eq!(plan.statements, [format!("TRUNCATE TABLE {t}")]);
        assert!(plan.transactional);
        assert_eq!(plan.notes, [DdlNote::DeleteTriggersSkipped]);
        applied(&db.s.apply_ddl(&ctx, &plan).await.unwrap());
        assert_eq!(db.count(ODD).await, "0");
        assert!(db.exists(ODD).await);
        assert_eq!(db.count("we").await, "1");
        // Without RESTART IDENTITY the sequence goes on.
        run(&*db.raw, &format!("INSERT INTO {t} (v) VALUES ('c')")).await;
        assert_eq!(first(&*db.raw, &format!("SELECT id::text FROM {t}")).await, "3");
        let restart = TableAction::Truncate {
            cascade: false,
            restart_identity: true,
        };
        applied(&act(&*db.s, &db.obj(ODD), &restart).await.unwrap());
        run(&*db.raw, &format!("INSERT INTO {t} (v) VALUES ('d')")).await;
        assert_eq!(first(&*db.raw, &format!("SELECT id::text FROM {t}")).await, "1");
    }
}

#[tokio::test]
async fn pg_truncate_restart_identity_and_cascade() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let (p, c) = (db.q("parent"), db.q("child"));
        run(&*db.raw, &format!("CREATE TABLE {p} (id int PRIMARY KEY)")).await;
        run(
            &*db.raw,
            &format!("CREATE TABLE {c} (id int, p int REFERENCES {p} (id))"),
        )
        .await;
        run(&*db.raw, &format!("INSERT INTO {p} VALUES (1), (2)")).await;
        run(&*db.raw, &format!("INSERT INTO {c} VALUES (1, 1)")).await;
        // Referenced, without CASCADE: the server refuses, both tables keep their rows.
        let message = refused_by_server(&*db.s, &db.obj("parent"), &TRUNCATE).await;
        assert!(
            message.contains("cannot truncate a table referenced in a foreign key constraint"),
            "{message}"
        );
        assert_eq!((db.count("parent").await, db.count("child").await), ("2".into(), "1".into()));
        // CASCADE, chosen and shown: both emptied, in one transaction.
        let cascade = TableAction::Truncate {
            cascade: true,
            restart_identity: true,
        };
        let ctx = db.s.ddl_context(&db.obj("parent")).await.unwrap();
        let plan = plan_table_action(&ctx, &cascade).unwrap();
        assert_eq!(
            plan.statements,
            [format!("TRUNCATE TABLE {p} RESTART IDENTITY CASCADE")]
        );
        assert!(plan.notes.contains(&DdlNote::Cascade));
        applied(&db.s.apply_ddl(&ctx, &plan).await.unwrap());
        assert_eq!((db.count("parent").await, db.count("child").await), ("0".into(), "0".into()));
    }
}

#[tokio::test]
async fn pg_drop_without_cascade_fails_when_referenced() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let (t, v) = (db.q(ODD), db.q("v"));
        run(&*db.raw, &format!("CREATE TABLE {t} (id int)")).await;
        run(&*db.raw, &format!("CREATE VIEW {v} AS SELECT id FROM {t}")).await;
        let message = refused_by_server(&*db.s, &db.obj(ODD), &DROP).await;
        assert!(message.contains("depend"), "{message}");
        assert!(db.exists(ODD).await && db.exists("v").await);
        // A view passed as a table is refused before anything runs.
        let e = act(&*db.s, &db.obj("v"), &DROP).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        assert!(db.exists("v").await);
        // CASCADE, chosen: the table and the view go.
        let cascade = TableAction::Drop { cascade: true };
        applied(&act(&*db.s, &db.obj(ODD), &cascade).await.unwrap());
        assert!(!db.exists(ODD).await && !db.exists("v").await);
        // Gone for every later read.
        assert_eq!(
            db.s.ddl_context(&db.obj(ODD)).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
        let objects = db.s.list_objects(Some(&db.schema)).await.unwrap();
        assert!(objects.iter().all(|o| o.name != ODD), "{objects:?}");
    }
}

/// A plan that is not the one shown (an appended CASCADE, another table) is refused before
/// anything is sent; a table dropped since the preview is a changed table, not a success.
#[tokio::test]
async fn pg_only_the_previewed_plan_runs() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let (p, c) = (db.q("parent"), db.q("child"));
        run(&*db.raw, &format!("CREATE TABLE {p} (id int PRIMARY KEY)")).await;
        run(&*db.raw, &format!("CREATE TABLE {c} (p int REFERENCES {p} (id))")).await;
        run(&*db.raw, &format!("INSERT INTO {p} VALUES (1)")).await;
        run(&*db.raw, &format!("INSERT INTO {c} VALUES (1)")).await;
        let ctx = db.s.ddl_context(&db.obj("parent")).await.unwrap();
        let mut plan = plan_table_action(&ctx, &TRUNCATE).unwrap();
        plan.statements[0].push_str(" CASCADE");
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        let other: DdlPlan = DdlPlan {
            statements: vec![format!("DROP TABLE {c}")],
            ..plan_table_action(&ctx, &DROP).unwrap()
        };
        assert_eq!(db.s.apply_ddl(&ctx, &other).await.unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!((db.count("parent").await, db.count("child").await), ("1".into(), "1".into()));
        // Dropped by someone else after the preview.
        let ctx = db.s.ddl_context(&db.obj("child")).await.unwrap();
        let plan = plan_table_action(&ctx, &DROP).unwrap();
        run(&*db.raw, &format!("DROP TABLE {c}")).await;
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
    }
}

/// A session that may not write: the server's refusal, the table unchanged.
#[tokio::test]
async fn pg_read_only_session_is_refused() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let t = db.q("t");
        run(&*db.raw, &format!("CREATE TABLE {t} (id int)")).await;
        run(&*db.raw, &format!("INSERT INTO {t} VALUES (1)")).await;
        run(&*db.s, "SET default_transaction_read_only = on").await;
        for action in [TRUNCATE, DROP] {
            let message = refused_by_server(&*db.s, &db.obj("t"), &action).await;
            assert!(message.contains("read-only transaction"), "{message}");
        }
        assert_eq!(db.count("t").await, "1");
    }
}

#[tokio::test]
async fn pg_system_tables_are_refused() {
    for url in pg_urls() {
        let db = pg(&url).await;
        let obj = ObjectRef {
            schema: Some("pg_catalog".into()),
            name: "pg_class".into(),
        };
        let e = act(&*db.s, &obj, &TRUNCATE).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
    }
}

// ---------------------------------------------------------------------------------------
// MySQL / MariaDB
// ---------------------------------------------------------------------------------------

struct My {
    admin: Arc<dyn Session>,
    s: Arc<dyn Session>,
    db: String,
    kind: DriverKind,
    _drop: DropSchema,
}

async fn my(url: &str, kind: DriverKind) -> My {
    set_ddl_lock_timeout_secs(3);
    let base = params_from_url(url, kind);
    let boot = connect_mysql(&base).await.unwrap();
    let db = unique_schema();
    run(&*boot, &format!("CREATE DATABASE `{db}`")).await;
    boot.close().await.unwrap();
    let mut params = base.clone();
    params.database = Some(db.clone());
    My {
        admin: connect_mysql(&params).await.unwrap(),
        s: connect_mysql_editing_structure(&params).await.unwrap(),
        _drop: DropSchema {
            params: base,
            sql: format!("DROP DATABASE IF EXISTS `{db}`"),
            mysql: true,
        },
        db,
        kind,
    }
}

impl My {
    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.db.clone()),
            name: name.into(),
        }
    }
    fn q(&self, name: &str) -> String {
        qualified(Dialect::MySql, &self.obj(name))
    }
    async fn count(&self, name: &str) -> String {
        first(&*self.admin, &format!("SELECT count(*) FROM {}", self.q(name))).await
    }
    async fn exists(&self, name: &str) -> bool {
        let sql = format!(
            "SELECT count(*) FROM information_schema.TABLES WHERE TABLE_SCHEMA = '{}' \
             AND TABLE_NAME = '{}'",
            self.db,
            name.replace('\\', "\\\\").replace('\'', "''")
        );
        first(&*self.admin, &sql).await == "1"
    }
}

/// Both servers of the matrix (MySQL first, then MariaDB, as `scripts/test-dbs.sh env`
/// lists them).
fn my_servers() -> Vec<(String, DriverKind)> {
    mysql_urls()
        .into_iter()
        .enumerate()
        .map(|(i, u)| {
            let kind = if i > 0 {
                DriverKind::MariaDb
            } else {
                DriverKind::MySql
            };
            (u, kind)
        })
        .collect()
}

#[tokio::test]
async fn mysql_truncate_and_drop() {
    for (url, kind) in my_servers() {
        let db = my(&url, kind).await;
        let t = db.q(ODD);
        run(
            &*db.admin,
            &format!("CREATE TABLE {t} (id int AUTO_INCREMENT PRIMARY KEY, v text) ENGINE=InnoDB"),
        )
        .await;
        run(&*db.admin, &format!("INSERT INTO {t} (v) VALUES ('a'), ('b')")).await;
        let ctx = db.s.ddl_context(&db.obj(ODD)).await.unwrap();
        let plan = plan_table_action(&ctx, &TRUNCATE).unwrap();
        assert_eq!(plan.statements, [format!("TRUNCATE TABLE {t}")], "{kind:?}");
        assert!(!plan.transactional);
        assert!(plan.notes.contains(&DdlNote::AutoIncrementReset));
        applied(&db.s.apply_ddl(&ctx, &plan).await.unwrap());
        assert_eq!(db.count(ODD).await, "0", "{kind:?}");
        // AUTO_INCREMENT starts again, as the note says.
        run(&*db.admin, &format!("INSERT INTO {t} (v) VALUES ('c')")).await;
        assert_eq!(first(&*db.admin, &format!("SELECT id FROM {t}")).await, "1", "{kind:?}");
        // Options MySQL does not have are refused before anything is read twice.
        let cascade = TableAction::Truncate {
            cascade: true,
            restart_identity: false,
        };
        assert_eq!(
            act(&*db.s, &db.obj(ODD), &cascade).await.unwrap_err().kind,
            ErrorKind::Invalid
        );
        applied(&act(&*db.s, &db.obj(ODD), &DROP).await.unwrap());
        assert!(!db.exists(ODD).await, "{kind:?}");
        assert_eq!(
            db.s.ddl_context(&db.obj(ODD)).await.unwrap_err().kind,
            ErrorKind::NotFound,
            "{kind:?}"
        );
    }
}

#[tokio::test]
async fn mysql_referenced_table_is_refused_with_the_server_reason() {
    for (url, kind) in my_servers() {
        let db = my(&url, kind).await;
        let (p, c) = (db.q("parent"), db.q("child"));
        run(&*db.admin, &format!("CREATE TABLE {p} (id int PRIMARY KEY) ENGINE=InnoDB")).await;
        run(
            &*db.admin,
            &format!(
                "CREATE TABLE {c} (p int, FOREIGN KEY (p) REFERENCES {p} (id)) ENGINE=InnoDB"
            ),
        )
        .await;
        run(&*db.admin, &format!("INSERT INTO {p} VALUES (1)")).await;
        run(&*db.admin, &format!("INSERT INTO {c} VALUES (1)")).await;
        let message = refused_by_server(&*db.s, &db.obj("parent"), &TRUNCATE).await;
        assert!(message.contains("foreign key"), "{kind:?}: {message}");
        let message = refused_by_server(&*db.s, &db.obj("parent"), &DROP).await;
        assert!(message.contains("foreign key"), "{kind:?}: {message}");
        assert_eq!(db.count("parent").await, "1");
        assert_eq!(db.count("child").await, "1");
        // A view is refused before anything runs.
        let v = db.q("v");
        run(&*db.admin, &format!("CREATE VIEW {v} AS SELECT id FROM {p}")).await;
        let e = act(&*db.s, &db.obj("v"), &DROP).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}: {e:?}");
        assert!(db.exists("v").await);
    }
}

#[tokio::test]
async fn mysql_read_only_session_is_refused() {
    for (url, kind) in my_servers() {
        let db = my(&url, kind).await;
        let t = db.q("t");
        run(&*db.admin, &format!("CREATE TABLE {t} (id int) ENGINE=InnoDB")).await;
        run(&*db.admin, &format!("INSERT INTO {t} VALUES (1)")).await;
        run(&*db.s, "SET SESSION transaction_read_only = ON").await;
        for action in [TRUNCATE, DROP] {
            let message = refused_by_server(&*db.s, &db.obj("t"), &action).await;
            assert!(message.contains("READ ONLY"), "{kind:?}: {message}");
        }
        assert_eq!(db.count("t").await, "1");
        assert!(db.exists("t").await);
    }
}

// ---------------------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------------------

async fn sqlite_file() -> (tempfile::TempDir, std::path::PathBuf, Arc<dyn Session>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    let s = connect_sqlite(&path).await.unwrap();
    (dir, path, s)
}

/// The context of `name` as Task 10's `ddl_context` will give it: the fields a table
/// action reads.
async fn sqlite_ctx(s: &dyn Session, name: &str) -> DdlContext {
    let obj = ObjectRef {
        schema: None,
        name: name.into(),
    };
    let info = s.table_info(&obj).await.unwrap();
    let seq = s
        .execute(&format!(
            "SELECT seq FROM sqlite_sequence WHERE name = '{}'",
            name.replace('\'', "''")
        ))
        .await
        .ok()
        .and_then(|o| o.result)
        .and_then(|r| r.rows.first().map(|row| cell(&row[0]).parse::<i64>().unwrap()));
    DdlContext {
        info,
        dialect: DialectContext::Sqlite(SqliteContext {
            schema: "main".into(),
            table_type: "table".into(),
            autoincrement_seq: seq,
            ..SqliteContext::default()
        }),
    }
}

/// Runs the plan's statements as they are (one transaction), as Task 10's `apply_ddl` will.
async fn sqlite_run(s: &dyn Session, plan: &DdlPlan) {
    run(s, "BEGIN").await;
    for sql in &plan.statements {
        run(s, sql).await;
    }
    run(s, "COMMIT").await;
}

#[tokio::test]
async fn sqlite_truncate_resets_autoincrement() {
    let (_dir, _path, s) = sqlite_file().await;
    let t = qualified(Dialect::Sqlite, &ObjectRef { schema: None, name: ODD.into() });
    run(&*s, &format!("CREATE TABLE {t} (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT)")).await;
    run(&*s, &format!("INSERT INTO {t} (v) VALUES ('a'), ('b')")).await;
    // Without the option: emptied, the counter goes on.
    let ctx = sqlite_ctx(&*s, ODD).await;
    let plan = plan_table_action(&ctx, &TRUNCATE).unwrap();
    assert_eq!(plan.statements, [format!("DELETE FROM \"main\".{t}")]);
    sqlite_run(&*s, &plan).await;
    assert_eq!(first(&*s, &format!("SELECT count(*) FROM {t}")).await, "0");
    run(&*s, &format!("INSERT INTO {t} (v) VALUES ('c')")).await;
    assert_eq!(first(&*s, &format!("SELECT id FROM {t}")).await, "3");
    // "Reset AUTOINCREMENT": the table's row of sqlite_sequence goes, ids start at 1.
    let reset = TableAction::Truncate {
        cascade: false,
        restart_identity: true,
    };
    let ctx = sqlite_ctx(&*s, ODD).await;
    let plan = plan_table_action(&ctx, &reset).unwrap();
    assert_eq!(plan.statements.len(), 2);
    sqlite_run(&*s, &plan).await;
    run(&*s, &format!("INSERT INTO {t} (v) VALUES ('d')")).await;
    assert_eq!(first(&*s, &format!("SELECT id FROM {t}")).await, "1");
    // The table is still there; the session refuses a table action until Task 10 (#210).
    assert!(s.table_info(&ctx.info.object).await.is_ok());
    let e = s.apply_ddl(&ctx, &plan).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(first(&*s, &format!("SELECT count(*) FROM {t}")).await, "1");
}

#[tokio::test]
async fn sqlite_drop_removes_the_table_and_its_sequence_row() {
    let (_dir, path, s) = sqlite_file().await;
    let t = qualified(Dialect::Sqlite, &ObjectRef { schema: None, name: ODD.into() });
    run(&*s, &format!("CREATE TABLE {t} (id INTEGER PRIMARY KEY AUTOINCREMENT)")).await;
    run(&*s, &format!("INSERT INTO {t} DEFAULT VALUES")).await;
    run(&*s, "CREATE TABLE keep (v TEXT)").await;
    // Read-only: refused by SQLite, nothing changed.
    let ctx = sqlite_ctx(&*s, ODD).await;
    let plan = plan_table_action(&ctx, &DROP).unwrap();
    assert_eq!(plan.statements, [format!("DROP TABLE \"main\".{t}")]);
    let ro = connect_sqlite_read_only(&path).await.unwrap();
    let e = ro.execute(&plan.statements[0]).await.unwrap_err();
    assert!(e.message.contains("readonly"), "{e:?}");
    assert_eq!(first(&*s, &format!("SELECT count(*) FROM {t}")).await, "1");
    // Dropped: the table and its sqlite_sequence row go, the neighbour stays.
    sqlite_run(&*s, &plan).await;
    assert_eq!(
        first(&*s, "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name <> 'sqlite_sequence'").await,
        "1"
    );
    assert_eq!(first(&*s, "SELECT count(*) FROM sqlite_sequence").await, "0");
}
