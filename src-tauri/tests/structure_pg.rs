//! PostgreSQL structure editing end to end (plan 2026-12-08-tablemax-structure-editing-01,
//! Task 8): `Session::ddl_context`, `ddl::plan` and `Session::apply_ddl`, the path
//! `SessionManager::structure_apply` takes, against the real server.
//!
//! PostgreSQL structure editing is not switched on yet (`structure_editing_ready` stays
//! false until its own pull request, with the interface): these tests open their editing
//! sessions with `connect_postgres_editing_structure`, the test-only constructor, and
//! `structure_editing_stays_off_until_activated` checks that every other session refuses.
//!
//! Each test creates its own schema `t_<random>` and drops it at the end, even when an
//! assertion fails. Own binary: it shortens the process-wide lock wait bound to
//! [`LOCK_SECS`].

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::cancel::StatementCancel;
use tablemax_lib::driver::ddl::{
    self, AlterOp, ColumnDefault, ColumnPatch, DdlContext, DdlNote, DdlPlan, LockWaits, NewColumn,
    NewIndex, RewriteReason, STRUCTURE_CHANGED, StructureOutcome, set_ddl_lock_timeout_secs,
};
use tablemax_lib::driver::meta::{IndexOwner, IndexOwnerKind, TableInfo};
use tablemax_lib::driver::postgres::{connect_postgres, connect_postgres_editing_structure};
use tablemax_lib::driver::sql::qualified;
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, ObjectRef, Session, capabilities, structure_editing_ready,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::value::CellValue;

/// The lock wait bound of every structure commit of this binary.
const LOCK_SECS: u64 = 3;
/// Upper bound of any wait in these tests.
const WAIT: Duration = Duration::from_secs(20);

// ---------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------

/// Runs `sqls` on a fresh connection when dropped (its own runtime): the test's schema and
/// roles go away even after a failed assertion.
struct Cleanup {
    params: ConnectParams,
    sqls: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let (params, sqls) = (self.params.clone(), self.sqls.clone());
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_postgres(&params).await {
                    for sql in &sqls {
                        let _ = s.execute(sql).await;
                    }
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

struct Db {
    params: ConnectParams,
    /// Setup and "another session": plain DDL, concurrent writers.
    raw: Arc<dyn Session>,
    /// The editing session (`ddl_context` and `apply_ddl`).
    s: Arc<dyn Session>,
    schema: String,
    cleanup: Cleanup,
}

async fn db(url: &str) -> Db {
    set_ddl_lock_timeout_secs(LOCK_SECS);
    let params = params_from_url(url, DriverKind::Postgres);
    let raw = connect_postgres(&params).await.unwrap();
    let s = connect_postgres_editing_structure(&params).await.unwrap();
    let schema = unique_schema();
    raw.execute(&format!("CREATE SCHEMA \"{schema}\""))
        .await
        .unwrap();
    Db {
        cleanup: Cleanup {
            params: params.clone(),
            sqls: vec![format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE")],
        },
        params,
        raw,
        s,
        schema,
    }
}

impl Db {
    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.schema.clone()),
            name: name.into(),
        }
    }

    fn q(&self, name: &str) -> String {
        qualified(Dialect::Postgres, &self.obj(name))
    }

    async fn exec(&self, sql: &str) {
        self.raw
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }

    /// A new editing session (for tests that lose or share one).
    async fn editing_session(&self) -> Arc<dyn Session> {
        connect_postgres_editing_structure(&self.params)
            .await
            .unwrap()
    }

    /// The context and plan of `ops` on `table`, read on `s`: what the manager does for a
    /// preview and again for a commit.
    async fn plan_on(
        &self,
        s: &dyn Session,
        table: &str,
        ops: &[AlterOp],
    ) -> AppResult<(DdlContext, DdlPlan)> {
        let ctx = s.ddl_context(&self.obj(table)).await?;
        let plan = ddl::plan(&ctx, ops)?;
        Ok((ctx, plan))
    }

    async fn plan(&self, table: &str, ops: &[AlterOp]) -> (DdlContext, DdlPlan) {
        self.plan_on(&*self.s, table, ops)
            .await
            .unwrap_or_else(|e| panic!("plan: {e:?}"))
    }

    /// Plan and commit on the editing session.
    async fn commit(&self, table: &str, ops: &[AlterOp]) -> AppResult<StructureOutcome> {
        let (ctx, plan) = self.plan(table, ops).await;
        self.s.apply_ddl(&ctx, &plan).await
    }

    /// The table as the catalog holds it, and its rows: equal before and after a commit
    /// that changed nothing (the storage file too, so a rewrite rolled back shows).
    async fn snapshot(&self, table: &str) -> String {
        let reg = format!("'{}'::regclass", self.q(table).replace('\'', "''"));
        let catalog = format!(
            "SELECT c.relname::text, c.relfilenode::text, c.relkind::text, \
             coalesce(obj_description(c.oid, 'pg_class'), '-'), \
             coalesce((SELECT string_agg(format('%s %s %s %s %s %s %s', a.attnum, a.attname, \
               format_type(a.atttypid, a.atttypmod), a.attnotnull, a.attisdropped, \
               pg_get_expr(d.adbin, d.adrelid), col_description(a.attrelid, a.attnum)), \
               chr(10) ORDER BY a.attnum) \
               FROM pg_attribute a LEFT JOIN pg_attrdef d \
                 ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
               WHERE a.attrelid = c.oid AND a.attnum > 0), '-'), \
             coalesce((SELECT string_agg(pg_get_indexdef(i.indexrelid) || ' ' || i.indisvalid, \
               chr(10) ORDER BY pg_get_indexdef(i.indexrelid)) \
               FROM pg_index i WHERE i.indrelid = c.oid), '-'), \
             coalesce((SELECT string_agg(o.conname || ' ' || pg_get_constraintdef(o.oid), \
               chr(10) ORDER BY o.conname) \
               FROM pg_constraint o WHERE o.conrelid = c.oid), '-') \
             FROM pg_class c WHERE c.oid = {reg}"
        );
        let rows = format!(
            "SELECT md5(coalesce(string_agg(x::text, ',' ORDER BY x::text), '')) FROM {} x",
            self.q(table)
        );
        format!(
            "{}\n{}",
            rows_of(&*self.raw, &catalog).await,
            rows_of(&*self.raw, &rows).await
        )
    }

    /// Whether `table` exists in the test schema.
    async fn exists(&self, table: &str) -> bool {
        let sql = format!(
            "SELECT (to_regclass('{}') IS NOT NULL)::text",
            self.q(table).replace('\'', "''")
        );
        text(&*self.raw, &sql).await == "true"
    }

    /// The backend of `s`.
    async fn pid(s: &dyn Session) -> String {
        text(s, "SELECT pg_backend_pid()::text").await
    }

    /// Waits until the backend `pid` waits for a lock.
    async fn until_waiting(&self, pid: &str) {
        let sql =
            format!("SELECT (count(*) > 0)::text FROM pg_locks WHERE pid = {pid} AND NOT granted");
        let started = Instant::now();
        while text(&*self.raw, &sql).await != "true" {
            assert!(
                started.elapsed() < WAIT,
                "backend {pid} never waited for a lock"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn rows_of(s: &dyn Session, sql: &str) -> String {
    let out = s
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    format!("{:?}", out.result.map(|r| r.rows))
}

/// The first cell of `sql` (written `::text`), `NULL` for a SQL null.
async fn text(s: &dyn Session, sql: &str) -> String {
    let out = s
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    match out.result.expect("rows").rows[0][0].clone() {
        CellValue::Text(t) => t,
        CellValue::Null => "NULL".into(),
        other => panic!("{sql}: {other:?}"),
    }
}

/// The session is outside any transaction, with none of a commit's settings left.
async fn assert_clean(s: &dyn Session, what: &str) {
    assert_eq!(
        text(s, "SELECT (now() = statement_timestamp())::text").await,
        "true",
        "{what}: a transaction is still open"
    );
    assert_eq!(text(s, "SHOW lock_timeout").await, "0", "{what}");
    assert_eq!(text(s, "SHOW statement_timeout").await, "0", "{what}");
    assert_eq!(
        text(s, "SHOW idle_in_transaction_session_timeout").await,
        "0",
        "{what}"
    );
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

/// A type change and a comment on one column: one change (a column takes one at most).
fn retype_with_comment(name: &str, type_name: &str, text: &str) -> AlterOp {
    alter(
        name,
        ColumnPatch {
            type_name: Some(type_name.into()),
            comment: Some(text.into()),
            ..ColumnPatch::default()
        },
    )
}

fn comment(name: &str, text: &str) -> AlterOp {
    alter(
        name,
        ColumnPatch {
            comment: Some(text.into()),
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

fn rename_table(name: &str) -> AlterOp {
    AlterOp::RenameTable { name: name.into() }
}

fn expr(e: &str) -> ColumnDefault {
    ColumnDefault::Expression(e.into())
}

/// The statements that take weaker locks before the strongest one (spec order: comment,
/// index, then rename): what could deadlock with a writer without the lock taken first.
fn upgrading_ops() -> Vec<AlterOp> {
    vec![
        comment("v", "value"),
        add_index("t_v_idx", &["v"], false),
        rename_table("t2"),
    ]
}

fn applied(o: &StructureOutcome) -> bool {
    o.applied && o.failed_index.is_none() && o.error.is_none() && o.committed == 0
}

// ---------------------------------------------------------------------------------------
// The commit applies what the plan says
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn add_rename_retype_and_drop_columns() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id serial PRIMARY KEY, name varchar(10) NOT NULL DEFAULT 'x', \
             price numeric(12,2) DEFAULT 0, note text)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} (name, price, note) VALUES ('a', 1.5, 'n')",
            db.q("t")
        ))
        .await;
        let ops = [
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "qty".into(),
                    type_name: "integer".into(),
                    nullable: false,
                    default: expr("0"),
                    comment: Some("units".into()),
                },
            },
            alter(
                "name",
                ColumnPatch {
                    name: Some("title".into()),
                    nullable: Some(true),
                    default: Some(ColumnDefault::None),
                    ..ColumnPatch::default()
                },
            ),
            retype("price", "numeric(14,2)"),
            drop_column("note"),
            add_index("t_title_idx", &["title"], false),
        ];
        let o = db.commit("t", &ops).await.unwrap();
        assert!(applied(&o), "{o:?}");
        assert_clean(&*db.s, "after the commit").await;
        let info = db.raw.table_info(&db.obj("t")).await.unwrap();
        let names: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "title", "price", "qty"]);
        let (title, price, qty) = (&info.columns[1], &info.columns[2], &info.columns[3]);
        assert_eq!(
            (title.type_name.as_str(), title.nullable, &title.default),
            ("character varying(10)", true, &None)
        );
        assert_eq!(price.type_name, "numeric(14,2)");
        assert!(price.default.is_some(), "the default follows the new type");
        assert_eq!(
            (qty.type_name.as_str(), qty.nullable, qty.default.as_deref()),
            ("integer", false, Some("0"))
        );
        assert_eq!(qty.comment.as_deref(), Some("units"));
        assert!(info.indexes.iter().any(|i| i.name == "t_title_idx"));
        assert_eq!(
            text(
                &*db.raw,
                &format!(
                    "SELECT format('%s %s %s', title, price, qty) FROM {}",
                    db.q("t")
                )
            )
            .await,
            "a 1.50 0"
        );
    }
}

/// A type and a default reach the server as typed: a `;` or `--` inside a literal stays
/// text, spacing stays as typed.
#[tokio::test]
async fn typed_fragments_reach_the_server_as_written() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!("CREATE TABLE {} (id int PRIMARY KEY)", db.q("t")))
            .await;
        let ops = [add(
            "memo",
            "character   varying(40)",
            true,
            expr("'it''s ; -- not a comment /* nor this */'"),
        )];
        let (_, plan) = db.plan("t", &ops).await;
        assert_eq!(plan.statements.len(), 1);
        assert!(
            plan.statements[0].ends_with("DEFAULT 'it''s ; -- not a comment /* nor this */'"),
            "{:?}",
            plan.statements
        );
        let o = db.commit("t", &ops).await.unwrap();
        assert!(applied(&o), "{o:?}");
        db.exec(&format!("INSERT INTO {} (id) VALUES (1)", db.q("t")))
            .await;
        assert_eq!(
            text(&*db.raw, &format!("SELECT memo FROM {}", db.q("t"))).await,
            "it's ; -- not a comment /* nor this */"
        );
        assert_eq!(
            text(
                &*db.raw,
                &format!(
                    "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
                     WHERE attrelid = '{}'::regclass AND attname = 'memo'",
                    db.q("t")
                )
            )
            .await,
            "character varying(40)"
        );
    }
}

#[tokio::test]
async fn indexes_add_drop_and_unique_constraint() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, a text, b text, CONSTRAINT t_a_key UNIQUE (a))",
            db.q("t")
        ))
        .await;
        db.exec(&format!("CREATE INDEX t_b_idx ON {} (b)", db.q("t")))
            .await;
        let ops = [
            drop_index("t_a_key"),
            drop_index("t_b_idx"),
            add_index("t_a_b_key", &["a", "b"], true),
        ];
        let o = db.commit("t", &ops).await.unwrap();
        assert!(applied(&o), "{o:?}");
        let info = db.raw.table_info(&db.obj("t")).await.unwrap();
        let names: Vec<&str> = info.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["t_pkey", "t_a_b_key"]);
        assert!(info.indexes[1].unique);
    }
}

fn drop_index(name: &str) -> AlterOp {
    AlterOp::DropIndex { name: name.into() }
}

/// Issue #639: the table info says what needs an index, where the server refuses `DROP
/// INDEX` (what it says is checked here, not assumed), and the editor follows it:
/// - the index of a UNIQUE or EXCLUDE constraint of the table is dropped as
///   `ALTER TABLE … DROP CONSTRAINT` (with a note), never `CASCADE`;
/// - refused before any SQL: a primary key; a unique index or UNIQUE constraint a foreign
///   key references (the server refuses `DROP CONSTRAINT` too); on a partition, the copy of
///   the partitioned table's primary key or index;
/// - a foreign key declared by a partitioned table is named once, as declared (not one of
///   its per-partition clones), the same on every read;
/// - a plan read before the index became a constraint's does not run.
#[tokio::test]
async fn index_owner_is_what_drop_index_refuses() {
    use IndexOwnerKind as K;
    for url in pg_urls() {
        let db = db(&url).await;
        let (t, p) = (db.q("t"), db.q("p"));
        for sql in [
            format!(
                "CREATE TABLE {t} (id int PRIMARY KEY, a int, b int, c int, d int, e int, \
                 r int4range, CONSTRAINT t_a_key UNIQUE (a), CONSTRAINT t_e_key UNIQUE (e), \
                 CONSTRAINT t_r_excl EXCLUDE USING gist (r WITH &&))"
            ),
            format!("CREATE UNIQUE INDEX t_b_uidx ON {t} (b)"),
            format!("CREATE UNIQUE INDEX t_c_uidx ON {t} (c)"),
            format!("CREATE UNIQUE INDEX t_d_uidx ON {t} (d)"),
            format!(
                "CREATE TABLE {} (id int, b int, e int, CONSTRAINT child_b_fkey FOREIGN KEY (b) \
                 REFERENCES {t} (b), CONSTRAINT child_e_fkey FOREIGN KEY (e) REFERENCES {t} (e))",
                db.q("child")
            ),
            // A partitioned referencing table: one FK row on it, one clone per partition.
            format!(
                "CREATE TABLE {} (k int, d int, CONSTRAINT cp_d_fkey FOREIGN KEY (d) \
                 REFERENCES {t} (d)) PARTITION BY RANGE (k)",
                db.q("cp")
            ),
            format!(
                "CREATE TABLE {} PARTITION OF {} FOR VALUES FROM (0) TO (10)",
                db.q("cp_a"),
                db.q("cp")
            ),
            format!(
                "CREATE TABLE {} PARTITION OF {} FOR VALUES FROM (10) TO (20)",
                db.q("cp_0"),
                db.q("cp")
            ),
            format!(
                "CREATE TABLE {p} (id int, k int, v int, PRIMARY KEY (id, k)) PARTITION BY RANGE (k)"
            ),
            format!(
                "CREATE TABLE {} PARTITION OF {p} FOR VALUES FROM (0) TO (10)",
                db.q("p1")
            ),
            format!("CREATE INDEX p_v_idx ON {p} (v)"),
        ] {
            db.exec(&sql).await;
        }
        let owner = |kind, name: &str, table: Option<&str>| {
            Some(IndexOwner {
                kind,
                name: name.into(),
                table: table.map(|t| db.obj(t)),
            })
        };
        let owners = |info: TableInfo| {
            let mut out: Vec<(String, Option<IndexOwner>)> =
                info.indexes.into_iter().map(|i| (i.name, i.owner)).collect();
            out.sort_by(|a, b| a.0.cmp(&b.0));
            out
        };
        let info = |table: &'static str| {
            let db = &db;
            async move { db.raw.table_info(&db.obj(table)).await.unwrap() }
        };
        let t_owners = [
            ("t_a_key".into(), owner(K::Unique, "t_a_key", None)),
            (
                "t_b_uidx".into(),
                owner(K::ForeignKey, "child_b_fkey", Some("child")),
            ),
            ("t_c_uidx".into(), None),
            ("t_d_uidx".into(), owner(K::ForeignKey, "cp_d_fkey", Some("cp"))),
            (
                "t_e_key".into(),
                owner(K::ForeignKey, "child_e_fkey", Some("child")),
            ),
            ("t_pkey".into(), owner(K::PrimaryKey, "t_pkey", None)),
            ("t_r_excl".into(), owner(K::Exclusion, "t_r_excl", None)),
        ];
        // The same on every read, the structure context included (no spurious change).
        for _ in 0..3 {
            assert_eq!(owners(info("t").await), t_owners);
        }
        let first = db.s.ddl_context(&db.obj("t")).await.unwrap();
        for _ in 0..3 {
            assert_eq!(db.s.ddl_context(&db.obj("t")).await.unwrap(), first);
        }
        assert_eq!(
            owners(info("p").await),
            [
                ("p_pkey".into(), owner(K::PrimaryKey, "p_pkey", None)),
                ("p_v_idx".into(), None),
            ]
        );
        assert_eq!(
            owners(info("p1").await),
            [
                ("p1_pkey".into(), owner(K::ParentIndex, "p_pkey", Some("p"))),
                ("p1_v_idx".into(), owner(K::ParentIndex, "p_v_idx", Some("p"))),
            ]
        );

        // What the server says (names schema-qualified, SQLSTATE 2BP01).
        let sch = &db.schema;
        for (sql, says) in [
            ("DROP INDEX {t_pkey}", format!("constraint t_pkey on table {sch}.t requires it")),
            ("DROP INDEX {t_a_key}", format!("constraint t_a_key on table {sch}.t requires it")),
            ("DROP INDEX {t_r_excl}", format!("constraint t_r_excl on table {sch}.t requires it")),
            ("DROP INDEX {t_b_uidx}", "other objects depend on it".to_string()),
            ("DROP INDEX {t_d_uidx}", "other objects depend on it".to_string()),
            ("ALTER TABLE {t} DROP CONSTRAINT t_e_key", "other objects depend on it".to_string()),
            ("DROP INDEX {p_pkey}", format!("constraint p_pkey on table {sch}.p requires it")),
            ("DROP INDEX {p1_pkey}", format!("index {sch}.p_pkey requires it")),
            ("DROP INDEX {p1_v_idx}", format!("index {sch}.p_v_idx requires it")),
        ] {
            let mut sql = sql.replace("{t}", &t);
            for name in ["t_pkey", "t_a_key", "t_r_excl", "t_b_uidx", "t_d_uidx", "p_pkey", "p1_pkey", "p1_v_idx"] {
                sql = sql.replace(&format!("{{{name}}}"), &db.q(name));
            }
            let e = db.raw.execute(&sql).await.unwrap_err();
            assert!(e.message.contains(&says), "{sql}: {e:?}");
            assert_eq!(e.sqlstate.as_deref(), Some("2BP01"), "{sql}: {e:?}");
        }

        // The editor refuses these before writing any SQL, a valid change beside them or not.
        let before = db.snapshot("t").await;
        for (table, index, names) in [
            ("t", "t_pkey", "the primary key index cannot be dropped".to_string()),
            ("t", "t_b_uidx", "foreign key \"child_b_fkey\" of table \"child\"".into()),
            ("t", "t_e_key", "foreign key \"child_e_fkey\" of table \"child\"".into()),
            ("t", "t_d_uidx", "foreign key \"cp_d_fkey\" of table \"cp\"".into()),
            ("p1", "p1_pkey", "the primary key index cannot be dropped".into()),
            ("p1", "p1_v_idx", "index \"p_v_idx\" of the partitioned table \"p\"".into()),
        ] {
            let ops = [comment("id", "x"), drop_index(index)];
            let e = db.plan_on(&*db.s, table, &ops).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{index}: {e:?}");
            assert!(
                e.message.starts_with("change 1: ") && e.message.contains(&names),
                "{index}: {e:?}"
            );
        }
        assert_eq!(db.snapshot("t").await, before);

        // A plan read before another session made the index a constraint's (a stale
        // context): `apply_ddl` reads the context again under the lock, sees it changed,
        // and nothing runs.
        let (stale_ctx, stale_plan) = db
            .plan("t", &[comment("id", "x"), drop_index("t_c_uidx")])
            .await;
        assert_eq!(stale_plan.statements[0], format!("DROP INDEX {}", db.q("t_c_uidx")));
        db.exec(&format!(
            "ALTER TABLE {t} ADD CONSTRAINT t_c_key UNIQUE USING INDEX t_c_uidx"
        ))
        .await;
        let before = db.snapshot("t").await;
        let e = db.s.apply_ddl(&stale_ctx, &stale_plan).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, STRUCTURE_CHANGED));
        assert_eq!(db.snapshot("t").await, before);

        // The indexes of UNIQUE and EXCLUDE constraints are dropped with their constraint
        // (the server renamed `t_c_uidx` to the constraint's name).
        let ops = [drop_index("t_a_key"), drop_index("t_r_excl"), drop_index("t_c_key")];
        let (_, plan) = db.plan("t", &ops).await;
        assert_eq!(
            plan.statements,
            ["t_a_key", "t_c_key", "t_r_excl"]
                .map(|c| format!("ALTER TABLE {t} DROP CONSTRAINT \"{c}\""))
        );
        assert_eq!(plan.notes.len(), 3, "{:?}", plan.notes);
        assert!(matches!(
            &plan.notes[0],
            DdlNote::ConstraintDropped { constraint, exclusion: false, .. } if constraint == "t_a_key"
        ));
        let o = db.commit("t", &ops).await.unwrap();
        assert!(applied(&o), "{o:?}");
        let left: Vec<String> = owners(info("t").await).into_iter().map(|(n, _)| n).collect();
        assert_eq!(left, ["t_b_uidx", "t_d_uidx", "t_e_key", "t_pkey"]);

        // What nothing needs is dropped: a parent index (with its partitions' copies).
        let o = db.commit("p", &[drop_index("p_v_idx")]).await.unwrap();
        assert!(applied(&o), "{o:?}");
        assert_eq!(
            owners(info("p1").await),
            [("p1_pkey".into(), owner(K::ParentIndex, "p_pkey", Some("p")))]
        );
    }
}

#[tokio::test]
async fn rename_table_comes_last_and_reads_under_the_new_name() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        let o = db.commit("t", &upgrading_ops()).await.unwrap();
        assert!(applied(&o), "{o:?}");
        assert!(!db.exists("t").await);
        let info = db.raw.table_info(&db.obj("t2")).await.unwrap();
        assert_eq!(info.columns[1].comment.as_deref(), Some("value"));
        assert!(info.indexes.iter().any(|i| i.name == "t_v_idx"));
        let e = db.s.ddl_context(&db.obj("t")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }
}

// ---------------------------------------------------------------------------------------
// All or nothing
// ---------------------------------------------------------------------------------------

/// `varchar(10)` → `varchar(5)` without `USING`: the server's assignment cast refuses a
/// value that does not fit (a `USING` cast would cut it).
#[tokio::test]
async fn shrinking_varchar_fails_instead_of_truncating() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, s varchar(10))",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} VALUES (1, 'abcdefghij')",
            db.q("t")
        ))
        .await;
        let before = db.snapshot("t").await;
        let o = db.commit("t", &[retype("s", "varchar(5)")]).await.unwrap();
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.failed_index, Some(0));
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("too long"), "{}", e.message);
        assert_eq!(db.snapshot("t").await, before);
        assert_clean(&*db.s, "after a refused statement").await;
    }
}

/// The last statement fails: everything before it (a rewrite, a comment, an index) is
/// rolled back, the table byte for byte as before.
#[tokio::test]
async fn failure_rolls_back_every_statement() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int, dup int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} SELECT g, g, 7 FROM generate_series(1, 100) g",
            db.q("t")
        ))
        .await;
        let before = db.snapshot("t").await;
        let ops = [
            retype_with_comment("v", "bigint", "about to vanish"),
            add("extra", "text", true, expr("'x'")),
            add_index("t_v_idx", &["v"], false),
            add_index("t_dup_key", &["dup"], true),
        ];
        let (ctx, plan) = db.plan("t", &ops).await;
        let last = plan.statements.len() - 1;
        assert!(
            plan.statements[last].starts_with("CREATE UNIQUE INDEX"),
            "{:?}",
            plan.statements
        );
        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.failed_index, Some(last));
        let e = o.error.unwrap();
        assert!(
            e.message.contains("DETAIL: Key (dup)=(7) is duplicated"),
            "{}",
            e.message
        );
        assert_eq!(db.snapshot("t").await, before);
        assert_clean(&*db.s, "after the rollback").await;
    }
}

/// A server error can quote a value of any size (here the key of a unique index, in its
/// detail): the outcome carries a bounded text.
#[tokio::test]
async fn server_errors_are_bounded() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, a text)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} SELECT g, repeat('ab', 1000) FROM generate_series(1, 2) g",
            db.q("t")
        ))
        .await;
        let o = db
            .commit("t", &[add_index("t_a_key", &["a"], true)])
            .await
            .unwrap();
        assert!(!o.applied);
        let e = o.error.unwrap();
        assert!(e.message.contains("DETAIL: Key (a)=(abab"), "{}", e.message);
        assert!(e.message.contains('…'), "{}", e.message);
        assert!(e.message.chars().count() < 1_200, "{}", e.message.len());
    }
}

// ---------------------------------------------------------------------------------------
// The table and the session the plan was written for
// ---------------------------------------------------------------------------------------

/// A column dropped by another session between the preview and the commit: the commit's
/// own read refuses the change, with its index.
#[tokio::test]
async fn stale_change_is_refused_with_its_index() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, a int, b int)",
            db.q("t")
        ))
        .await;
        let ops = [comment("b", "kept"), retype("a", "bigint")];
        db.plan("t", &ops).await;
        db.exec(&format!("ALTER TABLE {} DROP COLUMN a", db.q("t")))
            .await;
        let e = db.plan_on(&*db.s, "t", &ops).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.starts_with("change 1: "), "{}", e.message);
    }
}

/// Between `ddl_context` and `apply_ddl` another session changes the table: the commit
/// reads it again under its lock and refuses, nothing of its plan applied.
#[tokio::test]
async fn table_changed_between_read_and_commit_is_refused() {
    for url in pg_urls() {
        let db = db(&url).await;
        let changes = [
            "CREATE INDEX t_other_idx ON {t} (v)",
            "ALTER TABLE {t} ADD COLUMN w int",
            "COMMENT ON COLUMN {t}.v IS 'theirs'",
            "ALTER TABLE {t} ALTER COLUMN v SET DEFAULT 3",
            "ALTER TABLE {t} ADD CONSTRAINT t_v_check CHECK (v > 0)",
        ];
        for (n, change) in changes.iter().enumerate() {
            let table = format!("t{n}");
            db.exec(&format!(
                "CREATE TABLE {} (id int PRIMARY KEY, v int)",
                db.q(&table)
            ))
            .await;
            let (ctx, plan) = db
                .plan(&table, &[add("mine", "int", true, ColumnDefault::None)])
                .await;
            db.exec(&change.replace("{t}", &db.q(&table))).await;
            let after_theirs = db.snapshot(&table).await;
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED),
                "{change}"
            );
            assert_eq!(db.snapshot(&table).await, after_theirs, "{change}");
            assert_clean(&*db.s, change).await;
        }
        // Dropped, or renamed away, meanwhile.
        for (n, change) in ["DROP TABLE {t}", "ALTER TABLE {t} RENAME TO gone"]
            .iter()
            .enumerate()
        {
            let table = format!("d{n}");
            db.exec(&format!(
                "CREATE TABLE {} (id int PRIMARY KEY, v int)",
                db.q(&table)
            ))
            .await;
            let (ctx, plan) = db
                .plan(&table, &[add("mine", "int", true, ColumnDefault::None)])
                .await;
            db.exec(&change.replace("{t}", &db.q(&table))).await;
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED),
                "{change}"
            );
            assert_clean(&*db.s, change).await;
        }
    }
}

/// The context holds texts the server deparsed under the session's settings: a context
/// read on one session never runs on a session that reads the table differently.
#[tokio::test]
async fn context_and_commit_must_share_the_session() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id serial PRIMARY KEY, path text DEFAULT 'C:\\temp')",
            db.q("t")
        ))
        .await;
        let ops = [comment("path", "where")];
        let (ctx, plan) = db.plan("t", &ops).await;
        let before = db.snapshot("t").await;
        for setting in [
            "SET standard_conforming_strings = off".to_string(),
            format!("SET search_path = \"{}\", public", db.schema),
        ] {
            let other = db.editing_session().await;
            other.execute(&setting).await.unwrap();
            let e = other.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED),
                "{setting}"
            );
            assert_eq!(db.snapshot("t").await, before, "{setting}");
            // Read and run on that session, the same changes apply.
            let (mine, plan_there) = db.plan_on(&*other, "t", &ops).await.unwrap();
            assert_ne!(mine, ctx, "{setting}: the deparsed texts differ");
            assert_eq!(plan_there, plan, "{setting}");
            let o = other.apply_ddl(&mine, &plan_there).await.unwrap();
            assert!(applied(&o), "{setting}: {o:?}");
            db.exec(&format!("COMMENT ON COLUMN {}.path IS NULL", db.q("t")))
                .await;
            other.close().await.unwrap();
        }
    }
}

/// A transaction the user left open on the session is never joined: refused untouched,
/// still open, nothing changed.
#[tokio::test]
async fn open_user_transaction_is_never_joined() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        let (ctx, plan) = db.plan("t", &[comment("v", "x")]).await;
        let before = db.snapshot("t").await;
        for (what, opened) in [
            ("open", vec!["BEGIN", "SELECT 1"]),
            ("failed", vec!["BEGIN", "SELECT 1 / 0"]),
        ] {
            for sql in opened {
                let _ = db.s.execute(sql).await;
            }
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{what}");
            assert!(
                e.message.contains("a transaction is open"),
                "{what}: {}",
                e.message
            );
            // Still the user's, still open (or still failed).
            if what == "open" {
                let probe = "SELECT (now() = statement_timestamp())::text";
                assert_eq!(text(&*db.s, probe).await, "false");
            } else {
                assert!(db.s.execute("SELECT 1").await.is_err());
            }
            db.s.execute("ROLLBACK").await.unwrap();
            assert_eq!(db.snapshot("t").await, before, "{what}");
            assert_clean(&*db.s, what).await;
        }
    }
}

// ---------------------------------------------------------------------------------------
// Locks
// ---------------------------------------------------------------------------------------

/// A writer holds the table: the commit takes `ACCESS EXCLUSIVE` first, waits at most the
/// lock bound and ends with nothing done (the comment, which needs a weaker lock, did not
/// run either); the writer goes on.
#[tokio::test]
async fn writer_holding_the_table_ends_the_commit_at_the_lock_timeout() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("INSERT INTO {} VALUES (1, 1)", db.q("t")))
            .await;
        let before = db.snapshot("t").await;
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!("UPDATE {} SET v = 2 WHERE id = 1", db.q("t")))
            .await
            .unwrap();
        let started = Instant::now();
        let o = tokio::time::timeout(WAIT, db.commit("t", &upgrading_ops()))
            .await
            .expect("the lock wait is bounded")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(LOCK_SECS + 5));
        assert!(!o.applied, "{o:?}");
        assert_eq!(
            o.failed_index, None,
            "the lock comes before every statement"
        );
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("lock timeout"), "{}", e.message);
        assert!(
            e.message.contains("Another session is using the table"),
            "{}",
            e.message
        );
        assert_clean(&*db.s, "after the lock timeout").await;
        writer
            .execute(&format!("INSERT INTO {} VALUES (2, 2)", db.q("t")))
            .await
            .unwrap();
        writer.execute("COMMIT").await.unwrap();
        // The writer's rows; the structure as before.
        let after = db.snapshot("t").await;
        assert_eq!(after.lines().next(), before.lines().next());
        assert!(db.exists("t").await);
    }
}

/// A writer holding a row lock (`FOR UPDATE`) writes again while the commit waits for the
/// table: the writer is never part of a deadlock (with weaker locks taken first, the
/// commit would hold `SHARE` from its `CREATE INDEX` while the writer's `UPDATE` waits on
/// it, and the commit's `RENAME` waits on the writer).
#[tokio::test]
async fn writer_is_never_deadlocked_by_a_commit() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("INSERT INTO {} VALUES (1, 1)", db.q("t")))
            .await;
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!(
                "SELECT v FROM {} WHERE id = 1 FOR UPDATE",
                db.q("t")
            ))
            .await
            .unwrap();
        let pid = Db::pid(&*db.s).await;
        let (ctx, plan) = db.plan("t", &upgrading_ops()).await;
        let s = db.s.clone();
        let commit = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        db.until_waiting(&pid).await;
        tokio::time::timeout(
            WAIT,
            writer.execute(&format!("UPDATE {} SET v = 2 WHERE id = 1", db.q("t"))),
        )
        .await
        .expect("the writer is not blocked by the waiting commit")
        .expect("no deadlock for the writer");
        writer.execute("COMMIT").await.unwrap();
        let o = commit.await.unwrap().unwrap();
        if o.applied {
            assert!(db.exists("t2").await);
        } else {
            // The machine was slow: the lock bound ran out first. Never a deadlock.
            let e = o.error.unwrap();
            assert!(e.message.contains("lock timeout"), "{}", e.message);
            assert!(db.exists("t").await);
        }
        assert_clean(&*db.s, "after the commit").await;
    }
}

/// Gate 1 of #560: an index-only commit takes `SHARE`, not `ACCESS EXCLUSIVE`. While it
/// waits behind a writer, a reader of the table is not queued behind it (an `ACCESS
/// EXCLUSIVE` request in the queue would hold every new reader until it gives up), and the
/// index is built once the writer is done.
#[tokio::test]
async fn an_index_only_commit_never_blocks_readers() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} SELECT g, g FROM generate_series(1, 1000) g",
            db.q("t")
        ))
        .await;
        let ops = [add_index("t_v_idx", &["v"], false)];
        let (ctx, plan) = db.plan("t", &ops).await;
        assert!(
            plan.notes.contains(&DdlNote::TableLocked {
                waits: LockWaits::Writes
            }),
            "{:?}",
            plan.notes
        );
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!("UPDATE {} SET v = v WHERE id = 1", db.q("t")))
            .await
            .unwrap();
        let pid = Db::pid(&*db.s).await;
        let s = db.s.clone();
        let commit = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        db.until_waiting(&pid).await;
        let reader = connect_postgres(&db.params).await.unwrap();
        let count = tokio::time::timeout(
            WAIT,
            text(&*reader, &format!("SELECT count(*)::text FROM {}", db.q("t"))),
        )
        .await
        .expect("the reader answers");
        assert_eq!(count, "1000");
        // The reader went past the commit while it was still waiting for its lock.
        let waiting = format!(
            "SELECT (count(*) > 0)::text FROM pg_locks WHERE pid = {pid} AND NOT granted"
        );
        assert_eq!(text(&*db.raw, &waiting).await, "true", "the commit gave up first");
        writer.execute("COMMIT").await.unwrap();
        let o = commit.await.unwrap().unwrap();
        assert!(applied(&o), "{o:?}");
        let index = format!(
            "SELECT (to_regclass('{}') IS NOT NULL)::text",
            db.q("t_v_idx").replace('\'', "''")
        );
        assert_eq!(text(&*db.raw, &index).await, "true");
        assert_clean(&*db.s, "after the index").await;
    }
}

/// Gate 1 of #560: a statement that runs past the statement bound (here the session's own
/// `statement_timeout`, shorter than the commit's) is stopped and everything rolled back:
/// a refusal that says the bound, not a cancel; the session keeps its own setting.
#[tokio::test]
async fn statement_timeout_rolls_the_commit_back() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} SELECT g, g FROM generate_series(1, 2000) g",
            db.q("t")
        ))
        .await;
        let before = db.snapshot("t").await;
        // Each row's default sleeps: the rewrite outlasts the bound whatever the machine.
        let ops = [
            comment("v", "first"),
            add(
                "slow",
                "int",
                true,
                expr("pg_catalog.length(pg_catalog.pg_sleep(0.01)::pg_catalog.text)"),
            ),
        ];
        let (ctx, plan) = db.plan("t", &ops).await;
        assert!(
            plan.notes.iter().any(|n| matches!(
                n,
                DdlNote::TableRewrite {
                    reason: RewriteReason::AddedDefault,
                    ..
                }
            )),
            "{:?}",
            plan.notes
        );
        let slow = plan
            .statements
            .iter()
            .position(|s| s.contains("pg_sleep"))
            .expect("the slow statement");
        db.s.execute("SET statement_timeout = '300ms'").await.unwrap();
        let started = Instant::now();
        let o = tokio::time::timeout(WAIT, db.s.apply_ddl(&ctx, &plan))
            .await
            .expect("bounded")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.failed_index, Some(slow));
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query, "{e:?}");
        assert!(
            e.message.contains("may run for at most"),
            "{}",
            e.message
        );
        assert_eq!(db.snapshot("t").await, before);
        assert_eq!(text(&*db.s, "SHOW statement_timeout").await, "300ms");
        db.s.execute("RESET statement_timeout").await.unwrap();
        assert_clean(&*db.s, "after the timeout").await;
    }
}

/// Gate 2 of #560: the user's Cancel lands while the backend is between two statements
/// (a cancel request there does nothing; here none is sent at all): the commit sends no
/// further statement, rolls back, and is `Cancelled`.
#[tokio::test]
async fn cancel_between_statements_stops_before_the_next() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "INSERT INTO {} SELECT g, g FROM generate_series(1, 300000) g",
            db.q("t")
        ))
        .await;
        let before = db.snapshot("t").await;
        let ops = [
            retype_with_comment("v", "bigint", "after the rewrite"),
            rename_table("t2"),
        ];
        let (ctx, plan) = db.plan("t", &ops).await;
        assert!(plan.statements.len() >= 3, "{:?}", plan.statements);
        assert!(plan.statements[0].starts_with("ALTER TABLE"), "{:?}", plan.statements);
        let pid = Db::pid(&*db.s).await;
        let cancel = StatementCancel::default();
        let (s, c) = (db.s.clone(), cancel.clone());
        let commit =
            tokio::spawn(async move { s.apply_ddl_cancellable(&ctx, &plan, &c).await });
        // The rewrite (the first statement) is running: ask for the cancel, send nothing.
        let running = format!(
            "SELECT (count(*) > 0)::text FROM pg_stat_activity WHERE pid = {pid} \
             AND state = 'active' AND query LIKE 'ALTER TABLE%TYPE bigint%'"
        );
        let started = Instant::now();
        while text(&*db.raw, &running).await != "true" {
            assert!(started.elapsed() < WAIT, "the rewrite never ran");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        cancel.request();
        let e = tokio::time::timeout(WAIT, commit)
            .await
            .expect("bounded")
            .unwrap()
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
        assert_eq!(db.snapshot("t").await, before);
        assert!(!db.exists("t2").await);
        assert_clean(&*db.s, "after the cancel").await;
        // A cancel asked for before the commit: nothing is sent.
        let (ctx, plan) = db.plan("t", &ops).await;
        let early = StatementCancel::default();
        early.request();
        let e = db
            .s
            .apply_ddl_cancellable(&ctx, &plan, &early)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert_eq!(db.snapshot("t").await, before);
        assert_clean(&*db.s, "after the early cancel").await;
    }
}

#[tokio::test]
async fn cancel_while_waiting_for_the_lock_changes_nothing() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("INSERT INTO {} VALUES (1, 1)", db.q("t")))
            .await;
        let before = db.snapshot("t").await;
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!(
                "SELECT v FROM {} WHERE id = 1 FOR UPDATE",
                db.q("t")
            ))
            .await
            .unwrap();
        let pid = Db::pid(&*db.s).await;
        let (ctx, plan) = db.plan("t", &upgrading_ops()).await;
        let s = db.s.clone();
        let commit = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
        db.until_waiting(&pid).await;
        db.s.canceller().cancel().await.unwrap();
        let e = commit.await.unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{e:?}");
        writer.execute("ROLLBACK").await.unwrap();
        assert_eq!(db.snapshot("t").await, before);
        assert_clean(&*db.s, "after the cancel").await;
    }
}

/// #560 gate 8: the session's own `statement_timeout` stops the commit with the same
/// SQLSTATE as a cancel (57014), but no cancel was sent: a refusal that is not applied,
/// never `Cancelled`, and the session clean.
#[tokio::test]
async fn statement_timeout_is_not_reported_as_a_cancel() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("INSERT INTO {} VALUES (1, 1)", db.q("t")))
            .await;
        let before = db.snapshot("t").await;
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!(
                "SELECT v FROM {} WHERE id = 1 FOR UPDATE",
                db.q("t")
            ))
            .await
            .unwrap();
        let s = db.editing_session().await;
        let (ctx, plan) = db.plan_on(&*s, "t", &upgrading_ops()).await.unwrap();
        // Shorter than the lock bound: the timeout fires while the commit waits for it.
        s.execute("SET statement_timeout = '300ms'").await.unwrap();
        let o = tokio::time::timeout(WAIT, s.apply_ddl(&ctx, &plan))
            .await
            .expect("the timeout is bounded")
            .expect("a timeout is an outcome, not an error");
        assert!(!o.applied, "{o:?}");
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query, "{e:?}");
        assert!(e.message.contains("statement_timeout"), "{}", e.message);
        s.execute("RESET statement_timeout").await.unwrap();
        assert_clean(&*s, "after the timeout").await;
        writer.execute("ROLLBACK").await.unwrap();
        assert_eq!(db.snapshot("t").await, before);
        s.close().await.unwrap();
    }
}

/// A cancel at any moment of a commit: rolled back and `Cancelled`, or the `COMMIT` went
/// through and the commit is applied. Never `Cancelled` with the change made, never
/// applied with nothing changed, and the session clean either way.
#[tokio::test]
async fn cancel_at_any_moment_never_hides_a_change() {
    for url in pg_urls() {
        let db = db(&url).await;
        let (mut cancelled, mut done) = (0, 0);
        for (round, delay_ms) in [0u64, 2, 5, 10, 20, 40, 80, 160, 320]
            .into_iter()
            .enumerate()
        {
            let table = format!("c{round}");
            db.exec(&format!(
                "CREATE TABLE {} (id int PRIMARY KEY, v int)",
                db.q(&table)
            ))
            .await;
            db.exec(&format!(
                "INSERT INTO {} SELECT g, g FROM generate_series(1, 50000) g",
                db.q(&table)
            ))
            .await;
            let before = db.snapshot(&table).await;
            let index = format!("{table}_v_idx");
            let ops = [
                retype_with_comment("v", "bigint", "c"),
                add_index(&index, &["v"], false),
            ];
            let (ctx, plan) = db.plan(&table, &ops).await;
            let s = db.s.clone();
            let commit = tokio::spawn(async move { s.apply_ddl(&ctx, &plan).await });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            db.s.canceller().cancel().await.unwrap();
            let type_now = format!(
                "SELECT format_type(atttypid, atttypmod) FROM pg_attribute \
                 WHERE attrelid = '{}'::regclass AND attname = 'v'",
                db.q(&table)
            );
            match commit.await.unwrap() {
                Ok(o) if o.applied => {
                    done += 1;
                    assert_eq!(text(&*db.raw, &type_now).await, "bigint", "round {round}");
                }
                Err(e) if e.kind == ErrorKind::Cancelled => {
                    cancelled += 1;
                    assert_eq!(db.snapshot(&table).await, before, "round {round}");
                }
                other => panic!("round {round}: {other:?}"),
            }
            assert_clean(&*db.s, &format!("round {round}")).await;
        }
        eprintln!(
            "cancel_at_any_moment_never_hides_a_change: {cancelled} cancelled, {done} applied"
        );
    }
}

// ---------------------------------------------------------------------------------------
// A lost connection
// ---------------------------------------------------------------------------------------

/// The connection ends while the commit waits for its lock, before `COMMIT` was sent: the
/// server rolls back, and the outcome says nothing was applied (never "unknown").
#[tokio::test]
async fn lost_before_commit_is_not_applied() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("INSERT INTO {} VALUES (1, 1)", db.q("t")))
            .await;
        let before = db.snapshot("t").await;
        let writer = connect_postgres(&db.params).await.unwrap();
        writer.execute("BEGIN").await.unwrap();
        writer
            .execute(&format!("UPDATE {} SET v = 2 WHERE id = 1", db.q("t")))
            .await
            .unwrap();
        let s = db.editing_session().await;
        let pid = Db::pid(&*s).await;
        let (ctx, plan) = db.plan_on(&*s, "t", &upgrading_ops()).await.unwrap();
        let running = s.clone();
        let commit = tokio::spawn(async move { running.apply_ddl(&ctx, &plan).await });
        db.until_waiting(&pid).await;
        db.exec(&format!("SELECT pg_terminate_backend({pid})"))
            .await;
        let o = commit.await.unwrap().unwrap();
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.failed_index, None);
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert!(e.message.contains("nothing was applied"), "{}", e.message);
        assert!(s.is_lost());
        writer.execute("ROLLBACK").await.unwrap();
        assert_eq!(db.snapshot("t").await, before);
    }
}

/// The connection ends at any moment of a commit: applied means changed, not applied
/// means unchanged, and only a link lost around `COMMIT` is an error (outcome unknown);
/// never a refusal or a cancel.
#[tokio::test]
async fn lost_at_any_moment_never_misreports_the_outcome() {
    for url in pg_urls() {
        let db = db(&url).await;
        let mut seen = std::collections::BTreeMap::<&str, usize>::new();
        for (round, delay_ms) in [0u64, 3, 10, 30, 60, 120, 240].into_iter().enumerate() {
            let table = format!("l{round}");
            db.exec(&format!(
                "CREATE TABLE {} (id int PRIMARY KEY, v int)",
                db.q(&table)
            ))
            .await;
            db.exec(&format!(
                "INSERT INTO {} SELECT g, g FROM generate_series(1, 50000) g",
                db.q(&table)
            ))
            .await;
            let before = db.snapshot(&table).await;
            let s = db.editing_session().await;
            let pid = Db::pid(&*s).await;
            let (ctx, plan) = db
                .plan_on(
                    &*s,
                    &table,
                    &[
                        retype("v", "bigint"),
                        add_index(&format!("{table}_v_idx"), &["v"], false),
                    ],
                )
                .await
                .unwrap();
            let running = s.clone();
            let commit = tokio::spawn(async move { running.apply_ddl(&ctx, &plan).await });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            db.exec(&format!("SELECT pg_terminate_backend({pid})"))
                .await;
            match commit.await.unwrap() {
                Ok(o) if o.applied => {
                    *seen.entry("applied").or_default() += 1;
                    assert_ne!(db.snapshot(&table).await, before, "round {round}");
                }
                Ok(o) => {
                    *seen.entry("not applied").or_default() += 1;
                    assert_eq!(
                        o.error.unwrap().kind,
                        ErrorKind::ConnectionLost,
                        "round {round}"
                    );
                    assert_eq!(db.snapshot(&table).await, before, "round {round}");
                }
                Err(e) => {
                    *seen.entry("unknown").or_default() += 1;
                    assert_eq!(e.kind, ErrorKind::ConnectionLost, "round {round}: {e:?}");
                }
            }
        }
        eprintln!("lost_at_any_moment_never_misreports_the_outcome: {seen:?}");
    }
}

// ---------------------------------------------------------------------------------------
// What runs is what the generator writes
// ---------------------------------------------------------------------------------------

/// A plan statement carrying a second command is refused before anything is sent, under
/// either reading of its strings: by the statement guard (`;` outside a quoted text), before
/// the extended protocol (one command per Parse) would refuse it on the server. Nothing of
/// it runs, and the session's last statement is still the test's own.
#[tokio::test]
async fn a_statement_never_carries_a_second_one() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!("CREATE TABLE {} (id int PRIMARY KEY)", db.q("t")))
            .await;
        db.exec(&format!("CREATE TABLE {} (id int)", db.q("victim")))
            .await;
        let before = db.snapshot("t").await;
        let ctx = db.s.ddl_context(&db.obj("t")).await.unwrap();
        let pid = Db::pid(&*db.s).await;
        let (t, victim) = (db.q("t"), db.q("victim"));
        for sql in [
            format!("ALTER TABLE {t} ADD COLUMN \"x\" int; DROP TABLE {victim}"),
            // One string under standard_conforming_strings = off, a second command under on.
            format!("ALTER TABLE {t} ADD COLUMN \"x\" text DEFAULT 'a\\'; DROP TABLE {victim}; --'"),
        ] {
            let marker = "SELECT 'structure_pg marker'";
            db.s.execute(marker).await.unwrap();
            let plan = DdlPlan {
                statements: vec![sql.clone()],
                transactional: true,
                notes: vec![],
                rebuild: false,
            };
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
            assert!(e.message.starts_with("statement 0: "), "{sql}: {}", e.message);
            let last = text(
                &*db.raw,
                &format!("SELECT query FROM pg_stat_activity WHERE pid = {pid}"),
            )
            .await;
            assert_eq!(last, marker, "{sql}: something was sent");
            assert!(db.exists("victim").await, "{sql}");
            assert_eq!(db.snapshot("t").await, before, "{sql}");
        }
        assert_clean(&*db.s, "after the refusals").await;
    }
}

/// #606: what the commit's guard refuses inside a typed fragment (`USING` in a type,
/// `CASCADE` / `RESTRICT`) is refused by the preview with the guard's own reason, so a
/// change never previews fine and then fails at commit. Written in a string or a quoted
/// name, the same words are text: the preview accepts, and the commit runs exactly the
/// SQL it showed.
#[tokio::test]
async fn preview_refuses_what_the_commit_guard_refuses() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, name text)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("CREATE TABLE {} (id int)", db.q("victim")))
            .await;
        let before = db.snapshot("t").await;
        let ctx = db.s.ddl_context(&db.obj("t")).await.unwrap();
        let t = db.q("t");
        let default = |e: &str| {
            alter(
                "name",
                ColumnPatch {
                    default: Some(expr(e)),
                    ..ColumnPatch::default()
                },
            )
        };
        let using = "a type change with USING";
        let cascade = "CASCADE or RESTRICT";
        // (change, preview's reason, the statement the plan would have written)
        let cases = [
            (
                retype("name", "int USING 0"),
                format!("type: {using}"),
                Some(format!("ALTER TABLE {t} ALTER COLUMN \"name\" TYPE int USING 0")),
            ),
            (
                retype("name", "int USING pg_catalog.length(name)"),
                format!("type: {using}"),
                Some(format!(
                    "ALTER TABLE {t} ALTER COLUMN \"name\" TYPE int USING pg_catalog.length(name)"
                )),
            ),
            (
                default("'x' CASCADE"),
                format!("default: {cascade}"),
                Some(format!(
                    "ALTER TABLE {t} ALTER COLUMN \"name\" SET DEFAULT 'x' CASCADE"
                )),
            ),
            (
                add("n", "int RESTRICT", true, ColumnDefault::None),
                format!("type: {cascade}"),
                Some(format!("ALTER TABLE {t} ADD COLUMN \"n\" int RESTRICT")),
            ),
            // A second statement after USING: refused at preview, never reaches the guard.
            (
                retype("name", &format!("int USING 0; DROP TABLE {}", db.q("victim"))),
                "type: a ';' would end the statement".to_string(),
                None,
            ),
        ];
        for (op, reason, statement) in cases {
            let e = db
                .plan_on(&*db.s, "t", std::slice::from_ref(&op))
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{op:?}");
            assert_eq!(e.message, format!("change 0: {reason}"), "{op:?}");
            // The commit's guard refuses the statement with the same words.
            if let Some(sql) = statement {
                let plan = DdlPlan {
                    statements: vec![sql.clone()],
                    transactional: true,
                    notes: vec![],
                    rebuild: false,
                };
                let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
                let why = reason.split_once(": ").unwrap().1;
                assert_eq!(e.message, format!("statement 0: {why}"), "{sql}");
            }
        }
        assert!(db.exists("victim").await);
        assert_eq!(db.snapshot("t").await, before);
        // The same words as text: previewed, then run as previewed.
        let ops = [
            default("'CASCADE USING RESTRICT'"),
            add("using", "text", true, expr("$$CASCADE$$")),
        ];
        let (_, preview) = db.plan("t", &ops).await;
        let (ctx, plan) = db.plan("t", &ops).await;
        assert_eq!(plan.statements, preview.statements);
        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(applied(&o), "{o:?}");
        db.exec(&format!("INSERT INTO {} (id) VALUES (1)", db.q("t")))
            .await;
        assert_eq!(
            text(
                &*db.raw,
                &format!("SELECT name || ' ' || \"using\" FROM {}", db.q("t"))
            )
            .await,
            "CASCADE USING RESTRICT CASCADE"
        );
        assert_clean(&*db.s, "after the commit").await;
    }
}

/// What cannot run inside a transaction, or is not a statement the generator writes, is
/// refused before anything is sent; so is a plan that is not all or nothing.
#[tokio::test]
async fn statements_outside_a_transaction_are_refused_before_anything_runs() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "CREATE TYPE \"{}\".mood AS ENUM ('sad', 'ok')",
            db.schema
        ))
        .await;
        let before = db.snapshot("t").await;
        let ctx = db.s.ddl_context(&db.obj("t")).await.unwrap();
        let plan_of = |statements: Vec<String>, transactional: bool| DdlPlan {
            statements,
            transactional,
            notes: vec![],
            rebuild: false,
        };
        let refused = [
            plan_of(
                vec![format!(
                    "CREATE INDEX CONCURRENTLY \"i\" ON {} (\"v\")",
                    db.q("t")
                )],
                true,
            ),
            plan_of(
                vec![format!(
                    "ALTER TYPE \"{}\".mood ADD VALUE 'happy'",
                    db.schema
                )],
                true,
            ),
            plan_of(vec!["COMMIT".into()], true),
            plan_of(
                vec![format!("ALTER TABLE {} ADD COLUMN \"x\" int", db.q("t"))],
                false,
            ),
        ];
        for plan in refused {
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{plan:?}");
        }
        assert_eq!(db.snapshot("t").await, before);
        assert_eq!(
            text(
                &*db.raw,
                &format!("SELECT enum_range(NULL::\"{}\".mood)::text", db.schema)
            )
            .await,
            "{sad,ok}"
        );
        assert_clean(&*db.s, "after the refusals").await;
    }
}

/// A plan statement that is not one the generator writes for the locked table (another
/// table, another action, a `CASCADE`, a comment) is refused before anything is sent: the
/// session's last statement is still the test's own, and neither table changed.
#[tokio::test]
async fn statements_on_another_table_are_refused_before_anything_runs() {
    for url in pg_urls() {
        let db = db(&url).await;
        for table in ["t", "victim"] {
            db.exec(&format!(
                "CREATE TABLE {} (id int PRIMARY KEY, v int)",
                db.q(table)
            ))
            .await;
        }
        db.exec(&format!(
            "CREATE INDEX victim_v_idx ON {} (v)",
            db.q("victim")
        ))
        .await;
        let (t, victim) = (db.q("t"), db.q("victim"));
        let schema = format!("\"{}\"", db.schema);
        let refused = [
            format!("CREATE INDEX \"x_idx\" ON {victim} (\"id\")"),
            format!("COMMENT ON COLUMN {victim}.\"id\" IS 'pwned'"),
            format!("DROP INDEX {schema}.\"victim_v_idx\""),
            format!("ALTER TABLE {victim} DROP COLUMN \"v\""),
            format!("ALTER TABLE {t} OWNER TO CURRENT_USER"),
            format!("ALTER TABLE {t} ENABLE ROW LEVEL SECURITY"),
            format!("ALTER TABLE {t} /* c */ ADD COLUMN \"x\" int DEFAULT pg_catalog.version()"),
            format!("ALTER TABLE {t} DROP COLUMN \"v\" CASCADE"),
            format!("ALTER TABLE {t} ADD COLUMN \"x\" int, DROP COLUMN \"v\" CASCADE"),
        ];
        let ctx = db.s.ddl_context(&db.obj("t")).await.unwrap();
        let pid = Db::pid(&*db.s).await;
        let (before_t, before_victim) = (db.snapshot("t").await, db.snapshot("victim").await);
        for sql in refused {
            let marker = "SELECT 'structure_pg marker'";
            db.s.execute(marker).await.unwrap();
            let plan = DdlPlan {
                statements: vec![sql.clone()],
                transactional: true,
                notes: vec![],
                rebuild: false,
            };
            let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{sql}");
            assert!(
                e.message.starts_with("statement 0: "),
                "{sql}: {}",
                e.message
            );
            let last = text(
                &*db.raw,
                &format!("SELECT query FROM pg_stat_activity WHERE pid = {pid}"),
            )
            .await;
            assert_eq!(last, marker, "{sql}: something was sent");
            assert_eq!(db.snapshot("t").await, before_t, "{sql}");
            assert_eq!(db.snapshot("victim").await, before_victim, "{sql}");
        }
    }
}

/// System tables and other sessions' temporary tables are refused; a temporary table of
/// the session itself is a table like another.
#[tokio::test]
async fn system_and_foreign_temporary_tables_are_refused() {
    for url in pg_urls() {
        let db = db(&url).await;
        let refused = |schema: &str, name: &str| ObjectRef {
            schema: Some(schema.into()),
            name: name.into(),
        };
        for obj in [
            refused("pg_catalog", "pg_class"),
            refused("information_schema", "tables"),
            // Issue #560, gate 5: TOAST tables, whether the lookup lists them or not.
            refused("pg_toast", "pg_toast_1255"),
            refused("pg_toast", "no_such_toast"),
            refused("pg_toast_temp_1", "pg_toast_1"),
        ] {
            let e = db.s.ddl_context(&obj).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{obj:?}");
            assert!(e.message.contains("system table"), "{obj:?}: {}", e.message);
        }
        // Another session's temporary table.
        db.raw
            .execute("CREATE TEMP TABLE theirs (id int)")
            .await
            .unwrap();
        let theirs = text(&*db.raw, "SELECT pg_my_temp_schema()::regnamespace::text").await;
        let e =
            db.s.ddl_context(&refused(&theirs, "theirs"))
                .await
                .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("temporary table"), "{}", e.message);
        // The session's own temporary table.
        db.s.execute("CREATE TEMP TABLE mine (id int, v int)")
            .await
            .unwrap();
        let own = text(&*db.s, "SELECT pg_my_temp_schema()::regnamespace::text").await;
        let mine = refused(&own, "mine");
        let ctx = db.s.ddl_context(&mine).await.unwrap();
        let plan = ddl::plan(&ctx, &[comment("v", "mine")]).unwrap();
        // The same plan made to name a catalog table, or the other session's temporary
        // table: refused, the catalog never locked.
        for (schema, name) in [("pg_catalog", "pg_class"), (theirs.as_str(), "theirs")] {
            let mut forged = ctx.clone();
            forged.info.object = refused(schema, name);
            let sql = format!("COMMENT ON COLUMN \"{schema}\".\"{name}\".\"v\" IS 'x'");
            let forged_plan = DdlPlan {
                statements: vec![sql],
                ..plan.clone()
            };
            let e = db.s.apply_ddl(&forged, &forged_plan).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{schema}");
            assert!(
                e.message.contains("system table"),
                "{schema}: {}",
                e.message
            );
            assert_clean(&*db.s, schema).await;
        }
        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(applied(&o), "{o:?}");
        assert_clean(&*db.s, "own temporary table").await;
    }
}

/// The context's catalog reads are qualified: a relation of the session's `search_path`
/// named like a catalog (`pg_constraint`) does not hide the CHECK a `DROP COLUMN` takes.
#[tokio::test]
async fn search_path_cannot_hide_a_dropped_check() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, q int CONSTRAINT t_q_check CHECK (q > 0))",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "CREATE VIEW \"{}\".pg_constraint AS SELECT * FROM pg_catalog.pg_constraint WHERE false",
            db.schema
        ))
        .await;
        let s = db.editing_session().await;
        s.execute(&format!("SET search_path = \"{}\", pg_catalog", db.schema))
            .await
            .unwrap();
        let (_, plan) = db.plan_on(&*s, "t", &[drop_column("q")]).await.unwrap();
        assert_eq!(
            plan.notes,
            [DdlNote::ConstraintsAffected {
                names: vec!["t_q_check".into()],
            }]
        );
        s.close().await.unwrap();
    }
}

/// The table's schema dropped between the read and the commit: the lock finds no schema,
/// and the commit is refused as a changed table.
#[tokio::test]
async fn dropped_schema_is_a_changed_table() {
    for url in pg_urls() {
        let mut db = db(&url).await;
        let other = format!("{}_b", db.schema);
        db.cleanup
            .sqls
            .push(format!("DROP SCHEMA IF EXISTS \"{other}\" CASCADE"));
        db.exec(&format!("CREATE SCHEMA \"{other}\"")).await;
        db.exec(&format!(
            "CREATE TABLE \"{other}\".t (id int PRIMARY KEY, v int)"
        ))
        .await;
        let obj = ObjectRef {
            schema: Some(other.clone()),
            name: "t".into(),
        };
        let ctx = db.s.ddl_context(&obj).await.unwrap();
        let plan = ddl::plan(&ctx, &[comment("v", "x")]).unwrap();
        db.exec(&format!("DROP SCHEMA \"{other}\" CASCADE")).await;
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, STRUCTURE_CHANGED)
        );
        assert_clean(&*db.s, "after the refusal").await;
    }
}

/// Issue #560, gate 4: a `DROP COLUMN` and a type change on an inheritance parent reach
/// its children (grandchildren included); the plan says so with a `childrenAffected` note
/// naming them, and a child added after the preview makes the commit refuse.
#[tokio::test]
async fn inheritance_parent_changes_name_the_children_they_reach() {
    for url in pg_urls() {
        let db = db(&url).await;
        let s = db.schema.clone();
        db.exec(&format!(
            "CREATE TABLE {} (id int, v int, w int)",
            db.q("parent")
        ))
        .await;
        for (child, of) in [("child_b", "parent"), ("child_a", "parent"), ("grand", "child_a")] {
            db.exec(&format!(
                "CREATE TABLE {} () INHERITS ({})",
                db.q(child),
                db.q(of)
            ))
            .await;
        }
        let ops = [drop_column("v"), retype("w", "bigint")];
        let (ctx, plan) = db.plan("parent", &ops).await;
        // The rewrite of the type change (gate 1), then the children it reaches (gate 4).
        assert_eq!(
            plan.notes,
            [
                DdlNote::TableLocked {
                    waits: LockWaits::ReadsAndWrites
                },
                DdlNote::TableRewrite {
                    reason: RewriteReason::TypeChange,
                    names: vec!["w".into()],
                },
                DdlNote::ChildrenAffected {
                    tables: vec![
                        format!("{s}.child_a"),
                        format!("{s}.child_b"),
                        format!("{s}.grand"),
                    ],
                    count: 3,
                },
            ]
        );
        // A comment stays on the parent: no note.
        let (_, only_comment) = db.plan("parent", &[comment("w", "x")]).await;
        assert!(only_comment.notes.is_empty(), "{:?}", only_comment.notes);

        // A new child since the preview: the context read under the lock differs.
        db.exec(&format!(
            "CREATE TABLE {} () INHERITS ({})",
            db.q("late"),
            db.q("parent")
        ))
        .await;
        let e = db.s.apply_ddl(&ctx, &plan).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, STRUCTURE_CHANGED)
        );
        db.exec(&format!("DROP TABLE {}", db.q("late"))).await;

        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(applied(&o), "{o:?}");
        for child in ["child_a", "grand"] {
            let info = db.raw.table_info(&db.obj(child)).await.unwrap();
            let columns: Vec<String> = info
                .columns
                .iter()
                .map(|c| format!("{} {}", c.name, c.type_name))
                .collect();
            assert_eq!(columns, ["id integer", "w bigint"], "{child}");
        }
    }
}

/// Gate 4 on declarative partitions: every partition, sub-partitions included, is named,
/// and the list is bounded (`CHILDREN_NAMED`) while the count is not.
#[tokio::test]
async fn partitioned_table_changes_name_and_count_its_partitions() {
    for url in pg_urls() {
        let db = db(&url).await;
        let s = db.schema.clone();
        db.exec(&format!(
            "CREATE TABLE {} (k int, v int) PARTITION BY RANGE (k)",
            db.q("pt")
        ))
        .await;
        db.exec(&format!(
            "CREATE TABLE {} PARTITION OF {} FOR VALUES FROM (0) TO (100) PARTITION BY RANGE (k)",
            db.q("p_sub"),
            db.q("pt")
        ))
        .await;
        db.exec(&format!(
            "CREATE TABLE {} PARTITION OF {} FOR VALUES FROM (0) TO (50)",
            db.q("p_sub_a"),
            db.q("p_sub")
        ))
        .await;
        let (_, plan) = db.plan("pt", &[retype("v", "bigint")]).await;
        let children = |notes: &[DdlNote]| {
            notes
                .iter()
                .filter(|n| matches!(n, DdlNote::ChildrenAffected { .. }))
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(
            children(&plan.notes),
            [DdlNote::ChildrenAffected {
                tables: vec![format!("{s}.p_sub"), format!("{s}.p_sub_a")],
                count: 2,
            }],
            "{:?}",
            plan.notes
        );
        let named = ddl::postgres::CHILDREN_NAMED;
        for i in 0..named {
            let low = 100 + i * 10;
            db.exec(&format!(
                "CREATE TABLE {} PARTITION OF {} FOR VALUES FROM ({low}) TO ({})",
                db.q(&format!("p_{i:02}")),
                db.q("pt"),
                low + 10
            ))
            .await;
        }
        let (_, plan) = db.plan("pt", &[drop_column("v")]).await;
        let listed = children(&plan.notes);
        let [DdlNote::ChildrenAffected { tables, count }] = listed.as_slice() else {
            panic!("{:?}", plan.notes);
        };
        assert_eq!(*count as usize, named + 2);
        assert_eq!(tables.len(), named);
        assert_eq!(tables[0], format!("{s}.p_00"));
    }
}

/// The server refuses the `COMMIT` itself (here a deferred constraint trigger fired by an
/// event trigger on the commit's `ALTER TABLE`): not applied, `failedIndex` null, the
/// server's text, the table as before, the session clean.
#[tokio::test]
async fn commit_refused_by_the_server_is_not_applied() {
    for url in pg_urls() {
        let mut db = db(&url).await;
        let s = db.schema.clone();
        let trigger = format!("{s}_et");
        db.cleanup
            .sqls
            .insert(0, format!("DROP EVENT TRIGGER IF EXISTS \"{trigger}\""));
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!("CREATE TABLE {} (id int)", db.q("audit")))
            .await;
        db.exec(&format!(
            "CREATE FUNCTION \"{s}\".fail() RETURNS trigger LANGUAGE plpgsql AS \
             $$BEGIN RAISE EXCEPTION 'refused at commit'; END$$"
        ))
        .await;
        db.exec(&format!(
            "CREATE CONSTRAINT TRIGGER audit_fail AFTER INSERT ON {} \
             DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION \"{s}\".fail()",
            db.q("audit")
        ))
        .await;
        db.exec(&format!(
            "CREATE FUNCTION \"{s}\".note_ddl() RETURNS event_trigger LANGUAGE plpgsql AS \
             $$BEGIN IF EXISTS (SELECT 1 FROM pg_event_trigger_ddl_commands() c \
             WHERE c.schema_name = '{s}') THEN INSERT INTO {} VALUES (1); END IF; END$$",
            db.q("audit")
        ))
        .await;
        let before = db.snapshot("t").await;
        db.exec(&format!(
            "CREATE EVENT TRIGGER \"{trigger}\" ON ddl_command_end WHEN TAG IN ('ALTER TABLE') \
             EXECUTE FUNCTION \"{s}\".note_ddl()"
        ))
        .await;
        let o = db
            .commit("t", &[add("x", "int", true, ColumnDefault::None)])
            .await
            .unwrap();
        db.exec(&format!("DROP EVENT TRIGGER \"{trigger}\"")).await;
        assert!(!o.applied, "{o:?}");
        assert_eq!(o.failed_index, None, "the COMMIT, not a statement");
        let e = o.error.unwrap();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("refused at commit"), "{}", e.message);
        assert_eq!(db.snapshot("t").await, before);
        assert_eq!(
            text(
                &*db.raw,
                &format!("SELECT count(*)::text FROM {}", db.q("audit"))
            )
            .await,
            "0"
        );
        assert_clean(&*db.s, "after the refused COMMIT").await;
    }
}

#[tokio::test]
async fn views_are_refused() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!("CREATE TABLE {} (id int PRIMARY KEY)", db.q("t")))
            .await;
        db.exec(&format!(
            "CREATE VIEW {} AS SELECT id FROM {}",
            db.q("v"),
            db.q("t")
        ))
        .await;
        let e = db
            .plan_on(&*db.s, "v", &[comment("id", "x")])
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("is a view"), "{}", e.message);
        // A view's context with a table's plan: refused before anything runs.
        let view = db.s.ddl_context(&db.obj("v")).await.unwrap();
        let (_, plan) = db.plan("t", &[comment("id", "x")]).await;
        assert_eq!(
            db.s.apply_ddl(&view, &plan).await.unwrap_err().kind,
            ErrorKind::Invalid
        );
    }
}

// ---------------------------------------------------------------------------------------
// What PostgreSQL does without a word is noted
// ---------------------------------------------------------------------------------------

/// A serial column changed to `bigint` keeps an `integer` sequence: noted, and true. An
/// identity's sequence follows its column: no note.
#[tokio::test]
async fn serial_type_change_notes_the_sequence_it_keeps() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id serial PRIMARY KEY, n int GENERATED BY DEFAULT AS IDENTITY)",
            db.q("t")
        ))
        .await;
        let ops = [retype("id", "bigint"), retype("n", "bigint")];
        let (ctx, plan) = db.plan("t", &ops).await;
        assert_eq!(
            plan.notes,
            [
                DdlNote::SequenceTypeKept {
                    column: "id".into(),
                    sequence: "t_id_seq".into(),
                    type_name: "integer".into(),
                },
                DdlNote::TableLocked {
                    waits: LockWaits::ReadsAndWrites
                },
                DdlNote::TableRewrite {
                    reason: RewriteReason::TypeChange,
                    names: vec!["id".into(), "n".into()],
                },
            ]
        );
        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(applied(&o), "{o:?}");
        let seq_type = |name: String| {
            let sql = format!(
                "SELECT format_type(seqtypid, NULL) FROM pg_sequence \
                 WHERE seqrelid = '{}'::regclass",
                name.replace('\'', "''")
            );
            let raw = db.raw.clone();
            async move { text(&*raw, &sql).await }
        };
        assert_eq!(
            seq_type(format!("\"{}\".t_id_seq", db.schema)).await,
            "integer"
        );
        assert_eq!(
            seq_type(format!("\"{}\".t_n_seq", db.schema)).await,
            "bigint"
        );
    }
}

/// `DROP COLUMN` drops the column's foreign keys and CHECK constraints with it: listed
/// before the commit, and gone after.
#[tokio::test]
async fn dropped_column_constraints_are_noted() {
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY)",
            db.q("owners")
        ))
        .await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, owner_id int CONSTRAINT t_owner_fkey \
             REFERENCES {}, qty int CONSTRAINT t_qty_check CHECK (qty > 0), \
             CONSTRAINT t_pair_check CHECK (qty < owner_id), keep int CHECK (keep > 0))",
            db.q("t"),
            db.q("owners")
        ))
        .await;
        db.exec(&format!(
            "CREATE INDEX t_owner_idx ON {} (owner_id)",
            db.q("t")
        ))
        .await;
        let (ctx, plan) = db.plan("t", &[drop_column("owner_id")]).await;
        assert_eq!(
            plan.notes,
            [
                DdlNote::IndexesAffected {
                    names: vec!["t_owner_idx".into()],
                },
                DdlNote::ConstraintsAffected {
                    names: vec!["t_owner_fkey".into(), "t_pair_check".into()],
                },
            ]
        );
        let o = db.s.apply_ddl(&ctx, &plan).await.unwrap();
        assert!(applied(&o), "{o:?}");
        assert_eq!(
            text(
                &*db.raw,
                &format!(
                    "SELECT string_agg(conname, ',' ORDER BY conname) FROM pg_constraint \
                     WHERE conrelid = '{}'::regclass AND contype <> 'n'",
                    db.q("t")
                )
            )
            .await,
            "t_keep_check,t_pkey,t_qty_check"
        );
    }
}

// ---------------------------------------------------------------------------------------
// Privileges
// ---------------------------------------------------------------------------------------

/// A role that does not own the table: the server's permission error is the commit's
/// outcome, with what it means, and nothing changed. With `UPDATE` the lock is granted and
/// the first statement is refused; with `SELECT` only, the lock itself.
#[tokio::test]
async fn role_without_ownership_is_refused_cleanly() {
    for url in pg_urls() {
        let mut db = db(&url).await;
        let role = format!("{}_r", db.schema);
        db.cleanup.sqls.push(format!("DROP OWNED BY \"{role}\""));
        db.cleanup
            .sqls
            .push(format!("DROP ROLE IF EXISTS \"{role}\""));
        db.exec(&format!("CREATE ROLE \"{role}\" NOLOGIN")).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "GRANT USAGE ON SCHEMA \"{}\" TO \"{role}\"",
            db.schema
        ))
        .await;
        let before = db.snapshot("t").await;
        let s = db.editing_session().await;
        s.execute(&format!("SET ROLE \"{role}\"")).await.unwrap();
        for (grant, failed_index, server) in [
            ("SELECT", None, "permission denied"),
            ("UPDATE", Some(0), "must be owner"),
        ] {
            db.exec(&format!("GRANT {grant} ON {} TO \"{role}\"", db.q("t")))
                .await;
            let (ctx, plan) = db.plan_on(&*s, "t", &[comment("v", "x")]).await.unwrap();
            let o = s.apply_ddl(&ctx, &plan).await.unwrap();
            assert!(!o.applied, "{grant}: {o:?}");
            assert_eq!(o.failed_index, failed_index, "{grant}");
            let e = o.error.unwrap();
            assert_eq!(e.kind, ErrorKind::Query, "{grant}");
            assert!(e.message.contains(server), "{grant}: {}", e.message);
            assert!(
                e.message.contains("the role that owns it"),
                "{grant}: {}",
                e.message
            );
            assert_eq!(db.snapshot("t").await, before, "{grant}");
            assert_clean(&*s, grant).await;
        }
        s.execute("RESET ROLE").await.unwrap();
        s.close().await.unwrap();
    }
}

// ---------------------------------------------------------------------------------------
// Not switched on yet
// ---------------------------------------------------------------------------------------

/// Until its own pull request turns the PostgreSQL arm of `structure_editing_ready` on,
/// the capability is off and every session the app opens (`driver::connect`, what the
/// manager calls) refuses to read a structure context or run a plan. That pull request
/// turns this test into `structure_editing_is_offered`.
#[tokio::test]
async fn structure_editing_stays_off_until_activated() {
    assert!(!structure_editing_ready(DriverKind::Postgres));
    assert!(!capabilities(DriverKind::Postgres).structure_editing);
    for url in pg_urls() {
        let db = db(&url).await;
        db.exec(&format!(
            "CREATE TABLE {} (id int PRIMARY KEY, v int)",
            db.q("t")
        ))
        .await;
        let (ctx, plan) = db.plan("t", &[comment("v", "x")]).await;
        let before = db.snapshot("t").await;
        let any = tablemax_lib::driver::connect(&db.params).await.unwrap();
        let app = any.sql().unwrap();
        let off = ddl::not_available().message;
        assert_eq!(
            app.ddl_context(&db.obj("t")).await.unwrap_err().message,
            off
        );
        assert_eq!(app.apply_ddl(&ctx, &plan).await.unwrap_err().message, off);
        assert_eq!(db.snapshot("t").await, before);
        app.close().await.unwrap();
    }
}

/// Issue #687: the plan of dropping a UNIQUE constraint says how many partitions carry a
/// copy (all levels), a table with no partition or no partitioning says 0, and the server
/// drops every copy with the parent's constraint but refuses to drop one on a partition.
#[tokio::test]
async fn dropping_a_constraint_of_a_partitioned_table_counts_the_partitions() {
    for url in pg_urls() {
        let db = db(&url).await;
        for sql in [
            "CREATE TABLE {pt} (id int, k int, a int, CONSTRAINT pt_a_key UNIQUE (a, k)) PARTITION BY RANGE (k)",
            "CREATE TABLE {pt1} PARTITION OF {pt} FOR VALUES FROM (0) TO (10)",
            "CREATE TABLE {pt2} PARTITION OF {pt} FOR VALUES FROM (10) TO (20) PARTITION BY RANGE (k)",
            "CREATE TABLE {pt2a} PARTITION OF {pt2} FOR VALUES FROM (10) TO (15)",
            "CREATE TABLE {p0} (id int, k int, a int, CONSTRAINT p0_a_key UNIQUE (a, k)) PARTITION BY RANGE (k)",
            "CREATE TABLE {plain} (id int, a int, CONSTRAINT plain_a_key UNIQUE (a))",
        ] {
            let mut sql = sql.to_string();
            for n in ["pt", "pt1", "pt2", "pt2a", "p0", "plain"] {
                sql = sql.replace(&format!("{{{n}}}"), &db.q(n));
            }
            db.exec(&sql).await;
        }
        let noted = |table: &'static str, index: &'static str| {
            let db = &db;
            async move {
                let (_, plan) = db.plan(table, &[drop_index(index)]).await;
                plan.notes
                    .into_iter()
                    .find_map(|n| match n {
                        DdlNote::ConstraintDropped { partitions, .. } => Some(partitions),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("no ConstraintDropped note on {table}"))
            }
        };
        // Two partitions and one sub-partition: every level counts.
        assert_eq!(noted("pt", "pt_a_key").await, 3);
        assert_eq!(noted("p0", "p0_a_key").await, 0);
        assert_eq!(noted("plain", "plain_a_key").await, 0);

        // On a partition the copy is the parent's: the editor refuses it with the reason
        // before any SQL, and the server refuses it too.
        let info = db.raw.table_info(&db.obj("pt1")).await.unwrap();
        let copy = info.indexes.iter().find(|i| i.name == "pt1_a_k_key").unwrap();
        assert_eq!(copy.owner.as_ref().map(|o| o.kind), Some(IndexOwnerKind::ParentIndex));
        let e = db
            .plan_on(&*db.s, "pt1", &[drop_index("pt1_a_k_key")])
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        assert!(e.message.contains("is part of index"), "{e:?}");
        let e = db
            .raw
            .execute(&format!("ALTER TABLE {} DROP CONSTRAINT pt1_a_k_key", db.q("pt1")))
            .await
            .unwrap_err();
        assert!(e.message.contains("cannot drop inherited constraint"), "{e:?}");

        // The commit drops the constraint and its index on all three descendants.
        let o = db.commit("pt", &[drop_index("pt_a_key")]).await.unwrap();
        assert!(applied(&o), "{o:?}");
        for t in ["pt", "pt1", "pt2", "pt2a"] {
            let info = db.raw.table_info(&db.obj(t)).await.unwrap();
            assert!(info.indexes.is_empty(), "{t}: {:?}", info.indexes);
        }
    }
}

/// Issue #560, gate 6: relations and functions named like the catalog's, in a schema ahead
/// of `pg_catalog` in the session's `search_path` (and a temporary table, whose schema is
/// searched before `pg_catalog` unless the path names it), change nothing the app reads
/// about a table: every catalog name of the metadata queries is qualified.
#[tokio::test]
async fn catalog_shadows_on_the_search_path_change_no_metadata() {
    for url in pg_urls() {
        let mut db = db(&url).await;
        let s = db.schema.clone();
        let shadow = format!("{s}_shadow");
        db.cleanup
            .sqls
            .insert(0, format!("DROP SCHEMA IF EXISTS \"{shadow}\" CASCADE"));
        db.exec(&format!("CREATE SCHEMA \"{shadow}\"")).await;
        db.exec(&format!(
            "CREATE TABLE {} (id serial PRIMARY KEY, code text UNIQUE, n int DEFAULT 1 \
             CHECK (n > 0), ref int REFERENCES {} (id))",
            db.q("t"),
            db.q("t")
        ))
        .await;
        db.exec(&format!("CREATE INDEX t_n_idx ON {} (n)", db.q("t")))
            .await;
        db.exec(&format!("COMMENT ON COLUMN {}.n IS 'count'", db.q("t")))
            .await;
        db.exec(&format!("CREATE TABLE {} () INHERITS ({})", db.q("kid"), db.q("t")))
            .await;
        db.exec(&format!(
            "CREATE VIEW {} AS SELECT id FROM {}",
            db.q("v"),
            db.q("t")
        ))
        .await;
        db.exec(&format!(
            "CREATE FUNCTION \"{s}\".f() RETURNS int LANGUAGE sql AS 'SELECT 1'"
        ))
        .await;
        db.s.execute(&format!("SET search_path = \"{shadow}\", \"{s}\", pg_catalog"))
            .await
            .unwrap();

        let schema = Some(s.as_str());
        async fn read(db: &Db, schema: Option<&str>) -> String {
            let s = &*db.s;
            // Other tests create and drop schemas meanwhile: only whether this one is listed.
            let listed = s
                .list_schemas()
                .await
                .unwrap()
                .iter()
                .any(|n| Some(n.as_str()) == schema);
            format!(
                "{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}\n{:?}",
                s.table_info(&db.obj("t")).await.unwrap(),
                s.table_info(&db.obj("v")).await.unwrap(),
                s.ddl_context(&db.obj("t")).await.unwrap(),
                s.table_ddl(&db.obj("t")).await.unwrap(),
                s.list_objects(schema).await.unwrap(),
                s.catalog(schema).await.unwrap(),
                s.list_routines(schema).await.unwrap(),
                listed,
            )
        }
        let before = read(&db, schema).await;
        assert!(before.contains("t_n_idx") && before.contains("count"), "{before}");
        assert!(before.contains(&format!("{s}.kid")), "{before}");
        assert!(before.ends_with("\ntrue"), "{before}");

        for rel in [
            "pg_class",
            "pg_namespace",
            "pg_attribute",
            "pg_attrdef",
            "pg_index",
            "pg_constraint",
            "pg_type",
            "pg_inherits",
            "pg_depend",
            "pg_sequence",
            "pg_proc",
            "pg_database",
        ] {
            db.exec(&format!("CREATE TABLE \"{shadow}\".{rel} (x int)"))
                .await;
        }
        for f in [
            "format_type(oid, integer)",
            "quote_ident(text)",
            "col_description(oid, integer)",
            "pg_get_indexdef(oid)",
            "pg_get_expr(pg_node_tree, oid)",
            "pg_table_is_visible(oid)",
        ] {
            let returns = if f.starts_with("pg_table_is_visible") {
                "boolean LANGUAGE sql AS 'SELECT false'"
            } else {
                "text LANGUAGE sql AS 'SELECT ''shadowed'''"
            };
            db.exec(&format!("CREATE FUNCTION \"{shadow}\".{f} RETURNS {returns}"))
                .await;
        }
        assert_eq!(read(&db, schema).await, before, "shadowed in {shadow}");

        // The session's temporary schema is searched first for relations when the path
        // does not name `pg_temp` (it does not here, nor by default).
        db.s.execute("CREATE TEMP TABLE pg_attribute (x int)")
            .await
            .unwrap();
        db.s.execute("CREATE TEMP TABLE pg_class (x int)")
            .await
            .unwrap();
        assert_eq!(read(&db, schema).await, before, "shadowed by temporary tables");

        // Issue #928: operators and type names resolve through the path too. Every binary
        // operator of `pg_catalog` gets a twin in the shadow schema, same name and argument
        // types (so it is found first and preferred), that answers the opposite (a boolean)
        // or NULL; and the type names the queries cast to become one-character domains
        // there (an explicit cast to `varchar(1)` truncates silently).
        db.exec(&format!(
            "DO $do$ DECLARE o record; BEGIN \
             FOR o IN SELECT p.oid, p.oprname, p.oprleft::pg_catalog.regtype AS l, \
               p.oprright::pg_catalog.regtype AS r, p.oprresult::pg_catalog.regtype AS res \
             FROM pg_catalog.pg_operator p \
             JOIN pg_catalog.pg_type lt ON lt.oid = p.oprleft \
             JOIN pg_catalog.pg_type rt ON rt.oid = p.oprright \
             JOIN pg_catalog.pg_type ot ON ot.oid = p.oprresult \
             WHERE p.oprnamespace = 'pg_catalog'::pg_catalog.regnamespace \
               AND lt.typtype <> 'p' AND rt.typtype <> 'p' AND ot.typtype <> 'p' LOOP \
               EXECUTE pg_catalog.format('CREATE FUNCTION %I.%I(%s, %s) RETURNS %s LANGUAGE sql AS %L', \
                 '{shadow}', 'op_' || o.oid, o.l, o.r, o.res, \
                 CASE WHEN o.res = 'pg_catalog.bool'::pg_catalog.regtype \
                 THEN pg_catalog.format('SELECT NOT ($1 OPERATOR(pg_catalog.%s) $2)', o.oprname) \
                 ELSE pg_catalog.format('SELECT NULL::%s', o.res) END); \
               EXECUTE pg_catalog.format('CREATE OPERATOR %I.%s (LEFTARG = %s, RIGHTARG = %s, FUNCTION = %I.%I)', \
                 '{shadow}', o.oprname, o.l, o.r, '{shadow}', 'op_' || o.oid); \
             END LOOP; END $do$"
        ))
        .await;
        for ty in [
            "text",
            "name",
            "\"char\"",
            "oid",
            "int2",
            "int4",
            "int8",
            "bool",
            "regclass",
            "regtype",
            "regproc",
            "regnamespace",
        ] {
            db.exec(&format!(
                "CREATE DOMAIN \"{shadow}\".{ty} AS pg_catalog.varchar(1)"
            ))
            .await;
        }
        // The server itself deparses a user's expression or type against the path: a
        // built-in operator or type that a shadow hides is written qualified (the right
        // SQL for that path). Only that difference is allowed.
        assert!(!before.contains("pg_catalog."), "{before}");
        let after = read(&db, schema).await;
        assert_eq!(
            unqualified_catalog(&after),
            before,
            "shadowed operators or types in {shadow}"
        );
    }
}

/// `text` without the qualification the deparser adds to a shadowed built-in:
/// `OPERATOR(pg_catalog.>)` → `>`, `pg_catalog.text` → `text`.
fn unqualified_catalog(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("OPERATOR(pg_catalog.") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + "OPERATOR(pg_catalog.".len()..];
        let end = tail.find(')').expect("closing parenthesis");
        out.push_str(&tail[..end]);
        rest = &tail[end + 1..];
    }
    out.push_str(rest);
    out.replace("pg_catalog.", "")
}
