//! Structure editing on MySQL 8.4 and MariaDB 11.4 (`Session::ddl_context`,
//! `Session::apply_ddl`; plan `2026-12-08-tablemax-structure-editing-01.md`, Task 9), on the
//! real servers of `scripts/test-dbs.sh env`. Every test works in its own database, dropped
//! at the end. The sessions under test come from `connect_mysql_editing_structure`:
//! the capability stays off until the interface ships (`structure_editing_is_not_offered_yet`).

mod common;

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, unique_schema};
use tablemax_lib::driver::cancel::StatementCancel;
use tablemax_lib::driver::ddl::{
    self, AlterOp, ColumnDefault, ColumnPatch, DDL_TX_OPEN, DdlContext, DdlNote, DdlPlan,
    NewColumn, NewIndex, RewriteReason, STRUCTURE_CHANGED, StructureOutcome,
};
use tablemax_lib::driver::mysql::{
    AUTOCOMMIT_OFF, DDL_SYSTEM_TABLE, EMPTY_STRING_MODE, MSSQL_MODE, NOT_THIS_TABLE, NOT_UTF8,
    TABLE_IN_USE, connect_mysql, connect_mysql_editing_structure,
};
use tablemax_lib::driver::query::Statement;
use tablemax_lib::driver::{
    ConnectParams, DriverKind, ObjectRef, Session, capabilities, structure_editing_ready,
};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::value::CellValue;

/// URL order from `scripts/test-dbs.sh env`: MySQL 8 first, MariaDB 11 second.
fn targets() -> Vec<(String, DriverKind)> {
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

/// The lock wait bound (`ddl::set_ddl_lock_timeout_secs`) is one value for the whole test
/// binary: the tests that wait on a lock take this first and put the bound back.
static LOCK_BOUND: LazyLock<tokio::sync::Mutex<()>> = LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Drops the test database, even when an assertion fails.
struct DropDb {
    params: ConnectParams,
    name: String,
}

impl Drop for DropDb {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql = format!("DROP DATABASE IF EXISTS `{}`", self.name);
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

struct Fx {
    /// Sets tables up and reads them back (an ordinary session).
    admin: Arc<dyn Session>,
    /// The session under test.
    s: Arc<dyn Session>,
    /// Connects to the test database.
    params: ConnectParams,
    db: String,
    kind: DriverKind,
    _drop: DropDb,
}

async fn fixture(url: &str, kind: DriverKind) -> Fx {
    let base = params_from_url(url, kind);
    let boot = connect_mysql(&base).await.unwrap();
    let db = unique_schema();
    boot.execute(&format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    boot.close().await.unwrap();
    let mut params = base.clone();
    params.database = Some(db.clone());
    Fx {
        admin: connect_mysql(&params).await.unwrap(),
        s: connect_mysql_editing_structure(&params).await.unwrap(),
        params,
        db: db.clone(),
        kind,
        _drop: DropDb { params: base, name: db },
    }
}

fn text(v: &CellValue) -> String {
    match v {
        CellValue::Text(t) | CellValue::Json(t) | CellValue::Temporal(t) => t.clone(),
        CellValue::Int(n) => n.to_string(),
        CellValue::BigInt(n) | CellValue::Decimal(n) => n.clone(),
        CellValue::Null => "NULL".into(),
        other => panic!("not text: {other:?}"),
    }
}

impl Fx {
    fn mariadb(&self) -> bool {
        self.kind == DriverKind::MariaDb
    }

    fn obj(&self, table: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.db.clone()),
            name: table.into(),
        }
    }

    async fn run(&self, sql: &str) {
        if let Err(e) = self.admin.execute(sql).await {
            panic!("{:?} {sql}: {e:?}", self.kind);
        }
    }

    /// The first cell of `sql`, whole, on the admin session.
    async fn value(&self, sql: &str) -> CellValue {
        let rs = self
            .admin
            .query_full(&Statement {
                sql: sql.into(),
                params: vec![],
            })
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
        rs.rows
            .into_iter()
            .next()
            .and_then(|r| r.into_iter().next())
            .unwrap_or(CellValue::Null)
    }

    async fn show(&self, table: &str) -> String {
        let rs = self
            .admin
            .query_full(&Statement {
                sql: format!("SHOW CREATE TABLE `{table}`"),
                params: vec![],
            })
            .await
            .unwrap();
        text(&rs.rows[0][1])
    }

    /// The line of `column` in `SHOW CREATE TABLE`, without its trailing comma.
    async fn line(&self, table: &str, column: &str) -> String {
        let show = self.show(table).await;
        let head = format!("  `{column}` ");
        show.lines()
            .find(|l| l.starts_with(&head))
            .unwrap_or_else(|| panic!("{:?}: no line for {column} in\n{show}", self.kind))
            .trim()
            .trim_end_matches(',')
            .to_string()
    }

    async fn column_info(&self, table: &str, column: &str, what: &str) -> CellValue {
        self.value(&format!(
            "SELECT CAST({what} AS CHAR) FROM information_schema.COLUMNS \
             WHERE TABLE_SCHEMA = '{}' AND TABLE_NAME = '{table}' AND COLUMN_NAME = '{column}'",
            self.db
        ))
        .await
    }

    async fn context(&self, table: &str) -> DdlContext {
        self.s
            .ddl_context(&self.obj(table))
            .await
            .unwrap_or_else(|e| panic!("{:?} ddl_context: {e:?}", self.kind))
    }

    async fn plan(&self, table: &str, ops: &[AlterOp]) -> (DdlContext, DdlPlan) {
        let ctx = self.context(table).await;
        let plan = ddl::plan(&ctx, ops).unwrap_or_else(|e| panic!("{:?} plan: {e:?}", self.kind));
        (ctx, plan)
    }

    async fn commit(&self, table: &str, ops: &[AlterOp]) -> StructureOutcome {
        let (ctx, plan) = self.plan(table, ops).await;
        self.s
            .apply_ddl(&ctx, &plan)
            .await
            .unwrap_or_else(|e| panic!("{:?} apply_ddl: {e:?}", self.kind))
    }

    /// `commit` that must apply.
    async fn applied(&self, table: &str, ops: &[AlterOp]) {
        let out = self.commit(table, ops).await;
        assert!(
            out.applied && out.error.is_none() && out.failed_index.is_none(),
            "{:?}: {out:?}",
            self.kind
        );
        assert_eq!(out.committed, 1);
    }

    async fn connection_id(&self, s: &Arc<dyn Session>) -> i64 {
        let rs = s
            .execute("SELECT CONNECTION_ID()")
            .await
            .unwrap()
            .result
            .unwrap();
        match &rs.rows[0][0] {
            CellValue::Int(id) => *id,
            other => panic!("connection id: {other:?}"),
        }
    }

    /// Waits until connection `id` runs an `ALTER TABLE` whose state is (`waiting`) or is not
    /// a metadata lock wait.
    async fn wait_alter(&self, id: i64, waiting: bool) {
        let state = if waiting { "LIKE" } else { "NOT LIKE" };
        let sql = format!(
            "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = {id} \
             AND INFO LIKE 'ALTER TABLE%' AND COALESCE(STATE, '') {state} '%metadata lock%'"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if self.value(&sql).await == CellValue::Int(1) {
                return;
            }
            assert!(Instant::now() < deadline, "the ALTER never showed up");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// A session holding a shared metadata lock on `table` (an open transaction that read
    /// it) until its `ROLLBACK`.
    async fn blocker(&self, table: &str) -> Arc<dyn Session> {
        let b = connect_mysql(&self.params).await.unwrap();
        b.execute("START TRANSACTION").await.unwrap();
        b.execute(&format!("SELECT * FROM `{table}`")).await.unwrap();
        b
    }

    async fn session_lock_wait(&self) -> CellValue {
        self.s
            .execute("SELECT @@SESSION.lock_wait_timeout")
            .await
            .unwrap()
            .result
            .unwrap()
            .rows[0][0]
            .clone()
    }
}

fn comment(c: &str) -> ColumnPatch {
    ColumnPatch {
        comment: Some(c.into()),
        ..ColumnPatch::default()
    }
}

fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
    AlterOp::AlterColumn {
        name: name.into(),
        patch,
    }
}

fn add(name: &str, ty: &str, default: ColumnDefault) -> AlterOp {
    AlterOp::AddColumn {
        column: NewColumn {
            name: name.into(),
            type_name: ty.into(),
            nullable: true,
            default,
            comment: None,
        },
    }
}

fn expr(e: &str) -> ColumnDefault {
    ColumnDefault::Expression(e.into())
}

fn assert_refused(r: Result<StructureOutcome, AppError>, message: &str, what: &str) {
    match r {
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::Invalid, "{what}: {e:?}");
            assert_eq!(e.message, message, "{what}");
        }
        Ok(o) => panic!("{what}: ran: {o:?}"),
    }
}

/// The capability stays off for this PR: the app's sessions (`connect_mysql`) refuse
/// structure editing, whatever the plan.
#[tokio::test]
async fn structure_editing_is_not_offered_yet() {
    for kind in [DriverKind::MySql, DriverKind::MariaDb] {
        assert!(!structure_editing_ready(kind));
        assert!(!capabilities(kind).structure_editing);
    }
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (a int)").await;
        let ctx = fx.context("t").await;
        let plan = ddl::plan(&ctx, &[alter("a", comment("k"))]).unwrap();
        let app = connect_mysql(&fx.params).await.unwrap();
        let refused = ddl::not_available().message;
        assert_eq!(app.ddl_context(&fx.obj("t")).await.unwrap_err().message, refused);
        assert_refused(app.apply_ddl(&ctx, &plan).await, &refused, "app session");
        assert_eq!(fx.column_info("t", "a", "COLUMN_COMMENT").await, CellValue::Text(String::new()));
    }
}

/// Adding, retyping, dropping columns and indexes and renaming the table: one statement.
#[tokio::test]
async fn one_alter_statement_per_commit() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int PRIMARY KEY, a int, b varchar(10), c int, KEY ic (c))")
            .await;
        let ops = [
            AlterOp::RenameTable { name: "t2".into() },
            add("d", "varchar(5)", expr("'x'")),
            alter(
                "a",
                ColumnPatch {
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropColumn { name: "b".into() },
            AlterOp::DropIndex { name: "ic".into() },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "ia".into(),
                    columns: vec!["a".into(), "d".into()],
                    unique: true,
                },
            },
        ];
        let (_, plan) = fx.plan("t", &ops).await;
        assert_eq!(plan.statements.len(), 1, "{kind:?}");
        assert!(plan.statements[0].starts_with("ALTER TABLE "));
        assert!(!plan.transactional);
        fx.applied("t", &ops).await;
        let show = fx.show("t2").await;
        assert!(show.contains("`a` bigint"), "{show}");
        assert!(!show.contains("`b`"), "{show}");
        assert!(show.contains("`d` varchar(5)"), "{show}");
        assert!(show.contains("UNIQUE KEY `ia` (`a`,`d`)"), "{show}");
        assert!(!show.contains("`ic`"), "{show}");
        let gone = fx.s.ddl_context(&fx.obj("t")).await.unwrap_err();
        assert_eq!(gone.kind, ErrorKind::NotFound);
    }
}

/// A `MODIFY` that changes one attribute keeps every other one, on each column of a table
/// that has most of them (`SHOW CREATE TABLE` line by line).
#[tokio::test]
async fn modify_keeps_column_attributes() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let mut columns = vec![
            "id int unsigned NOT NULL AUTO_INCREMENT PRIMARY KEY COMMENT 'old'",
            "a varchar(20) CHARACTER SET latin1 COLLATE latin1_bin NOT NULL DEFAULT 'x' COMMENT 'old'",
            "ts timestamp(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'old'",
            "dt datetime DEFAULT NULL ON UPDATE CURRENT_TIMESTAMP COMMENT 'old'",
            "inv int DEFAULT 7 INVISIBLE COMMENT 'old'",
            "b bit(3) DEFAULT b'101' COMMENT 'old'",
            "vb varbinary(4) DEFAULT 'ab' COMMENT 'old'",
            "bn binary(2) NOT NULL DEFAULT 0x4142 COMMENT 'old'",
            "u char(36) DEFAULT (uuid()) COMMENT 'old'",
            "e enum('x''y','z') CHARACTER SET utf8mb4 COLLATE utf8mb4_bin DEFAULT 'z' COMMENT 'old'",
            "st set('a','b') DEFAULT 'a,b' COMMENT 'old'",
            "d decimal(10,2) unsigned zerofill DEFAULT 1.5 COMMENT 'old'",
            "j json COMMENT 'old'",
            r"ex varchar(20) DEFAULT (concat('a\'', 'b\\c')) COMMENT 'old'",
            r"bs varchar(20) DEFAULT 'a\\''b' COMMENT 'it''s \\ old'",
            "n varchar(10) DEFAULT 'NULL' COMMENT 'old'",
            "nn int NOT NULL COMMENT 'old'",
            "tx text COLLATE utf8mb4_bin COMMENT 'old'",
        ];
        if fx.mariadb() {
            columns.push("cp blob COMPRESSED COMMENT 'old'");
            columns.push("cv varchar(100) COMPRESSED DEFAULT 'q' COMMENT 'old'");
            columns.push("ui uuid DEFAULT uuid() COMMENT 'old'");
        }
        fx.run(&format!("CREATE TABLE t ({})", columns.join(", "))).await;
        let names: Vec<&str> = columns
            .iter()
            .map(|c| c.split(' ').next().unwrap())
            .collect();
        let mut before = Vec::new();
        for name in &names {
            before.push(fx.line("t", name).await);
        }
        // Every comment in one commit (one ALTER, one MODIFY per column).
        let ops: Vec<AlterOp> = names.iter().map(|n| alter(n, comment("new"))).collect();
        fx.applied("t", &ops).await;
        for (name, was) in names.iter().zip(&before) {
            let now = fx.line("t", name).await;
            let back = now.replace("COMMENT 'new'", "COMMENT 'old'");
            let expected = was.replace(r"COMMENT 'it''s \\ old'", "COMMENT 'old'");
            assert_eq!(back, expected, "{kind:?} {name}");
        }
        // Then only a default, on a few of them.
        let ops = [
            alter(
                "a",
                ColumnPatch {
                    default: Some(expr("'y'")),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "inv",
                ColumnPatch {
                    default: Some(expr("8")),
                    ..ColumnPatch::default()
                },
            ),
        ];
        let a = fx.line("t", "a").await;
        let inv = fx.line("t", "inv").await;
        fx.applied("t", &ops).await;
        assert_eq!(fx.line("t", "a").await, a.replace("DEFAULT 'x'", "DEFAULT 'y'"));
        let inv_default = if fx.mariadb() { "DEFAULT 7" } else { "DEFAULT '7'" };
        let inv_new = if fx.mariadb() { "DEFAULT 8" } else { "DEFAULT '8'" };
        assert_eq!(fx.line("t", "inv").await, inv.replace(inv_default, inv_new));
    }
}

/// The type text a `MODIFY` restates is `COLUMN_TYPE` as the server keeps it, never the
/// display form of `TableInfo` (`int(11)` shown `int`).
#[tokio::test]
async fn modify_keeps_the_type_text() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let columns = [
            "a int(11) DEFAULT 1 COMMENT 'old'",
            "b tinyint(1) unsigned DEFAULT 1 COMMENT 'old'",
            "c datetime(6) DEFAULT NULL COMMENT 'old'",
            "d decimal(10,0) DEFAULT 1 COMMENT 'old'",
            "e year(4) DEFAULT 2020 COMMENT 'old'",
            "f int(5) unsigned zerofill DEFAULT 3 COMMENT 'old'",
            "g tinyint(1) DEFAULT 1 COMMENT 'old'",
            "h bigint(20) unsigned NOT NULL DEFAULT 0 COMMENT 'old'",
        ];
        fx.run(&format!("CREATE TABLE w ({})", columns.join(", "))).await;
        let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
        let mut types = Vec::new();
        let mut lines = Vec::new();
        for n in names {
            types.push(fx.column_info("w", n, "COLUMN_TYPE").await);
            lines.push(fx.line("w", n).await);
        }
        let ops: Vec<AlterOp> = names
            .iter()
            .map(|n| {
                alter(
                    n,
                    ColumnPatch {
                        comment: Some("new".into()),
                        ..ColumnPatch::default()
                    },
                )
            })
            .collect();
        fx.applied("w", &ops).await;
        for (i, n) in names.iter().enumerate() {
            assert_eq!(fx.column_info("w", n, "COLUMN_TYPE").await, types[i], "{kind:?} {n}");
            assert_eq!(
                fx.line("w", n).await.replace("'new'", "'old'"),
                lines[i],
                "{kind:?} {n}"
            );
        }
        // A default alone.
        let ops: Vec<AlterOp> = ["a", "b", "f", "h"]
            .iter()
            .map(|n| {
                alter(
                    n,
                    ColumnPatch {
                        default: Some(expr("4")),
                        ..ColumnPatch::default()
                    },
                )
            })
            .collect();
        fx.applied("w", &ops).await;
        for (i, n) in names.iter().enumerate() {
            assert_eq!(fx.column_info("w", n, "COLUMN_TYPE").await, types[i], "{kind:?} {n}");
        }
    }
}

/// What the generator cannot restate refuses the `MODIFY` before anything is sent; a rename
/// alone (`RENAME COLUMN`) keeps it.
#[tokio::test]
async fn unsupported_attributes_are_refused_before_anything_is_sent() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let refused: Vec<(&str, &str, &str)> = if fx.mariadb() {
            fx.run(
                "CREATE TABLE t (id int, ck int COMMENT 'old' CHECK (ck > 0), \
                 g int GENERATED ALWAYS AS (id + 1) VIRTUAL COMMENT 'old', \
                 p point REF_SYSTEM_ID=4326 NOT NULL COMMENT 'old')",
            )
            .await;
            fx.run(
                "CREATE TABLE v (id int, sv int WITHOUT SYSTEM VERSIONING COMMENT 'old') \
                 WITH SYSTEM VERSIONING",
            )
            .await;
            vec![
                ("t", "ck", "column \"ck\" has a CHECK constraint and cannot be modified yet"),
                ("t", "g", "generated column \"g\" cannot be modified yet"),
                ("t", "p", "column \"p\" has an SRID and cannot be modified yet"),
                (
                    "v",
                    "sv",
                    "column \"sv\" has a system versioning clause and cannot be modified yet",
                ),
            ]
        } else {
            fx.run(
                "CREATE TABLE t (id int, cf int COLUMN_FORMAT FIXED COMMENT 'old', \
                 st int STORAGE DISK COMMENT 'old', \
                 g int GENERATED ALWAYS AS (id + 1) VIRTUAL COMMENT 'old', \
                 p point NOT NULL SRID 4326 COMMENT 'old')",
            )
            .await;
            vec![
                ("t", "cf", "column \"cf\" has COLUMN_FORMAT and cannot be modified yet"),
                ("t", "st", "column \"st\" has STORAGE and cannot be modified yet"),
                ("t", "g", "generated column \"g\" cannot be modified yet"),
                ("t", "p", "column \"p\" has an SRID and cannot be modified yet"),
            ]
        };
        let show = fx.show("t").await;
        for (table, column, message) in &refused {
            let ctx = fx.context(table).await;
            let e = ddl::plan(&ctx, &[alter(column, comment("new"))]).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, format!("change 0: {message}"), "{kind:?}");
        }
        assert_eq!(fx.show("t").await, show, "{kind:?}: nothing was sent");
        // A rename alone does not restate the definition.
        let renamed = if fx.mariadb() { "p" } else { "cf" };
        let line = fx.line("t", renamed).await;
        let rename = ColumnPatch {
            name: Some("r".into()),
            ..ColumnPatch::default()
        };
        fx.applied("t", &[alter(renamed, rename)]).await;
        assert_eq!(
            fx.line("t", "r").await,
            line.replacen(&format!("`{renamed}`"), "`r`", 1),
            "{kind:?}"
        );
        if fx.mariadb() {
            let srid = fx
                .value(&format!(
                    "SELECT SRID FROM information_schema.GEOMETRY_COLUMNS \
                     WHERE G_TABLE_SCHEMA = '{}' AND G_TABLE_NAME = 't' \
                     AND G_GEOMETRY_COLUMN = 'r'",
                    fx.db
                ))
                .await;
            assert_eq!(text(&srid), "4326");
        }
    }
}

/// `RENAME COLUMN` alone leaves the definition as it was.
#[tokio::test]
async fn rename_only_keeps_the_definition() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run(
            "CREATE TABLE t (id int PRIMARY KEY, a varchar(20) CHARACTER SET latin1 \
             COLLATE latin1_bin NOT NULL DEFAULT 'x' COMMENT 'kept', KEY ia (a))",
        )
        .await;
        let line = fx.line("t", "a").await;
        let (_, plan) = fx
            .plan(
                "t",
                &[alter(
                    "a",
                    ColumnPatch {
                        name: Some("b".into()),
                        ..ColumnPatch::default()
                    },
                )],
            )
            .await;
        assert!(plan.statements[0].contains("RENAME COLUMN `a` TO `b`"), "{plan:?}");
        fx.applied(
            "t",
            &[alter(
                "a",
                ColumnPatch {
                    name: Some("b".into()),
                    ..ColumnPatch::default()
                },
            )],
        )
        .await;
        assert_eq!(fx.line("t", "b").await, line.replacen("`a`", "`b`", 1));
        assert!(fx.show("t").await.contains("KEY `ia` (`b`)"));
    }
}

/// Typed expression defaults land as typed and survive a later `MODIFY`.
#[tokio::test]
async fn expression_default_round_trip() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        fx.applied(
            "t",
            &[
                // Deterministic: MySQL refuses to add a column whose default is not
                // (`uuid()`) while it writes a binary log; `modify_keeps_column_attributes`
                // restates one.
                add("u", "char(36)", expr("(lower('ABC'))")),
                add("ts", "datetime(3)", expr("CURRENT_TIMESTAMP(3)")),
                add("n", "int", expr("(1 + 2)")),
            ],
        )
        .await;
        let lines = [
            fx.line("t", "u").await,
            fx.line("t", "ts").await,
            fx.line("t", "n").await,
        ];
        // MySQL keeps `lower(…)`, MariaDB prints `lcase(…)`.
        assert!(lines[0].contains("'ABC')"), "{lines:?}");
        assert!(lines[1].to_ascii_lowercase().contains("current_timestamp(3)"), "{lines:?}");
        fx.applied(
            "t",
            &[
                alter("u", comment("c")),
                alter("ts", comment("c")),
                alter("n", comment("c")),
            ],
        )
        .await;
        for (n, was) in ["u", "ts", "n"].iter().zip(&lines) {
            assert_eq!(
                fx.line("t", n).await,
                format!("{was} COMMENT 'c'"),
                "{kind:?} {n}"
            );
        }
        fx.run("INSERT INTO t (id) VALUES (1)").await;
        assert_eq!(text(&fx.value("SELECT n FROM t").await), "3");
    }
}

/// MariaDB's JSON column is a `longtext` with a column `CHECK`: a `MODIFY` restates it.
#[tokio::test]
async fn mariadb_json_column_keeps_its_check() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        if !fx.mariadb() {
            continue;
        }
        fx.run("CREATE TABLE t (id int, j json COMMENT 'old')").await;
        let line = fx.line("t", "j").await;
        assert!(line.contains("CHECK (json_valid(`j`))"), "{line}");
        fx.applied("t", &[alter("j", comment("new"))]).await;
        assert_eq!(fx.line("t", "j").await, line.replace("'old'", "'new'"));
        let bad = fx.admin.execute("INSERT INTO t (j) VALUES ('{nope')").await;
        assert!(bad.is_err(), "the check still holds");
        // Renamed with a change: the check follows the new name.
        fx.applied(
            "t",
            &[alter(
                "j",
                ColumnPatch {
                    name: Some("k".into()),
                    nullable: Some(false),
                    ..ColumnPatch::default()
                },
            )],
        )
        .await;
        assert!(fx.line("t", "k").await.contains("CHECK (json_valid(`k`))"));
    }
}

/// One `ALTER` fails as a whole: nothing of it is applied, and the outcome says so.
#[tokio::test]
async fn failed_alter_changes_nothing() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int, a int)").await;
        fx.run("INSERT INTO t VALUES (1, 5), (2, 5)").await;
        let show = fx.show("t").await;
        let out = fx
            .commit(
                "t",
                &[
                    add("n", "int", ColumnDefault::None),
                    AlterOp::AddIndex {
                        index: NewIndex {
                            name: "ua".into(),
                            columns: vec!["a".into()],
                            unique: true,
                        },
                    },
                ],
            )
            .await;
        assert!(!out.applied, "{out:?}");
        assert_eq!((out.failed_index, out.committed), (Some(0), 0));
        let e = out.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("Duplicate"), "{e:?}");
        assert_eq!(fx.show("t").await, show, "{kind:?}");
    }
}

/// #560 gate 8: a statement refused for a privilege says which one it takes; on MariaDB,
/// one stopped by the session's `max_statement_time` (1969) says it was the server's time
/// limit, never a cancel. Nothing changed either way.
#[tokio::test]
async fn privilege_and_time_limit_refusals_say_so() {
    let _bound = LOCK_BOUND.lock().await;
    ddl::set_ddl_lock_timeout_secs(ddl::DDL_LOCK_TIMEOUT_SECS);
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        let show = fx.show("t").await;
        let ops = [add("n", "int", ColumnDefault::None)];
        // A user that reads the table but may not alter it.
        // MySQL user names stop at 32 characters.
        let user: String = format!("r{}", fx.db.chars().rev().take(16).collect::<String>());
        let host_user = format!("'{user}'@'%'");
        fx.run(&format!("DROP USER IF EXISTS {host_user}")).await;
        fx.run(&format!("CREATE USER {host_user} IDENTIFIED BY 'tablemax'")).await;
        fx.run(&format!("GRANT SELECT ON `{}`.* TO {host_user}", fx.db)).await;
        let mut params = fx.params.clone();
        params.user = user.clone();
        params.password = Some("tablemax".into());
        let reader = connect_mysql_editing_structure(&params).await.unwrap();
        let ctx = reader.ddl_context(&fx.obj("t")).await.unwrap();
        let plan = ddl::plan(&ctx, &ops).unwrap();
        let out = reader.apply_ddl(&ctx, &plan).await.unwrap();
        reader.close().await.unwrap();
        fx.run(&format!("DROP USER {host_user}")).await;
        assert!(!out.applied, "{kind:?} {out:?}");
        let e = out.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query, "{kind:?}");
        assert!(e.message.contains("ALTER privilege"), "{kind:?}: {}", e.message);
        assert_eq!(fx.show("t").await, show);
        if !fx.mariadb() {
            continue;
        }
        // MariaDB's `max_statement_time` also stops DDL: the ALTER waits on a lock past it.
        fx.s.execute("SET SESSION max_statement_time = 0.5")
            .await
            .unwrap();
        let blocker = fx.blocker("t").await;
        let out = fx.commit("t", &ops).await;
        blocker.execute("ROLLBACK").await.unwrap();
        fx.s.execute("SET SESSION max_statement_time = 0").await.unwrap();
        assert!(!out.applied, "{kind:?} {out:?}");
        let e = out.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query, "{kind:?} {e:?}");
        assert!(e.message.contains("time limit"), "{kind:?}: {}", e.message);
        assert_eq!(fx.show("t").await, show);
    }
}

/// An index may name a column renamed by the same `ALTER`.
#[tokio::test]
async fn index_may_name_a_column_renamed_in_the_same_alter() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int, a int)").await;
        fx.applied(
            "t",
            &[
                alter(
                    "a",
                    ColumnPatch {
                        name: Some("b".into()),
                        ..ColumnPatch::default()
                    },
                ),
                AlterOp::AddIndex {
                    index: NewIndex {
                        name: "ib".into(),
                        columns: vec!["b".into()],
                        unique: false,
                    },
                },
            ],
        )
        .await;
        assert!(fx.show("t").await.contains("KEY `ib` (`b`)"), "{kind:?}");
    }
}

/// `apply_ddl` runs only what `ddl::mysql::plan` writes for the context's table: a plan
/// naming another table, another statement, an option or a comment the plan never writes is
/// refused with nothing sent.
#[tokio::test]
async fn a_plan_for_another_table_is_refused_before_anything_is_sent() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int, a int)").await;
        fx.run("CREATE TABLE victim (id int, secret int, KEY iv (secret))")
            .await;
        fx.s.execute("SET SESSION lock_wait_timeout = 777")
            .await
            .unwrap();
        let (ctx, _) = fx.plan("t", &[alter("a", comment("k"))]).await;
        let (t, victim) = (fx.show("t").await, fx.show("victim").await);
        let q = |name: &str| format!("`{}`.`{name}`", fx.db);
        let shapes = [
            format!("ALTER TABLE {} DROP COLUMN `secret`", q("victim")),
            format!("ALTER TABLE {} DROP INDEX `iv`", q("t")),
            format!("CREATE INDEX `i` ON {} (`secret`)", q("victim")),
            format!("DROP INDEX `iv` ON {}", q("victim")),
            format!("RENAME TABLE {} TO {}", q("t"), q("u")),
            format!("ALTER TABLE {} RENAME TO `mysql`.`t`", q("t")),
            format!("ALTER TABLE {} ADD COLUMN `n` int NULL,\n  ALGORITHM=COPY", q("t")),
            format!("ALTER TABLE {} ADD COLUMN `n` int NULL FIRST", q("t")),
            format!("ALTER TABLE {} ADD COLUMN `n` int /*!80000 NULL */", q("t")),
            format!(
                "ALTER TABLE {} ADD COLUMN `n` int NULL REFERENCES {} (`id`)",
                q("t"),
                q("victim")
            ),
        ];
        for sql in &shapes {
            let plan = DdlPlan {
                statements: vec![sql.clone()],
                transactional: false,
                notes: vec![],
                rebuild: false,
            };
            let e = fx.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?} {sql}: {e:?}");
        }
        let plan = DdlPlan {
            statements: vec![shapes[0].clone()],
            transactional: false,
            notes: vec![],
            rebuild: false,
        };
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, NOT_THIS_TABLE, "victim");
        assert_eq!(fx.show("t").await, t, "{kind:?}");
        assert_eq!(fx.show("victim").await, victim, "{kind:?}");
        // Refused before the lock wait bound was even set.
        assert_eq!(fx.session_lock_wait().await, CellValue::Int(777));
    }
}

/// #606: a typed type or default holding a column option the plan never writes (`FIRST`,
/// `REFERENCES … ON DELETE CASCADE`, `CHECK`) is refused by the preview with the reason
/// the commit's guard gives, never shown and then refused at commit. Inside a string they
/// are text: the commit runs exactly the SQL the preview showed.
#[tokio::test]
async fn preview_refuses_what_the_commit_guard_refuses() {
    const OPTION: &str = "a structure commit holds an option the plan never writes";
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int PRIMARY KEY, a int)").await;
        fx.run("CREATE TABLE p (id int PRIMARY KEY)").await;
        let before = fx.show("t").await;
        let ctx = fx.context("t").await;
        let t = format!("`{}`.`t`", fx.db);
        let cases = [
            (
                add("n", "int FIRST", ColumnDefault::None),
                "type",
                format!("ALTER TABLE {t} ADD COLUMN `n` int FIRST NULL"),
            ),
            (
                add("n", "int REFERENCES p (id) ON DELETE CASCADE", ColumnDefault::None),
                "type",
                format!("ALTER TABLE {t} ADD COLUMN `n` int REFERENCES p (id) ON DELETE CASCADE NULL"),
            ),
            (
                add("n", "int", expr("0 CHECK (1 > 0)")),
                "default",
                format!("ALTER TABLE {t} ADD COLUMN `n` int NULL DEFAULT 0 CHECK (1 > 0)"),
            ),
        ];
        for (op, what, sql) in cases {
            let e = ddl::plan(&ctx, std::slice::from_ref(&op)).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?} {op:?}");
            assert_eq!(e.message, format!("change 0: {what}: {OPTION}"), "{kind:?}");
            let plan = DdlPlan {
                statements: vec![sql.clone()],
                transactional: false,
                notes: vec![],
                rebuild: false,
            };
            assert_refused(fx.s.apply_ddl(&ctx, &plan).await, OPTION, &sql);
        }
        assert_eq!(fx.show("t").await, before, "{kind:?}");
        // The same words as text: previewed, then run as previewed.
        let ops = [add("n", "varchar(40)", expr("'FIRST CHECK CASCADE'"))];
        let (_, preview) = fx.plan("t", &ops).await;
        let (ctx, plan) = fx.plan("t", &ops).await;
        assert_eq!(plan.statements, preview.statements, "{kind:?}");
        let out = fx.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(out.applied && out.error.is_none(), "{kind:?}: {out:?}");
        fx.run("INSERT INTO t (id) VALUES (1)").await;
        assert_eq!(
            text(&fx.value("SELECT n FROM t").await),
            "FIRST CHECK CASCADE",
            "{kind:?}"
        );
    }
}

/// Several statements run only when the plan says they are not all or nothing; statement
/// k failing after k applied is a partial outcome, never "nothing written".
#[tokio::test]
async fn several_statements_report_what_stayed_applied() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int, a int)").await;
        fx.run("INSERT INTO t VALUES (1, 5), (2, 5)").await;
        let ctx = fx.context("t").await;
        let table = format!("`{}`.`t`", fx.db);
        let two = |notes: Vec<DdlNote>| DdlPlan {
            statements: vec![
                format!("ALTER TABLE {table} ADD COLUMN `x` int NULL"),
                format!("ALTER TABLE {table} ADD UNIQUE INDEX `ua` (`a`)"),
            ],
            transactional: false,
            notes,
            rebuild: false,
        };
        let show = fx.show("t").await;
        let refused = fx.s.apply_ddl(&ctx, &two(vec![])).await;
        assert_refused(
            refused,
            "a structure commit of several statements must be marked as not all or nothing",
            "no note",
        );
        assert_eq!(fx.show("t").await, show);
        let out = fx
            .s
            .apply_ddl(&ctx, &two(vec![DdlNote::NonTransactional]))
            .await
            .unwrap();
        assert!(!out.applied, "{kind:?} {out:?}");
        assert_eq!((out.failed_index, out.committed), (Some(1), 1));
        assert!(fx.show("t").await.contains("`x` int"));
    }
}

/// The metadata lock wait is bounded, reported as the table being in use with nothing
/// changed, and the session's own `lock_wait_timeout` is back afterwards; a cancel during
/// the wait changes nothing; a connection lost during the wait leaves the outcome unknown.
#[tokio::test]
async fn metadata_lock_wait_is_bounded_and_restored() {
    let _bound = LOCK_BOUND.lock().await;
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        fx.s.execute("SET SESSION lock_wait_timeout = 777")
            .await
            .unwrap();
        let show = fx.show("t").await;
        let ops = [add("n", "int", ColumnDefault::None)];

        ddl::set_ddl_lock_timeout_secs(1);
        let blocker = fx.blocker("t").await;
        let started = Instant::now();
        let out = fx.commit("t", &ops).await;
        let took = started.elapsed();
        ddl::set_ddl_lock_timeout_secs(ddl::DDL_LOCK_TIMEOUT_SECS);
        assert!(!out.applied, "{kind:?} {out:?}");
        assert_eq!((out.failed_index, out.committed), (Some(0), 0));
        assert_eq!(out.error.unwrap().message, TABLE_IN_USE);
        assert!(took < Duration::from_secs(4), "{kind:?} waited {took:?}");
        assert_eq!(fx.session_lock_wait().await, CellValue::Int(777));
        blocker.execute("ROLLBACK").await.unwrap();
        assert_eq!(fx.show("t").await, show);
    }
}

#[tokio::test]
async fn cancel_while_waiting_for_a_lock_changes_nothing() {
    let _bound = LOCK_BOUND.lock().await;
    ddl::set_ddl_lock_timeout_secs(ddl::DDL_LOCK_TIMEOUT_SECS);
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        fx.s.execute("SET SESSION lock_wait_timeout = 777")
            .await
            .unwrap();
        let show = fx.show("t").await;
        let id = fx.connection_id(&fx.s).await;
        let blocker = fx.blocker("t").await;
        let (ctx, plan) = fx.plan("t", &[add("n", "int", ColumnDefault::None)]).await;
        let s = fx.s.clone();
        let run = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        fx.wait_alter(id, true).await;
        fx.s.canceller().cancel().await.unwrap();
        let e = run.await.unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{kind:?} {e:?}");
        blocker.execute("ROLLBACK").await.unwrap();
        assert_eq!(fx.show("t").await, show);
        assert_eq!(fx.session_lock_wait().await, CellValue::Int(777));
        assert!(!fx.s.is_lost());
    }
}

/// The connection dies while the `ALTER` waits: the outcome is unknown (`Err`, never an
/// outcome saying nothing was written), and the session is lost.
#[tokio::test]
async fn connection_lost_during_the_alter_is_unknown() {
    let _bound = LOCK_BOUND.lock().await;
    ddl::set_ddl_lock_timeout_secs(ddl::DDL_LOCK_TIMEOUT_SECS);
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        let id = fx.connection_id(&fx.s).await;
        let blocker = fx.blocker("t").await;
        let (ctx, plan) = fx.plan("t", &[add("n", "int", ColumnDefault::None)]).await;
        let s = fx.s.clone();
        let run = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        fx.wait_alter(id, true).await;
        fx.run(&format!("KILL {id}")).await;
        let e = run.await.unwrap().unwrap_err();
        assert!(
            matches!(e.kind, ErrorKind::ConnectionLost | ErrorKind::Connection),
            "{kind:?} {e:?}"
        );
        assert!(fx.s.is_lost());
        blocker.execute("ROLLBACK").await.unwrap();
    }
}

/// `KILL QUERY` while the `ALTER` copies the table: the server rolls it back (`Cancelled`,
/// table unchanged); if the copy ended first, the change is reported applied.
#[tokio::test]
async fn cancel_during_a_long_alter() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int AUTO_INCREMENT PRIMARY KEY, a int, pad varchar(200))")
            .await;
        let ten = "(SELECT 0 UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 \
                   UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 \
                   UNION ALL SELECT 8 UNION ALL SELECT 9)";
        for _ in 0..3 {
            fx.run(&format!(
                "INSERT INTO t (a, pad) SELECT 1, REPEAT('x', 200) \
                 FROM {ten} a, {ten} b, {ten} c, {ten} d, {ten} e"
            ))
            .await;
        }
        let id = fx.connection_id(&fx.s).await;
        let (ctx, plan) = fx
            .plan(
                "t",
                &[alter(
                    "a",
                    ColumnPatch {
                        type_name: Some("bigint".into()),
                        ..ColumnPatch::default()
                    },
                )],
            )
            .await;
        let s = fx.s.clone();
        let run = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        fx.wait_alter(id, false).await;
        fx.s.canceller().cancel().await.unwrap();
        let line = |l: String| l.contains("`a` bigint");
        match run.await.unwrap() {
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Cancelled, "{kind:?} {e:?}");
                assert!(!line(fx.line("t", "a").await), "{kind:?}: rolled back");
            }
            Ok(out) => {
                assert!(out.applied, "{kind:?} {out:?}");
                assert!(line(fx.line("t", "a").await), "{kind:?}: applied");
            }
        }
        assert!(!fx.s.is_lost());
        assert_eq!(text(&fx.value("SELECT COUNT(*) FROM t").await), "300000");
    }
}

/// Gate 2 of #560: the user's Cancel, requested while no statement runs (a `KILL QUERY`
/// then meets nothing), keeps the `ALTER` from being sent; gate 1: the preview says the
/// type change copies the table.
#[tokio::test]
async fn requested_cancel_sends_no_alter() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int PRIMARY KEY, a int)").await;
        let before = fx.show("t").await;
        let (ctx, plan) = fx
            .plan(
                "t",
                &[alter(
                    "a",
                    ColumnPatch {
                        type_name: Some("bigint".into()),
                        ..ColumnPatch::default()
                    },
                )],
            )
            .await;
        assert!(
            plan.notes.contains(&DdlNote::TableRewrite {
                reason: RewriteReason::TypeChange,
                names: vec!["a".into()],
            }),
            "{kind:?} {:?}",
            plan.notes
        );
        let cancel = StatementCancel::default();
        cancel.request();
        let e = fx
            .s
            .apply_ddl_cancellable(&ctx, &plan, &cancel)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{kind:?} {e:?}");
        assert_eq!(fx.show("t").await, before, "{kind:?}");
        assert!(!fx.s.is_lost());
        // The session is as it was: the same plan goes through without a cancel.
        assert!(fx.s.apply_ddl(&ctx, &plan).await.unwrap().applied, "{kind:?}");
    }
}

/// Another connection changes the table between `ddl_context` and `apply_ddl`: the stale
/// definition is not restated over its change.
#[tokio::test]
async fn stale_context_is_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int, c varchar(10) COMMENT 'base', d int)")
            .await;
        let (ctx, plan) = fx.plan("t", &[alter("c", comment("mine"))]).await;
        fx.run("ALTER TABLE t MODIFY c varchar(30) COMMENT 'theirs'").await;
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, STRUCTURE_CHANGED, "column");
        assert!(fx.line("t", "c").await.contains("varchar(30) DEFAULT NULL COMMENT 'theirs'"));
        // An index that a dropped column would take with it, unseen in the preview.
        let (ctx, plan) = fx.plan("t", &[AlterOp::DropColumn { name: "d".into() }]).await;
        fx.run("CREATE INDEX id_ ON t (d)").await;
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, STRUCTURE_CHANGED, "index");
        assert!(fx.show("t").await.contains("`d` int"), "{kind:?}");
    }
}

/// The plan's literals were escaped for the sql_mode of its context: a session whose mode
/// changed since is refused, whichever way, and nothing is written.
#[tokio::test]
async fn sql_mode_changed_since_the_context_is_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        // The default holds a\'b (backslash, quote).
        fx.run(r"CREATE TABLE t (id int, d varchar(20) DEFAULT 'a\\''b', keep int)")
            .await;
        let default = fx.column_info("t", "d", "COLUMN_DEFAULT").await;
        let show = fx.show("t").await;
        let stock = text(
            &fx.s
                .execute("SELECT @@SESSION.sql_mode")
                .await
                .unwrap()
                .result
                .unwrap()
                .rows[0][0],
        );
        let no_escapes = format!("{stock},NO_BACKSLASH_ESCAPES");
        let ansi = format!("{stock},ANSI_QUOTES");
        let set = |mode: &str| format!("SET SESSION sql_mode = '{mode}'");
        let retype = [alter(
            "d",
            ColumnPatch {
                type_name: Some("varchar(30)".into()),
                ..ColumnPatch::default()
            },
        )];
        for (planned, applied) in [
            (&stock, &no_escapes),
            (&no_escapes, &stock),
            (&stock, &ansi),
        ] {
            fx.s.execute(&set(planned)).await.unwrap();
            let (ctx, plan) = fx.plan("t", &retype).await;
            fx.s.execute(&set(applied)).await.unwrap();
            assert_refused(
                fx.s.apply_ddl(&ctx, &plan).await,
                STRUCTURE_CHANGED,
                &format!("{kind:?} {planned} → {applied}"),
            );
            assert_eq!(fx.show("t").await, show);
        }
        fx.s.execute(&set(&stock)).await.unwrap();
        assert_eq!(fx.column_info("t", "d", "COLUMN_DEFAULT").await, default);
    }
}

/// The same restated default and new comment under both sql_modes: stored as they were.
#[tokio::test]
async fn backslashes_under_both_sql_modes() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let stock = text(
            &fx.s
                .execute("SELECT @@SESSION.sql_mode")
                .await
                .unwrap()
                .result
                .unwrap()
                .rows[0][0],
        );
        for (i, mode) in [stock.clone(), format!("{stock},NO_BACKSLASH_ESCAPES")]
            .iter()
            .enumerate()
        {
            let table = format!("t{i}");
            fx.run(&format!(
                r"CREATE TABLE {table} (id int, d varchar(20) DEFAULT 'a\\''b' COMMENT 'c\\''d')"
            ))
            .await;
            let default = fx.column_info(&table, "d", "COLUMN_DEFAULT").await;
            fx.s.execute(&format!("SET SESSION sql_mode = '{mode}'"))
                .await
                .unwrap();
            fx.applied(
                &table,
                &[
                    alter(
                        "d",
                        ColumnPatch {
                            type_name: Some("varchar(30)".into()),
                            ..ColumnPatch::default()
                        },
                    ),
                    AlterOp::AddColumn {
                        column: NewColumn {
                            name: "e".into(),
                            type_name: "int".into(),
                            nullable: true,
                            default: ColumnDefault::None,
                            comment: Some(r"e\'f".into()),
                        },
                    },
                ],
            )
            .await;
            assert_eq!(
                fx.column_info(&table, "d", "COLUMN_DEFAULT").await,
                default,
                "{kind:?} {mode}"
            );
            assert_eq!(
                fx.column_info(&table, "d", "COLUMN_COMMENT").await,
                CellValue::Text(r"c\'d".into()),
                "{kind:?} {mode}"
            );
            assert_eq!(
                fx.column_info(&table, "e", "COLUMN_COMMENT").await,
                CellValue::Text(r"e\'f".into()),
                "{kind:?} {mode}"
            );
            assert!(fx.line(&table, "d").await.starts_with("`d` varchar(30)"));
        }
    }
}

/// An `ALTER` commits the session's open transaction: refused, the user's work untouched.
#[tokio::test]
async fn open_transaction_or_autocommit_off_is_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (id int)").await;
        let show = fx.show("t").await;
        let ops = [add("n", "int", ColumnDefault::None)];
        let (ctx, plan) = fx.plan("t", &ops).await;
        fx.s.execute("START TRANSACTION").await.unwrap();
        fx.s.execute("INSERT INTO t VALUES (1)").await.unwrap();
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, DDL_TX_OPEN, "open");
        fx.s.execute("ROLLBACK").await.unwrap();
        assert_eq!(text(&fx.value("SELECT COUNT(*) FROM t").await), "0", "{kind:?}");
        fx.s.execute("SET SESSION autocommit = 0").await.unwrap();
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, AUTOCOMMIT_OFF, "autocommit");
        fx.s.execute("SET SESSION autocommit = 1").await.unwrap();
        assert_eq!(fx.show("t").await, show);
        // Back to normal: it runs.
        let out = fx.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(out.applied, "{kind:?} {out:?}");
    }
}

/// MariaDB's MSSQL mode reads `[…]` as a name: no structure change under it.
#[tokio::test]
async fn mariadb_mssql_mode_is_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        if !fx.mariadb() {
            continue;
        }
        fx.run("CREATE TABLE t (id int)").await;
        let (ctx, plan) = fx.plan("t", &[add("n", "int", ColumnDefault::None)]).await;
        fx.s.execute("SET SESSION sql_mode = CONCAT(@@sql_mode, ',MSSQL')")
            .await
            .unwrap();
        let e = fx.s.ddl_context(&fx.obj("t")).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, MSSQL_MODE));
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, MSSQL_MODE, "apply");
    }
}

/// A connection whose character sets are not UTF-8 reads the catalog text converted (`漢`
/// comes back as `?`) and would write it back so: refused, for the context and the commit.
#[tokio::test]
async fn character_sets_that_are_not_utf8_are_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run(
            "CREATE TABLE u1 (a int COMMENT '漢字', e enum('漢','x') DEFAULT 'x', \
             d varchar(5) DEFAULT '漢') CHARSET utf8mb4",
        )
        .await;
        fx.run("INSERT INTO u1 (a, e) VALUES (1, '漢')").await;
        let show = fx.show("u1").await;
        let ops = [
            alter("a", comment("k")),
            alter("e", comment("k")),
            alter("d", comment("k")),
        ];
        for setting in ["SET SESSION character_set_results = latin1", "SET NAMES latin1"] {
            let (ctx, plan) = fx.plan("u1", &ops).await;
            fx.s.execute(setting).await.unwrap();
            assert_refused(fx.s.apply_ddl(&ctx, &plan).await, NOT_UTF8, setting);
            let e = fx.s.ddl_context(&fx.obj("u1")).await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NOT_UTF8), "{setting}");
            fx.s.execute("SET NAMES utf8mb4").await.unwrap();
            assert_eq!(fx.show("u1").await, show, "{kind:?} {setting}");
        }
        assert_eq!(text(&fx.value("SELECT e FROM u1").await), "漢");
    }
}

/// MariaDB's `EMPTY_STRING_IS_NULL` would turn a restated `DEFAULT ''` into `DEFAULT NULL`,
/// and `ORACLE` reads some type names differently: refused, like `MSSQL`.
#[tokio::test]
async fn mariadb_modes_that_change_a_restated_definition_are_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        if !fx.mariadb() {
            continue;
        }
        fx.run("CREATE TABLE o1 (ds varchar(10) DEFAULT '', dn varchar(10) NOT NULL DEFAULT '')")
            .await;
        let default = fx.column_info("o1", "ds", "COLUMN_DEFAULT").await;
        let stock = text(
            &fx.s
                .execute("SELECT @@SESSION.sql_mode")
                .await
                .unwrap()
                .result
                .unwrap()
                .rows[0][0],
        );
        for (flag, why) in [
            ("EMPTY_STRING_IS_NULL", EMPTY_STRING_MODE),
            (
                "ORACLE",
                "sql_mode ORACLE or MAXDB: some type names read differently, structure \
                 changes are not supported in this mode",
            ),
        ] {
            let (ctx, plan) = fx.plan("o1", &[alter("ds", comment("k"))]).await;
            fx.s.execute(&format!("SET SESSION sql_mode = '{stock},{flag}'"))
                .await
                .unwrap();
            assert_refused(fx.s.apply_ddl(&ctx, &plan).await, why, flag);
            if flag == "EMPTY_STRING_IS_NULL" {
                let e = fx.s.ddl_context(&fx.obj("o1")).await.unwrap_err();
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, why), "{flag}");
            }
            fx.s.execute(&format!("SET SESSION sql_mode = '{stock}'"))
                .await
                .unwrap();
        }
        assert_eq!(fx.column_info("o1", "ds", "COLUMN_DEFAULT").await, default);
    }
}

/// The servers' own tables are never altered, whatever the case of the schema name and
/// also through the session's current database.
#[tokio::test]
async fn system_tables_are_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let mut tables = vec![
            ("mysql", "time_zone_name"),
            ("MySQL", "time_zone_name"),
            ("sys", "sys_config"),
            ("performance_schema", "accounts"),
            ("information_schema", "TABLES"),
        ];
        if !fx.mariadb() {
            tables.push(("mysql", "user"));
        }
        for (schema, name) in tables {
            let obj = ObjectRef {
                schema: Some(schema.into()),
                name: name.into(),
            };
            let e = fx.s.ddl_context(&obj).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, DDL_SYSTEM_TABLE),
                "{kind:?} {schema}.{name}"
            );
        }
        // The current database, when the object names none.
        let mut in_mysql = fx.params.clone();
        in_mysql.database = Some("mysql".into());
        let s = connect_mysql_editing_structure(&in_mysql).await.unwrap();
        let e = s
            .ddl_context(&ObjectRef {
                schema: None,
                name: "time_zone_name".into(),
            })
            .await
            .unwrap_err();
        assert_eq!(e.message, DDL_SYSTEM_TABLE, "{kind:?}");
        s.close().await.unwrap();
        // A context that names one is refused by the commit too.
        fx.run("CREATE TABLE t (a int)").await;
        let (mut ctx, plan) = fx.plan("t", &[alter("a", comment("k"))]).await;
        ctx.info.object.schema = Some("MYSQL".into());
        assert_refused(fx.s.apply_ddl(&ctx, &plan).await, DDL_SYSTEM_TABLE, "apply");
    }
}

#[tokio::test]
async fn views_are_refused() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE t (a int)").await;
        fx.run("CREATE VIEW v AS SELECT a FROM t").await;
        let view = fx.context("v").await;
        let e = ddl::plan(&view, &[alter("a", comment("k"))]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("is a view"), "{kind:?} {e:?}");
        let (_, plan) = fx.plan("t", &[alter("a", comment("k"))]).await;
        assert_refused(fx.s.apply_ddl(&view, &plan).await, "only a table can be altered", "view");
    }
}

/// Issue #668: InnoDB needs an index on both sides of a foreign key (the referencing
/// columns, the referenced ones), first columns in key order, no prefix length, and refuses
/// `DROP INDEX` of the last index that can serve. The table info names the key of the only
/// such index (`IndexInfo.owner`, `ForeignKey`), whichever table or database the key is in,
/// and the structure editor refuses that drop before anything is sent. An index another one
/// can replace is not marked and is dropped; when a commit drops both, the server refuses
/// it and the outcome says so, nothing applied. A plain index is not marked.
#[tokio::test]
async fn an_index_a_foreign_key_needs_is_named_and_kept() {
    use tablemax_lib::driver::meta::{IndexOwner, IndexOwnerKind};
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        let other = unique_schema();
        let _drop_other = DropDb {
            params: params_from_url(&url, kind),
            name: other.clone(),
        };
        fx.run(&format!("CREATE DATABASE `{other}`")).await;
        for sql in [
            "CREATE TABLE p (id int PRIMARY KEY, code int, a int, b int, s varchar(20), \
             note int, UNIQUE KEY uc (code), UNIQUE KEY uab (a, b), UNIQUE KEY us (s), \
             KEY plain (note))",
            // The referencing index InnoDB creates takes the constraint's name.
            "CREATE TABLE c (id int PRIMARY KEY, pcode int, x int, \
             CONSTRAINT fk_c FOREIGN KEY (pcode) REFERENCES p (code))",
            // Two indexes can serve: neither is needed alone.
            "CREATE TABLE c2 (id int PRIMARY KEY, pcode int, x int, KEY k1 (pcode), \
             KEY k2 (pcode, x), CONSTRAINT fk_c2 FOREIGN KEY (pcode) REFERENCES p (code))",
            // A prefix index cannot serve: the full index is needed.
            "CREATE TABLE c3 (id int PRIMARY KEY, s varchar(20), KEY ks (s(5)), \
             CONSTRAINT fk_c3 FOREIGN KEY (s) REFERENCES p (s))",
            "CREATE TABLE tree (id int PRIMARY KEY, code int, parent int, UNIQUE KEY ucode (code), \
             CONSTRAINT fk_tree FOREIGN KEY (parent) REFERENCES tree (code))",
            // A referenced key beside a longer index that starts with it: MariaDB uses the
            // longer one, MySQL 8.4 (`restrict_fk_on_non_standard_key`) only a whole UNIQUE key.
            "CREATE TABLE p2 (id int PRIMARY KEY, code int, a int, UNIQUE KEY uc2 (code), \
             KEY kca (code, a))",
            "CREATE TABLE c4 (id int PRIMARY KEY, pcode int, \
             CONSTRAINT fk_c4 FOREIGN KEY (pcode) REFERENCES p2 (code))",
        ] {
            fx.run(sql).await;
        }
        fx.run(&format!(
            "CREATE TABLE `{other}`.cx (id int PRIMARY KEY, a int, b int, \
             CONSTRAINT fk_x FOREIGN KEY (a, b) REFERENCES `{}`.p (a, b))",
            fx.db
        ))
        .await;
        let owner = |db: Option<&str>, t: Option<&str>, c: &str| {
            Some(IndexOwner {
                kind: IndexOwnerKind::ForeignKey,
                name: c.into(),
                table: t.map(|t| ObjectRef {
                    schema: Some(db.unwrap_or(&fx.db).to_string()),
                    name: t.into(),
                }),
            })
        };
        let of = |info: &tablemax_lib::driver::meta::TableInfo, n: &str| {
            info.indexes
                .iter()
                .find(|i| i.name == n)
                .unwrap_or_else(|| panic!("{kind:?}: no index {n}: {info:?}"))
                .owner
                .clone()
        };
        let p = fx.admin.table_info(&fx.obj("p")).await.unwrap();
        assert_eq!(of(&p, "uc"), owner(None, Some("c"), "fk_c"), "{kind:?}");
        // A key of another database: MySQL reads it from its data dictionary; MariaDB
        // would open every table of the server for it, so it is left to the server there.
        let uab = if fx.mariadb() { None } else { owner(Some(&other), Some("cx"), "fk_x") };
        assert_eq!(of(&p, "uab"), uab, "{kind:?}");
        assert_eq!(of(&p, "us"), owner(None, Some("c3"), "fk_c3"), "{kind:?}");
        assert_eq!(of(&p, "plain"), None, "{kind:?}");
        let c = fx.admin.table_info(&fx.obj("c")).await.unwrap();
        assert_eq!(of(&c, "fk_c"), owner(None, None, "fk_c"), "{kind:?}");
        let c2 = fx.admin.table_info(&fx.obj("c2")).await.unwrap();
        assert_eq!((of(&c2, "k1"), of(&c2, "k2")), (None, None), "{kind:?}");
        let c3 = fx.admin.table_info(&fx.obj("c3")).await.unwrap();
        assert_eq!(of(&c3, "fk_c3"), owner(None, None, "fk_c3"), "{kind:?}");
        assert_eq!(of(&c3, "ks"), None, "{kind:?}");
        let p2 = fx.admin.table_info(&fx.obj("p2")).await.unwrap();
        let mysql = !fx.mariadb();
        let uc2 = if mysql { owner(None, Some("c4"), "fk_c4") } else { None };
        assert_eq!(of(&p2, "uc2"), uc2, "{kind:?}");
        assert_eq!(of(&p2, "kca"), None, "{kind:?}");
        let tree = fx.admin.table_info(&fx.obj("tree")).await.unwrap();
        assert_eq!(of(&tree, "ucode"), owner(None, None, "fk_tree"), "{kind:?}");
        assert_eq!(of(&tree, "fk_tree"), owner(None, None, "fk_tree"), "{kind:?}");

        // Refused before anything is sent, naming the key and its table.
        let drop = |n: &str| AlterOp::DropIndex { name: n.into() };
        for (table, index, why) in [
            ("p", "uc", "is needed by the foreign key \"fk_c\" of table \"c\"".to_string()),
            ("c", "fk_c", "is needed by the foreign key \"fk_c\" of this table".to_string()),
            ("tree", "ucode", "is needed by the foreign key \"fk_tree\" of this table".to_string()),
        ] {
            let ctx = fx.context(table).await;
            let e = ddl::plan(&ctx, &[drop(index)]).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}");
            assert_eq!(e.message, format!("change 0: index \"{index}\" {why}"), "{kind:?}");
        }

        // The other database's key: refused here on MySQL, by the server on MariaDB (1553,
        // reported as the server says it, nothing applied).
        if fx.mariadb() {
            let out = fx.commit("p", &[drop("uab")]).await;
            assert!(!out.applied && out.committed == 0, "{kind:?}: {out:?}");
            let e = out.error.expect("the server's refusal");
            assert_eq!(e.kind, ErrorKind::Query, "{kind:?}: {e:?}");
            assert!(e.message.contains("uab"), "{kind:?}: {e:?}");
            assert!(fx.show("p").await.contains("UNIQUE KEY `uab`"));
        } else {
            let e = ddl::plan(&fx.context("p").await, &[drop("uab")]).unwrap_err();
            assert_eq!(
                e.message,
                format!(
                    "change 0: index \"uab\" is needed by the foreign key \"fk_x\" of table \
                     \"{other}\".\"cx\""
                )
            );
        }

        // Both replaceable indexes in one commit: the server refuses, said as it says it.
        let out = fx.commit("c2", &[drop("k1"), drop("k2")]).await;
        assert!(!out.applied && out.committed == 0, "{kind:?}: {out:?}");
        let e = out.error.expect("the server's refusal");
        assert_eq!(e.kind, ErrorKind::Query, "{kind:?}: {e:?}");
        assert!(e.message.contains("k1") || e.message.contains("k2"), "{kind:?}: {e:?}");
        let show = fx.show("c2").await;
        assert!(show.contains("KEY `k1`") && show.contains("KEY `k2`"), "{show}");
        // One of them goes; the other is then the one the key needs.
        fx.applied("c2", &[drop("k1")]).await;
        let c2 = fx.admin.table_info(&fx.obj("c2")).await.unwrap();
        assert_eq!(of(&c2, "k2"), owner(None, None, "fk_c2"), "{kind:?}");
        // A plain index goes.
        fx.applied("p", &[drop("plain")]).await;
        // MariaDB takes the drop of uc2 (kca serves); MySQL would refuse it, and so do we.
        if mysql {
            let e = ddl::plan(&fx.context("p2").await, &[drop("uc2")]).unwrap_err();
            assert_eq!(
                e.message,
                "change 0: index \"uc2\" is needed by the foreign key \"fk_c4\" of table \"c4\""
            );
        } else {
            fx.applied("p2", &[drop("uc2")]).await;
        }
    }
}

/// What a second `table_info` of a table sends on MySQL: the object's kind, its columns,
/// its indexes, what needs them (issue #668), its foreign keys.
const TABLE_OPEN_STATEMENTS: i64 = 5;

/// Issue #668: a table open (`table_info`, the grid's read) sends a fixed number of
/// statements, the foreign key read included, whatever the number of keys and indexes: one
/// more than before #668, never one per index or per key. Counted with the session's
/// `Questions` on a second open (the first one also fills the session's caches).
#[tokio::test]
async fn a_table_open_sends_a_fixed_number_of_statements() {
    for (url, kind) in targets() {
        let fx = fixture(&url, kind).await;
        fx.run("CREATE TABLE p (id int PRIMARY KEY, code int, UNIQUE KEY uc (code), KEY k1 (id, code))")
            .await;
        fx.run("CREATE TABLE c (id int PRIMARY KEY, a int, b int, \
                CONSTRAINT f1 FOREIGN KEY (a) REFERENCES p (code), \
                CONSTRAINT f2 FOREIGN KEY (b) REFERENCES p (code))")
            .await;
        let questions = async || {
            let rs = fx
                .admin
                .query_full(&Statement {
                    sql: "SHOW SESSION STATUS LIKE 'Questions'".into(),
                    params: vec![],
                })
                .await
                .unwrap();
            text(&rs.rows[0][1]).parse::<i64>().unwrap()
        };
        // What reading the counter itself adds, measured the same way.
        let a = questions().await;
        let overhead = questions().await - a;
        let mut sent = Vec::new();
        for table in ["p", "c", "p"] {
            fx.admin.table_info(&fx.obj(table)).await.unwrap();
            let before = questions().await;
            fx.admin.table_info(&fx.obj(table)).await.unwrap();
            sent.push(questions().await - before - overhead);
        }
        // The same count for a referenced table and a referencing one, pinned as the
        // server counts it (MariaDB also reads its JSON checks in `columns_of`, yet its
        // `Questions` gives the same number: pinned as measured, not derived).
        assert_eq!(sent, vec![TABLE_OPEN_STATEMENTS; 3], "{kind:?}");
    }
}
