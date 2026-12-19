//! SQLite structure editing end to end (plan 2026-12-08-tablemax-structure-editing-01,
//! Task 10): `Session::ddl_context`, `ddl::plan` and `Session::apply_ddl`, the path
//! `SessionManager::structure_apply` takes, on real database files in temporary folders.
//!
//! SQLite structure editing is not switched on yet (`structure_editing_ready` stays false
//! until its own pull request, with the interface): these tests open their editing sessions
//! with `connect_sqlite_editing_structure`, the test-only constructor, and
//! `structure_editing_stays_off_until_activated` checks that every other session refuses.
//!
//! What is checked from outside goes through a second rusqlite connection on the same file
//! (never `std::fs` on a file a connection holds: closing it would drop SQLite's locks).
//! Own binary: it shortens the process-wide lock wait bound to [`LOCK_SECS`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use rusqlite::types::ValueRef;
use tablemax_lib::driver::cancel::StatementCancel;
use tablemax_lib::driver::ddl::{
    self, AlterOp, ColumnDefault, ColumnPatch, DDL_TX_OPEN, DdlContext, DdlNote, DdlPlan,
    NewColumn, NewIndex, STRUCTURE_CHANGED, StructureOutcome, set_ddl_lock_timeout_secs,
};
use tablemax_lib::driver::ddl::TableAction;
use tablemax_lib::driver::ddl::table_action::plan_table_action;
use tablemax_lib::driver::sqlite::{connect_sqlite, connect_sqlite_editing_structure};
use tablemax_lib::driver::{
    DriverKind, ObjectRef, Session, capabilities, structure_editing_ready,
};
use tablemax_lib::error::{AppResult, ErrorKind};

/// The lock wait bound of every structure commit of this binary.
const LOCK_SECS: u64 = 1;

// ---------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------

struct Db {
    _dir: tempfile::TempDir,
    path: PathBuf,
    /// The editing session.
    s: Arc<dyn Session>,
    /// Setup and checks, beside the session.
    raw: Connection,
}

/// A new database file holding `script`, and an editing session on it.
async fn db(script: &str) -> Db {
    set_ddl_lock_timeout_secs(LOCK_SECS);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let raw = Connection::open(&path).unwrap();
    raw.execute_batch(script).unwrap();
    let s = connect_sqlite_editing_structure(&path).await.unwrap();
    Db {
        _dir: dir,
        path,
        s,
        raw,
    }
}

fn obj(name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some("main".into()),
        name: name.into(),
    }
}

impl Db {
    /// The context and plan of `ops` on `table`: what the manager reads for a commit.
    async fn plan_on(&self, schema: &str, table: &str, ops: &[AlterOp]) -> (DdlContext, DdlPlan) {
        let o = ObjectRef {
            schema: Some(schema.into()),
            name: table.into(),
        };
        let ctx = self.s.ddl_context(&o).await.unwrap();
        let plan = ddl::plan(&ctx, ops).unwrap_or_else(|e| panic!("{ops:?}: {e:?}"));
        (ctx, plan)
    }

    async fn plan(&self, table: &str, ops: &[AlterOp]) -> (DdlContext, DdlPlan) {
        self.plan_on("main", table, ops).await
    }

    async fn commit(&self, table: &str, ops: &[AlterOp]) -> (DdlPlan, AppResult<StructureOutcome>) {
        let (ctx, plan) = self.plan(table, ops).await;
        let out = self.s.apply_ddl(&ctx, &plan).await;
        (plan, out)
    }

    /// Rows of `sql` on the side connection, each value with its storage class.
    fn rows(&self, sql: &str) -> Vec<Vec<String>> {
        dump(&self.raw, sql)
    }

    /// The schema of the file and the rows (with rowids where asked) of `tables`.
    fn snapshot(&self, tables: &[&str]) -> Vec<Vec<String>> {
        let mut out =
            self.rows("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name");
        for t in tables {
            out.extend(self.rows(&format!("SELECT * FROM \"{t}\" ORDER BY 1")));
        }
        out
    }

    /// A pragma of the editing session.
    async fn session_pragma(&self, name: &str) -> String {
        let out = self.s.execute(&format!("PRAGMA {name}")).await.unwrap();
        format!("{:?}", out.result.expect("rows").rows[0][0])
    }
}

fn dump(c: &Connection, sql: &str) -> Vec<Vec<String>> {
    let mut stmt = c.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let n = stmt.column_count();
    let mut rows = stmt.query([]).unwrap();
    let mut out = Vec::new();
    while let Some(r) = rows.next().unwrap() {
        out.push(
            (0..n)
                .map(|i| match r.get_ref(i).unwrap() {
                    ValueRef::Null => "NULL".to_string(),
                    ValueRef::Integer(v) => format!("i:{v}"),
                    ValueRef::Real(v) => format!("r:{v}"),
                    ValueRef::Text(t) => format!("t:{}", String::from_utf8_lossy(t)),
                    ValueRef::Blob(b) => format!("b:{b:?}"),
                })
                .collect(),
        );
    }
    out
}

fn one(c: &Connection, sql: &str) -> String {
    dump(c, sql)[0][0].clone()
}

fn add(name: &str, type_name: &str, nullable: bool, default: ColumnDefault) -> AlterOp {
    AlterOp::AddColumn {
        column: NewColumn {
            name: name.into(),
            type_name: type_name.into(),
            nullable,
            default,
            comment: None,
        },
    }
}

fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
    AlterOp::AlterColumn {
        name: name.into(),
        patch,
    }
}

fn retype(name: &str, type_name: &str) -> AlterOp {
    alter(
        name,
        ColumnPatch {
            type_name: Some(type_name.into()),
            ..ColumnPatch::default()
        },
    )
}

fn not_null(name: &str) -> AlterOp {
    alter(
        name,
        ColumnPatch {
            nullable: Some(false),
            ..ColumnPatch::default()
        },
    )
}

fn rename_column(name: &str, to: &str) -> AlterOp {
    alter(
        name,
        ColumnPatch {
            name: Some(to.into()),
            ..ColumnPatch::default()
        },
    )
}

fn add_index(name: &str, columns: &[&str], unique: bool) -> AlterOp {
    AlterOp::AddIndex {
        index: NewIndex {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
        },
    }
}

fn drop_column(name: &str) -> AlterOp {
    AlterOp::DropColumn { name: name.into() }
}

fn drop_index(name: &str) -> AlterOp {
    AlterOp::DropIndex { name: name.into() }
}

fn rename_table(name: &str) -> AlterOp {
    AlterOp::RenameTable { name: name.into() }
}

fn expr(e: &str) -> ColumnDefault {
    ColumnDefault::Expression(e.into())
}

#[track_caller]
fn assert_applied(out: &AppResult<StructureOutcome>) {
    let o = out.as_ref().unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        o.applied && o.failed_index.is_none() && o.error.is_none() && o.committed == 0,
        "{o:?}"
    );
}

// ---------------------------------------------------------------------------------------
// Plan kinds
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn direct_alters_keep_data() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT, b INT, c TEXT);
         CREATE INDEX t_c ON t (c);
         INSERT INTO t VALUES (1, 'x', 10, 'p'), (2, 'y', 20, 'q'), (5, NULL, NULL, 'r');")
    .await;
    // Rename a column: alone (a rename never shares a commit with a rebuild).
    let (plan, out) = db.commit("t", &[rename_column("a", "a2")]).await;
    assert!(!plan.rebuild, "{plan:?}");
    assert_applied(&out);
    // Add, drop, index, drop index, rename the table.
    let ops = [
        add("d", "TEXT", true, expr("'dflt'")),
        drop_column("b"),
        add_index("t_a2", &["a2"], true),
        drop_index("t_c"),
        rename_table("t2"),
    ];
    let (plan, out) = db.commit("t", &ops).await;
    assert!(!plan.rebuild, "{plan:?}");
    assert!(plan.statements.iter().all(|s| !s.contains("__tablemax_new")));
    assert_applied(&out);
    assert_eq!(
        db.rows("SELECT rowid, * FROM t2 ORDER BY rowid"),
        vec![
            vec!["i:1", "i:1", "t:x", "t:p", "t:dflt"],
            vec!["i:2", "i:2", "t:y", "t:q", "t:dflt"],
            vec!["i:5", "i:5", "NULL", "t:r", "t:dflt"],
        ]
    );
    assert_eq!(
        db.rows("SELECT name FROM sqlite_schema WHERE type = 'index' ORDER BY name"),
        vec![vec!["t:t_a2"]]
    );
    assert!(dump(&db.raw, "SELECT 1 FROM sqlite_schema WHERE name = 't'").is_empty());
}

#[tokio::test]
async fn rebuild_changes_type_nullability_and_default() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, n TEXT, v TEXT DEFAULT 'a');
         INSERT INTO t VALUES (1, '007', 'x'), (2, '12', NULL);")
    .await;
    let ops = [
        retype("n", "INTEGER"),
        alter(
            "v",
            ColumnPatch {
                nullable: Some(false),
                default: Some(expr("'z'")),
                ..ColumnPatch::default()
            },
        ),
    ];
    // v holds a NULL: NOT NULL fails first, everything stays.
    let before = db.snapshot(&["t"]);
    let (plan, out) = db.commit("t", &ops).await;
    assert!(plan.rebuild && plan.notes.contains(&DdlNote::TableRebuild), "{plan:?}");
    let o = out.unwrap();
    assert!(!o.applied && o.failed_index.is_some(), "{o:?}");
    assert_eq!(db.snapshot(&["t"]), before);
    db.raw.execute_batch("UPDATE t SET v = 'y' WHERE v IS NULL").unwrap();
    let (_, out) = db.commit("t", &ops).await;
    assert_applied(&out);
    assert_eq!(
        db.rows("SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('t') ORDER BY cid"),
        vec![
            vec!["t:id", "t:INTEGER", "i:0", "NULL"],
            vec!["t:n", "t:INTEGER", "i:0", "NULL"],
            vec!["t:v", "t:TEXT", "i:1", "t:'z'"],
        ]
    );
    assert_eq!(
        db.rows("SELECT * FROM t ORDER BY id"),
        vec![vec!["i:1", "i:7", "t:x"], vec!["i:2", "i:12", "t:y"]]
    );
}

#[tokio::test]
async fn rebuild_keeps_rows_rowids_indexes_triggers_and_views() {
    let db = db("CREATE TABLE t (code TEXT, qty INT, note TEXT);
         CREATE INDEX t_code ON t (code);
         CREATE UNIQUE INDEX t_note ON t (note) WHERE note IS NOT NULL;
         CREATE TABLE log (what TEXT);
         CREATE TRIGGER t_ins AFTER INSERT ON t BEGIN INSERT INTO log VALUES (new.code); END;
         CREATE VIEW v AS SELECT code, qty * 2 AS dbl FROM t;
         CREATE VIEW vv AS SELECT * FROM v WHERE dbl > 0;
         INSERT INTO t VALUES ('a', 1, 'n1'), ('b', 2, NULL), ('c', 3, 'n3'), ('d', 4, NULL);
         DELETE FROM t WHERE code = 'b';
         DELETE FROM log;")
    .await;
    let rows_before = db.rows("SELECT rowid, * FROM t ORDER BY rowid");
    let schema_before = db.rows(
        "SELECT type, name, sql FROM sqlite_schema WHERE name <> 't' ORDER BY type, name",
    );
    let (plan, out) = db.commit("t", &[retype("qty", "REAL")]).await;
    assert!(plan.rebuild);
    assert_applied(&out);
    let rows_after = db.rows("SELECT rowid, code, CAST(qty AS INT), note FROM t ORDER BY rowid");
    assert_eq!(rows_after.len(), rows_before.len());
    for (a, b) in rows_after.iter().zip(&rows_before) {
        assert_eq!(a, b, "rowid and values kept");
    }
    assert_eq!(db.rows("SELECT typeof(qty) FROM t LIMIT 1"), vec![vec!["t:real"]]);
    // Indexes, triggers and views: the same text as before.
    assert_eq!(
        db.rows("SELECT type, name, sql FROM sqlite_schema WHERE name <> 't' ORDER BY type, name"),
        schema_before
    );
    db.raw.execute_batch("INSERT INTO t VALUES ('e', 5, NULL)").unwrap();
    assert_eq!(db.rows("SELECT what FROM log"), vec![vec!["t:e"]]);
    assert_eq!(
        db.rows("SELECT code, CAST(dbl AS INT) FROM vv ORDER BY code"),
        vec![
            vec!["t:a", "i:2"],
            vec!["t:c", "i:6"],
            vec!["t:d", "i:8"],
            vec!["t:e", "i:10"]
        ]
    );
    assert!(db.raw.execute_batch("INSERT INTO t VALUES ('f', 6, 'n1')").is_err(), "unique index kept");
    assert_eq!(one(&db.raw, "PRAGMA integrity_check"), "t:ok");
}

#[tokio::test]
async fn rebuild_keeps_autoincrement_counter() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v INT);
         INSERT INTO t (v) VALUES (1), (2), (3), (4), (5);
         DELETE FROM t WHERE id > 3;")
    .await;
    let (plan, out) = db.commit("t", &[retype("v", "TEXT")]).await;
    assert!(plan.rebuild);
    assert_applied(&out);
    db.raw.execute_batch("INSERT INTO t (v) VALUES ('new')").unwrap();
    assert_eq!(one(&db.raw, "SELECT max(id) FROM t"), "i:6");
    assert_eq!(
        db.rows("SELECT name, seq FROM sqlite_sequence"),
        vec![vec!["t:t", "i:6"]]
    );
}

#[tokio::test]
async fn rebuild_keeps_check_collate_and_table_constraints() {
    let db = db("CREATE TABLE t (
           id INTEGER PRIMARY KEY,
           name TEXT COLLATE NOCASE CHECK (length(name) > 0),
           a INT, b INT, x INT,
           UNIQUE (a, b),
           CHECK (x IS NULL OR x > 0)
         );
         INSERT INTO t VALUES (1, 'Ann', 1, 1, 5);")
    .await;
    let (plan, out) = db.commit("t", &[retype("x", "REAL")]).await;
    assert!(plan.rebuild);
    assert_applied(&out);
    let sql = one(&db.raw, "SELECT sql FROM sqlite_schema WHERE name = 't'");
    for kept in ["COLLATE NOCASE", "CHECK (length(name) > 0)", "UNIQUE (a, b)", "CHECK (x IS NULL OR x > 0)"] {
        assert!(sql.contains(kept), "{kept} in {sql}");
    }
    assert_eq!(one(&db.raw, "SELECT count(*) FROM t WHERE name = 'ANN'"), "i:1");
    for bad in [
        "INSERT INTO t VALUES (2, '', 2, 2, NULL)",
        "INSERT INTO t VALUES (3, 'b', 1, 1, NULL)",
        "INSERT INTO t VALUES (4, 'c', 3, 3, -1)",
    ] {
        assert!(db.raw.execute_batch(bad).is_err(), "{bad}");
    }
}

#[tokio::test]
async fn children_still_reference_the_rebuilt_table() {
    let db = db("CREATE TABLE p (id INTEGER PRIMARY KEY, v TEXT);
         CREATE TABLE c (id INTEGER PRIMARY KEY, p_id INT REFERENCES p (id) ON DELETE CASCADE);
         INSERT INTO p VALUES (1, 'a'), (2, 'b');
         INSERT INTO c VALUES (10, 1), (20, 2);")
    .await;
    db.s.execute("PRAGMA foreign_keys = ON").await.unwrap();
    let child_sql = one(&db.raw, "SELECT sql FROM sqlite_schema WHERE name = 'c'");
    let (plan, out) = db.commit("p", &[retype("v", "BLOB")]).await;
    assert!(plan.rebuild);
    assert_applied(&out);
    // The DROP TABLE of the rebuild ran with foreign keys off: no cascade.
    assert_eq!(db.rows("SELECT * FROM c ORDER BY id").len(), 2);
    assert_eq!(one(&db.raw, "SELECT sql FROM sqlite_schema WHERE name = 'c'"), child_sql);
    assert_eq!(db.session_pragma("foreign_keys").await, "Int(1)");
    let orphan = db.s.execute("INSERT INTO c VALUES (30, 99)").await;
    assert!(orphan.is_err(), "the child still references the rebuilt parent");
    db.s.execute("DELETE FROM p WHERE id = 1").await.unwrap();
    assert_eq!(db.rows("SELECT id FROM c"), vec![vec!["i:20"]], "cascade kept");
}

#[tokio::test]
async fn rebuild_rolls_back_on_foreign_key_violation() {
    // The orphan goes in with foreign keys off (the bundled SQLite turns them on).
    let db = db("PRAGMA foreign_keys = OFF;
         CREATE TABLE p (id INTEGER PRIMARY KEY);
         CREATE TABLE child_tbl (id INTEGER PRIMARY KEY, p_id INT REFERENCES p (id), v INT);
         INSERT INTO p VALUES (1);
         INSERT INTO child_tbl VALUES (1, 1, 0), (2, 42, 0);")
    .await;
    db.s.execute("PRAGMA foreign_keys = ON").await.unwrap();
    let before = db.snapshot(&["p", "child_tbl"]);
    let (plan, out) = db.commit("child_tbl", &[retype("v", "TEXT")]).await;
    assert!(plan.rebuild);
    let o = out.unwrap();
    assert!(!o.applied && o.failed_index.is_none(), "{o:?}");
    let message = o.error.unwrap().message;
    assert!(message.contains("FOREIGN KEY") && message.contains("\"child_tbl\""), "{message}");
    assert!(message.contains("rowid 2") && message.contains("\"p\""), "{message}");
    assert_eq!(db.snapshot(&["p", "child_tbl"]), before);
    assert_eq!(db.session_pragma("foreign_keys").await, "Int(1)");
    // Rebuilt and renamed in one commit: checked under its new name.
    let (plan, out) = db
        .commit("child_tbl", &[retype("v", "TEXT"), rename_table("kids")])
        .await;
    assert!(plan.rebuild);
    let o = out.unwrap();
    assert!(!o.applied, "{o:?}");
    assert!(o.error.unwrap().message.contains("\"kids\""));
    assert_eq!(db.snapshot(&["p", "child_tbl"]), before);
}

#[tokio::test]
async fn orphan_in_an_unrelated_table_does_not_block_a_rebuild() {
    let db = db("PRAGMA foreign_keys = OFF;
         CREATE TABLE p (id INTEGER PRIMARY KEY);
         CREATE TABLE c (id INTEGER PRIMARY KEY, p_id INT REFERENCES p (id));
         CREATE TABLE u (id INTEGER PRIMARY KEY, v INT);
         CREATE TABLE broken (x INT REFERENCES p (nope));
         INSERT INTO c VALUES (1, 99);
         INSERT INTO u VALUES (1, 1);")
    .await;
    let (plan, out) = db.commit("u", &[retype("v", "TEXT")]).await;
    assert!(plan.rebuild);
    assert_applied(&out);
    assert_eq!(db.rows("SELECT typeof(v) FROM u"), vec![vec!["t:text"]]);
}

/// The table rebuilt is the PARENT: its new type stops a child value from matching.
#[tokio::test]
async fn parent_side_violation_is_refused() {
    let db = db("CREATE TABLE p (id INTEGER PRIMARY KEY, code INTEGER UNIQUE);
         CREATE TABLE c (id INTEGER PRIMARY KEY, p_code TEXT REFERENCES p (code));
         INSERT INTO p VALUES (1, 7);
         INSERT INTO c VALUES (1, '007');")
    .await;
    assert!(dump(&db.raw, "PRAGMA foreign_key_check").is_empty(), "consistent before");
    let before = db.snapshot(&["p", "c"]);
    let (plan, out) = db.commit("p", &[retype("code", "TEXT")]).await;
    assert!(plan.rebuild);
    let o = out.unwrap();
    assert!(!o.applied && o.failed_index.is_none(), "{o:?}");
    let message = o.error.unwrap().message;
    assert!(message.contains("\"c\" rowid 1") && message.contains("\"p\""), "{message}");
    assert_eq!(db.snapshot(&["p", "c"]), before);
}

/// A TEMP trigger of the session on the table is not in the context and the rebuild's
/// DROP TABLE would drop it without a word.
#[tokio::test]
async fn temp_trigger_on_the_table_refuses_a_rebuild() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         CREATE TABLE log (x);")
    .await;
    db.s.execute("CREATE TEMP TRIGGER tt AFTER INSERT ON main.t BEGIN INSERT INTO log VALUES (1); END")
        .await
        .unwrap();
    let before = db.snapshot(&["t"]);
    let (_, out) = db.commit("t", &[retype("v", "BLOB")]).await;
    let e = out.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert!(e.message.contains("TEMP trigger"), "{}", e.message);
    assert_eq!(db.snapshot(&["t"]), before);
    // A direct plan keeps it (SQLite's own ALTER carries it).
    let (_, out) = db.commit("t", &[add("w", "TEXT", true, ColumnDefault::None)]).await;
    assert_applied(&out);
    db.s.execute("INSERT INTO t (id) VALUES (1)").await.unwrap();
    assert_eq!(db.rows("SELECT count(*) FROM log"), vec![vec!["i:1"]]);
}

#[tokio::test]
async fn rename_blocked_by_a_broken_view_says_so() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY);
         CREATE TABLE x (a);
         CREATE VIEW bv AS SELECT a FROM x;
         PRAGMA legacy_alter_table = ON;
         DROP TABLE x;")
    .await;
    let (_, out) = db.commit("t", &[rename_table("t2")]).await;
    let o = out.unwrap();
    assert!(!o.applied && o.failed_index == Some(0), "{o:?}");
    let message = o.error.unwrap().message;
    assert!(message.contains("already broken"), "{message}");
}

#[tokio::test]
async fn foreign_keys_restored_after_success_and_failure() {
    for fk in [false, true] {
        let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             INSERT INTO t VALUES (1, NULL);")
        .await;
        let on = if fk { "ON" } else { "OFF" };
        db.s.execute(&format!("PRAGMA foreign_keys = {on}")).await.unwrap();
        db.s.execute("PRAGMA legacy_alter_table = ON").await.unwrap();
        db.s.execute("PRAGMA busy_timeout = 1234").await.unwrap();
        let expect_fk = format!("Int({})", i32::from(fk));
        // Failure (NOT NULL over a NULL), then success, then a direct plan.
        for ops in [
            vec![not_null("v")],
            vec![retype("v", "INTEGER")],
            vec![add("w", "TEXT", true, ColumnDefault::None)],
        ] {
            let (_, out) = db.commit("t", &ops).await;
            out.unwrap();
            assert_eq!(db.session_pragma("foreign_keys").await, expect_fk, "{ops:?}");
            assert_eq!(db.session_pragma("legacy_alter_table").await, "Int(1)", "{ops:?}");
            assert_eq!(db.session_pragma("busy_timeout").await, "Int(1234)", "{ops:?}");
        }
    }
}

/// Gate 2 of #560: the user's Cancel, requested while the commit waits for the write lock
/// (an interrupt then would stop the wait, here none is sent), stops it before its first
/// statement once the lock is granted: rolled back, `Cancelled`, settings restored. Gate 1:
/// the rebuild is said in the preview.
#[tokio::test]
async fn cancel_between_steps_runs_no_statement() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         INSERT INTO t VALUES (1, 'a');")
    .await;
    db.s.execute("PRAGMA foreign_keys = ON").await.unwrap();
    let before = db.snapshot(&["t"]);
    let (ctx, plan) = db.plan("t", &[retype("v", "INTEGER")]).await;
    assert!(plan.rebuild);
    assert!(plan.notes.contains(&DdlNote::TableRebuild), "{:?}", plan.notes);
    db.raw.execute_batch("BEGIN IMMEDIATE").unwrap();
    let cancel = StatementCancel::default();
    let (s, c) = (db.s.clone(), cancel.clone());
    let commit = tokio::spawn(async move { s.apply_ddl_cancellable(&ctx, &plan, &c).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    cancel.request();
    tokio::time::sleep(Duration::from_millis(100)).await;
    db.raw.execute_batch("COMMIT").unwrap();
    let e = commit.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
    assert_eq!(db.snapshot(&["t"]), before);
    assert_eq!(db.session_pragma("foreign_keys").await, "Int(1)");
    db.s.execute("BEGIN").await.unwrap();
    db.s.execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn failure_rolls_back_every_statement() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT, w INT);
         CREATE INDEX t_w ON t (w);
         CREATE TRIGGER t_upd AFTER UPDATE ON t BEGIN SELECT 1; END;
         CREATE VIEW tv AS SELECT v FROM t;
         INSERT INTO t VALUES (1, NULL, 1), (2, 'x', 2);")
    .await;
    let before = db.snapshot(&["t"]);
    let (plan, out) = db
        .commit("t", &[not_null("v"), add_index("t_v", &["v"], false)])
        .await;
    assert!(plan.rebuild);
    let o = out.unwrap();
    assert!(!o.applied, "{o:?}");
    let failed = o.failed_index.expect("a statement failed");
    assert!(plan.statements[failed].starts_with("INSERT"), "{}", plan.statements[failed]);
    assert!(o.error.unwrap().message.contains("NOT NULL"));
    assert_eq!(db.snapshot(&["t"]), before);
    assert_eq!(one(&db.raw, "PRAGMA integrity_check"), "t:ok");
    // The session is usable and outside any transaction.
    db.s.execute("BEGIN").await.unwrap();
    db.s.execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn without_rowid_and_strict_tables() {
    let db = db("CREATE TABLE w (k TEXT PRIMARY KEY, v INT) WITHOUT ROWID;
         CREATE TABLE s (id INTEGER PRIMARY KEY, v INT, t TEXT) STRICT;
         INSERT INTO w VALUES ('a', 1), ('b', 2);
         INSERT INTO s VALUES (1, 1, '1'), (2, 2, 'x');")
    .await;
    let (plan, out) = db.commit("w", &[retype("v", "TEXT")]).await;
    assert!(plan.rebuild);
    assert!(plan.statements.iter().all(|s| !s.contains("rowid")), "{plan:?}");
    assert_applied(&out);
    assert!(one(&db.raw, "SELECT sql FROM sqlite_schema WHERE name = 'w'").contains("WITHOUT ROWID"));
    assert_eq!(
        db.rows("SELECT k, v, typeof(v) FROM w ORDER BY k"),
        vec![vec!["t:a", "t:1", "t:text"], vec!["t:b", "t:2", "t:text"]]
    );
    // STRICT: 'x' cannot become an INTEGER; the commit fails and nothing changes.
    let before = db.snapshot(&["s"]);
    let (plan, out) = db.commit("s", &[retype("t", "INTEGER")]).await;
    assert!(plan.rebuild);
    let o = out.unwrap();
    assert!(!o.applied && o.failed_index.is_some(), "{o:?}");
    assert_eq!(db.snapshot(&["s"]), before);
    db.raw.execute_batch("UPDATE s SET t = '2' WHERE id = 2").unwrap();
    let (_, out) = db.commit("s", &[retype("t", "INTEGER")]).await;
    assert_applied(&out);
    assert!(one(&db.raw, "SELECT sql FROM sqlite_schema WHERE name = 's'").contains("STRICT"));
    assert_eq!(db.rows("SELECT typeof(t) FROM s"), vec![vec!["t:integer"], vec!["t:integer"]]);
}

#[tokio::test]
async fn attached_database_index() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY);").await;
    let aux = db.path.with_file_name("aux.db");
    {
        let c = Connection::open(&aux).unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, code TEXT, qty INT);
             INSERT INTO items VALUES (1, 'a', 1), (2, 'b', 2);",
        )
        .unwrap();
    }
    db.s.execute(&format!("ATTACH DATABASE '{}' AS aux", path_text(&aux)))
        .await
        .unwrap();
    let (ctx, plan) = db
        .plan_on("aux", "items", &[add_index("items_code", &["code"], true)])
        .await;
    assert!(!plan.rebuild);
    assert!(plan.statements[0].contains("\"aux\".\"items_code\""), "{plan:?}");
    assert_applied(&db.s.apply_ddl(&ctx, &plan).await);
    let (ctx, plan) = db.plan_on("aux", "items", &[retype("qty", "TEXT")]).await;
    assert!(plan.rebuild);
    assert_applied(&db.s.apply_ddl(&ctx, &plan).await);
    let c = Connection::open(&aux).unwrap();
    assert_eq!(
        dump(&c, "SELECT name FROM sqlite_schema WHERE type = 'index' ORDER BY name"),
        vec![vec!["t:items_code"]]
    );
    assert_eq!(
        dump(&c, "SELECT id, code, qty FROM items ORDER BY id"),
        vec![vec!["i:1", "t:a", "t:1"], vec!["i:2", "t:b", "t:2"]]
    );
    // Nothing leaked into main.
    assert_eq!(db.rows("SELECT name FROM sqlite_schema"), vec![vec!["t:t"]]);
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().replace('\'', "''")
}

// ---------------------------------------------------------------------------------------
// Guards
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn table_changed_between_read_and_commit_is_refused() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         INSERT INTO t VALUES (1, 'a');")
    .await;
    // Another connection changes the schema (the cookie moves) after the context was read.
    for (direct, change) in [
        (true, "CREATE TABLE other (x)"),
        (false, "ALTER TABLE t ADD COLUMN extra INT"),
        (false, "DROP TABLE t; CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)"),
    ] {
        let ops = if direct {
            vec![add("w", "TEXT", true, ColumnDefault::None)]
        } else {
            vec![retype("v", "BLOB")]
        };
        let (ctx, plan) = db.plan("t", &ops).await;
        db.raw.execute_batch(change).unwrap();
        let before = db.snapshot(&["t"]);
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, STRUCTURE_CHANGED), "{change}");
        assert_eq!(db.snapshot(&["t"]), before, "{change}");
    }
    // The table gone.
    let (ctx, plan) = db.plan("t", &[retype("v", "INTEGER")]).await;
    db.raw.execute_batch("DROP TABLE t").unwrap();
    let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
    assert_eq!(e.message, STRUCTURE_CHANGED);
}

/// #790: a file replaced at the session's path (the session still holds the old one) is
/// not the database the plan was written for.
#[tokio::test]
async fn file_replaced_at_the_path_is_refused() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    let other = db.path.with_file_name("other.db");
    {
        let c = Connection::open(&other).unwrap();
        c.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);")
            .unwrap();
    }
    // A rename opens no file: the locks of the session's connection stay.
    std::fs::rename(&other, &db.path).unwrap();
    let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, STRUCTURE_CHANGED));
}

#[tokio::test]
async fn open_user_transaction_is_never_joined() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    db.s.execute("BEGIN").await.unwrap();
    let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, DDL_TX_OPEN));
    db.s.execute("ROLLBACK").await.unwrap();
    assert_applied(&db.s.apply_ddl(&ctx, &plan).await);
}

#[tokio::test]
async fn writer_holding_the_database_ends_the_commit_at_the_bound() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    let writer = Connection::open(&db.path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE; INSERT INTO t VALUES (1, 'w');").unwrap();
    let start = Instant::now();
    let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(LOCK_SECS + 3), "{:?}", start.elapsed());
    assert!(!o.applied && o.failed_index.is_none(), "{o:?}");
    assert!(o.error.unwrap().message.contains("Another connection"));
    writer.execute_batch("ROLLBACK").unwrap();
    assert_eq!(db.session_pragma("busy_timeout").await, "Int(5000)");
    assert_applied(&db.s.apply_ddl(&ctx, &plan).await);
}

/// #790, the review of #925: the file replaced at the path WHILE the commit waits for
/// another connection's write lock (an editor's atomic save) is seen under the lock.
#[tokio::test]
async fn file_replaced_while_waiting_for_the_lock_is_refused() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    let other = db.path.with_file_name("other.db");
    {
        let c = Connection::open(&other).unwrap();
        c.execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);")
            .unwrap();
    }
    let writer = Connection::open(&db.path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let path = db.path.clone();
    let saver = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        // A rename opens no file: no SQLite lock is dropped.
        std::fs::rename(&other, &path).unwrap();
        writer.execute_batch("ROLLBACK").unwrap();
    });
    let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
    saver.join().unwrap();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, STRUCTURE_CHANGED));
}

/// The last guard: a plan holds only statements of the generator's kinds, one each.
#[tokio::test]
async fn statements_outside_the_plan_shapes_are_refused_before_anything_runs() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         CREATE TABLE keep (x);
         CREATE INDEX keep_x ON keep (x);
         CREATE TRIGGER keep_tr AFTER INSERT ON keep BEGIN SELECT 1; END;
         CREATE VIEW keep_v AS SELECT x FROM keep;")
    .await;
    let (ctx, good) = db.plan("t", &[retype("v", "BLOB")]).await;
    let before = db.snapshot(&["t"]);
    for sql in [
        "PRAGMA foreign_keys = OFF",
        "COMMIT",
        "ATTACH DATABASE ':memory:' AS x",
        "VACUUM",
        "  savepoint s",
    ] {
        let mut plan = good.clone();
        plan.statements.insert(0, sql.into());
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
        assert_eq!(db.snapshot(&["t"]), before, "{sql}");
    }
    // Statements of the right kind on another table, or of a rebuild in a direct plan.
    let (direct_ctx, direct) = db.plan("t", &[add_index("t_v", &["v"], false)]).await;
    assert!(!direct.rebuild);
    let refused = [
        (true, r#"DROP TABLE "main"."keep""#),
        (true, r#"ALTER TABLE "main"."keep" RENAME TO "gone""#),
        (true, r#"INSERT OR ABORT INTO "main"."keep" (x) SELECT 1"#),
        (true, r#"DELETE FROM "main"."keep""#),
        (false, r#"DROP TABLE "main"."t""#),
        (false, r#"DROP VIEW "main"."v""#),
        (false, r#"CREATE TABLE "main"."t__tablemax_new" (x)"#),
        // #560 gate 7: every statement names this table, even of an allowed kind.
        (false, r#"DROP INDEX "main"."keep_x""#),
        (true, r#"DROP INDEX "main"."keep_x""#),
        (false, r#"CREATE INDEX "main"."i2" ON "keep" ("x")"#),
        (false, r#"CREATE UNIQUE INDEX "main"."i2" ON "keep" ("x")"#),
        (true, r#"DROP TRIGGER "main"."keep_tr""#),
        (true, r#"DROP VIEW "main"."keep_v""#),
        (true, r#"CREATE TRIGGER "main"."x" AFTER INSERT ON keep BEGIN DELETE FROM keep; END"#),
        (true, r#"CREATE VIEW "main"."x" AS SELECT * FROM keep"#),
        (true, r#"DELETE FROM "main"."sqlite_sequence" WHERE name = 'keep'"#),
        (true, r#"INSERT INTO "main"."sqlite_sequence" (name, seq) SELECT 'keep', 0"#),
        (true, r#"CREATE TABLE "main"."keep__tablemax_new" (x)"#),
        (true, r#"ALTER TABLE "main"."t__tablemax_new" RENAME TO "keep""#),
        (true, r#"INSERT OR ABORT INTO "main"."t__tablemax_new" ("v") SELECT "x" FROM "main"."keep""#),
    ];
    for (rebuild, sql) in refused {
        let (ctx, mut plan) = if rebuild {
            (ctx.clone(), good.clone())
        } else {
            (direct_ctx.clone(), direct.clone())
        };
        plan.statements.insert(0, sql.into());
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
        assert!(e.message.starts_with("statement 0: "), "{sql}: {}", e.message);
        assert_eq!(db.snapshot(&["t"]), before, "{sql}");
    }
    assert_eq!(db.rows("SELECT name FROM sqlite_schema WHERE name = 'keep'").len(), 1);
    assert_eq!(
        db.rows("SELECT name FROM sqlite_schema WHERE name IN ('keep_x', 'keep_tr', 'keep_v')").len(),
        3
    );
    // A second statement in one text never runs (and the first is rolled back).
    let mut plan = good.clone();
    plan.statements = vec![r#"CREATE INDEX "main"."i" ON "t" ("v"); DROP TABLE keep"#.into()];
    let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
    assert!(!o.applied && o.failed_index == Some(0), "{o:?}");
    assert_eq!(db.snapshot(&["t"]), before);
    // Not transactional, or nothing: refused.
    let mut plan = good.clone();
    plan.transactional = false;
    assert_eq!(db.s.apply_ddl(&ctx, &plan).await.unwrap_err().kind, ErrorKind::Invalid);
    let mut plan = good;
    plan.statements.clear();
    assert_eq!(db.s.apply_ddl(&ctx, &plan).await.unwrap_err().kind, ErrorKind::Invalid);
}

/// Task 11's truncate and drop reach `apply_ddl` as their exact plans.
#[tokio::test]
async fn table_actions_run_as_planned() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT);
         CREATE TABLE other (x);
         INSERT INTO t (v) VALUES ('a'), ('b');
         INSERT INTO other VALUES (1);")
    .await;
    let truncate = TableAction::Truncate {
        cascade: false,
        restart_identity: true,
    };
    let ctx = db.s.ddl_context(&obj("t")).await.unwrap();
    let plan = plan_table_action(&ctx, &truncate).unwrap();
    assert_applied(&db.s.apply_ddl(&ctx, &plan).await);
    assert_eq!(db.rows("SELECT count(*) FROM t"), vec![vec!["i:0"]]);
    assert!(dump(&db.raw, "SELECT 1 FROM sqlite_sequence WHERE name = 't'").is_empty());
    // A drop plan edited to name another table is refused, nothing dropped.
    let ctx = db.s.ddl_context(&obj("t")).await.unwrap();
    let mut plan = plan_table_action(&ctx, &TableAction::Drop { cascade: false }).unwrap();
    let real = plan.clone();
    plan.statements = vec![r#"DROP TABLE "main"."other""#.into()];
    assert_eq!(db.s.apply_ddl(&ctx, &plan).await.unwrap_err().kind, ErrorKind::Invalid);
    assert_eq!(db.rows("SELECT count(*) FROM other"), vec![vec!["i:1"]]);
    assert_applied(&db.s.apply_ddl(&ctx, &real).await);
    assert!(dump(&db.raw, "SELECT 1 FROM sqlite_schema WHERE name = 't'").is_empty());
}

#[tokio::test]
async fn writable_schema_is_refused() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    db.s.execute("PRAGMA writable_schema = ON").await.unwrap();
    let before = db.snapshot(&["t"]);
    assert_eq!(db.s.apply_ddl(&ctx, &plan).await.unwrap_err().kind, ErrorKind::Invalid);
    assert_eq!(db.snapshot(&["t"]), before);
}

#[tokio::test]
async fn cancel_interrupts_a_long_rebuild() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT, w TEXT);
         CREATE INDEX t_w ON t (w);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200000)
         INSERT INTO t SELECT i, printf('%08d', i), hex(randomblob(16)) FROM n;")
    .await;
    db.s.execute("PRAGMA foreign_keys = ON").await.unwrap();
    let before = db.rows(
        "SELECT (SELECT count(*) FROM t), (SELECT sum(id) FROM t), \
         (SELECT group_concat(sql, ';') FROM sqlite_schema)",
    );
    let (ctx, plan) = db.plan("t", &[retype("v", "INTEGER")]).await;
    assert!(plan.rebuild);
    let s = db.s.clone();
    let task = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
    let canceller = db.s.canceller();
    while !task.is_finished() {
        canceller.cancel().await.unwrap();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let e = task.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
    assert_eq!(
        db.rows(
            "SELECT (SELECT count(*) FROM t), (SELECT sum(id) FROM t), \
             (SELECT group_concat(sql, ';') FROM sqlite_schema)",
        ),
        before
    );
    assert_eq!(db.session_pragma("foreign_keys").await, "Int(1)");
    assert_eq!(db.session_pragma("busy_timeout").await, "Int(5000)");
}

#[tokio::test]
async fn views_are_refused() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
         CREATE VIEW tv AS SELECT * FROM t;")
    .await;
    let ctx = db.s.ddl_context(&obj("tv")).await.unwrap();
    let e = ddl::plan(&ctx, &[retype("v", "BLOB")]).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    // A plan for a view's context is refused by the executor too.
    let (_, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    assert_eq!(db.s.apply_ddl(&ctx, &plan).await.unwrap_err().kind, ErrorKind::Invalid);
}

#[tokio::test]
async fn context_reads_dependents_references_and_counter() {
    let db = db("CREATE TABLE p (id INTEGER PRIMARY KEY AUTOINCREMENT, a INT UNIQUE);
         CREATE TABLE c1 (x INT REFERENCES p (a), y INT REFERENCES p);
         CREATE INDEX p_a ON p (a);
         CREATE VIEW pv AS SELECT * FROM p;
         CREATE TRIGGER other AFTER INSERT ON c1 BEGIN SELECT 1; END;
         INSERT INTO p (a) VALUES (1), (2);")
    .await;
    let ctx = db.s.ddl_context(&obj("p")).await.unwrap();
    let ddl::DialectContext::Sqlite(lite) = &ctx.dialect else {
        panic!("{ctx:?}")
    };
    assert_eq!(lite.schema, "main");
    assert_eq!(lite.table_type, "table");
    assert_eq!(lite.autoincrement_seq, Some(2));
    assert!(lite.create_sql.starts_with("CREATE TABLE p"));
    let deps: Vec<(&str, Option<&str>)> = lite
        .dependents
        .iter()
        .map(|d| (d.name.as_str(), d.sql.as_deref().map(|_| "sql")))
        .collect();
    assert_eq!(
        deps,
        vec![
            ("sqlite_autoindex_p_1", None),
            ("p_a", Some("sql")),
            ("pv", Some("sql")),
            ("other", Some("sql")),
        ]
    );
    let refs: Vec<(&str, Vec<String>)> = lite
        .referenced_by
        .iter()
        .map(|r| (r.table.as_str(), r.columns.clone()))
        .collect();
    assert_eq!(refs, vec![("c1", vec![]), ("c1", vec!["a".to_string()])]);
    assert!(lite.names.iter().any(|n| n == "sqlite_sequence"));
    assert!(ctx.info.identity.is_some());
}

#[tokio::test]
async fn structure_editing_stays_off_until_activated() {
    assert!(!structure_editing_ready(DriverKind::Sqlite));
    assert!(!capabilities(DriverKind::Sqlite).structure_editing);
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);").await;
    let (ctx, plan) = db.plan("t", &[retype("v", "BLOB")]).await;
    let before = db.snapshot(&["t"]);
    let app = connect_sqlite(&db.path).await.unwrap();
    let off = ddl::not_available().message;
    assert_eq!(app.ddl_context(&obj("t")).await.unwrap_err().message, off);
    assert_eq!(app.apply_ddl(&ctx, &plan).await.unwrap_err().message, off);
    assert_eq!(db.snapshot(&["t"]), before);
    app.close().await.unwrap();
}

/// Issue #560, gate 5: SQLite's own tables are refused by the structure context itself
/// (so by every preview and commit, table actions included), whatever their case.
#[tokio::test]
async fn sqlite_internal_tables_have_no_structure_context() {
    let db = db("CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, v INT);
         INSERT INTO t (v) VALUES (1);
         CREATE INDEX t_v ON t (v);
         ANALYZE;")
    .await;
    for name in ["sqlite_sequence", "sqlite_stat1", "SQLITE_schema", "sqlite_master"] {
        let e = db.s.ddl_context(&obj(name)).await.unwrap_err();
        assert_eq!(e.kind, tablemax_lib::error::ErrorKind::Invalid, "{name}");
        assert!(e.message.contains("internal table of SQLite"), "{name}: {}", e.message);
    }
    db.s.ddl_context(&obj("t")).await.expect("a user table has one");
}
