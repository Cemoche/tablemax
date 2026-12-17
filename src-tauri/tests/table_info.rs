//! Table metadata (`Session::table_info`) and DDL (`Session::table_ddl`) on every engine.
//!
//! Each test builds its own schema (PostgreSQL schema, MySQL/MariaDB database, SQLite file)
//! with the same shape: `parent`, `"order"` (FK to parent, a tricky column name, a numeric
//! default, a comment, a generated column, a secondary index), `nokey`, `uniq` and the view
//! `v_order`. Schemas are dropped at the end, even when an assertion fails.

mod common;

use std::sync::Arc;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::meta::{ColumnInfo, TableInfo};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::{ConnectParams, DriverKind, ObjectKind, ObjectRef, Session};
use tablemax_lib::error::ErrorKind;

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

/// A session on a schema holding the fixture tables.
struct Fx {
    s: Arc<dyn Session>,
    schema: String,
    _cleanup: Option<Cleanup>,
    _dir: Option<tempfile::TempDir>,
}

impl Fx {
    fn obj(&self, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(self.schema.clone()),
            name: name.into(),
        }
    }

    async fn info(&self, name: &str) -> TableInfo {
        self.s
            .table_info(&self.obj(name))
            .await
            .unwrap_or_else(|e| panic!("table_info({name}): {e:?}"))
    }

    async fn ddl(&self, name: &str) -> String {
        self.s
            .table_ddl(&self.obj(name))
            .await
            .unwrap_or_else(|e| panic!("table_ddl({name}): {e:?}"))
    }

    async fn run(&self, sql: &str) {
        self.s
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    }
}

async fn pg_fixture(url: &str) -> Fx {
    let params = params_from_url(url, DriverKind::Postgres);
    let s = connect_postgres(&params).await.unwrap();
    let schema = unique_schema();
    let fx = Fx {
        s,
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
        }),
        _dir: None,
        schema: schema.clone(),
    };
    let q = format!("\"{schema}\"");
    for sql in [
        format!("CREATE SCHEMA {q}"),
        format!("CREATE TABLE {q}.parent (id serial PRIMARY KEY, code text UNIQUE NOT NULL)"),
        format!(
            "CREATE TABLE {q}.\"order\" (\
             id integer GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
             parent_id integer, \
             \"My \"\"Col\"\"\" text, \
             amount numeric(12,2) DEFAULT 0, \
             note text, \
             total numeric GENERATED ALWAYS AS (amount * 2) STORED, \
             CONSTRAINT order_parent_fk FOREIGN KEY (parent_id) REFERENCES {q}.parent(id) \
             ON DELETE CASCADE)"
        ),
        format!("CREATE INDEX order_note_idx ON {q}.\"order\" (note)"),
        format!("COMMENT ON COLUMN {q}.\"order\".note IS 'the note'"),
        format!("CREATE TABLE {q}.nokey (a int, b text)"),
        format!("CREATE TABLE {q}.uniq (a int NOT NULL, b int, UNIQUE (a))"),
        // Sorts before uniq_a_key but its column is nullable: never a row key.
        format!("CREATE UNIQUE INDEX a_b_uniq ON {q}.uniq (b)"),
        format!("CREATE VIEW {q}.v_order AS SELECT id, amount FROM {q}.\"order\""),
    ] {
        fx.run(&sql).await;
    }
    fx
}

async fn mysql_fixture(url: &str, kind: DriverKind) -> Fx {
    let params = params_from_url(url, kind);
    let s = connect_mysql(&params).await.unwrap();
    let schema = unique_schema();
    let fx = Fx {
        s,
        _cleanup: Some(Cleanup {
            params,
            sql: format!("DROP DATABASE IF EXISTS `{schema}`"),
        }),
        _dir: None,
        schema: schema.clone(),
    };
    let q = format!("`{schema}`");
    for sql in [
        format!("CREATE DATABASE {q}"),
        format!(
            "CREATE TABLE {q}.parent (id int AUTO_INCREMENT PRIMARY KEY, \
             code varchar(50) NOT NULL UNIQUE)"
        ),
        format!(
            "CREATE TABLE {q}.`order` (\
             id int AUTO_INCREMENT PRIMARY KEY, \
             parent_id int, \
             `My \"Col\"` text, \
             amount decimal(12,2) DEFAULT 0, \
             note text COMMENT 'the note', \
             total decimal(12,2) AS (amount * 2) VIRTUAL, \
             CONSTRAINT order_parent_fk FOREIGN KEY (parent_id) REFERENCES {q}.parent(id) \
             ON DELETE CASCADE)"
        ),
        format!("CREATE INDEX order_note_idx ON {q}.`order` (note(20))"),
        format!("CREATE TABLE {q}.nokey (a int, b text)"),
        format!(
            "CREATE TABLE {q}.uniq (a int NOT NULL, b int, UNIQUE KEY uniq_a (a), \
             UNIQUE KEY a_b_uniq (b))"
        ),
        format!("CREATE VIEW {q}.v_order AS SELECT id, amount FROM {q}.`order`"),
    ] {
        fx.run(&sql).await;
    }
    fx
}

async fn sqlite_fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    rusqlite::Connection::open(&path).unwrap();
    let s = connect_sqlite(&path).await.unwrap();
    let fx = Fx {
        s,
        schema: "main".into(),
        _cleanup: None,
        _dir: Some(dir),
    };
    for sql in [
        "CREATE TABLE parent (id INTEGER PRIMARY KEY AUTOINCREMENT, code TEXT UNIQUE NOT NULL)",
        "CREATE TABLE \"order\" (id INTEGER PRIMARY KEY, \
         parent_id INTEGER REFERENCES parent(id) ON DELETE CASCADE, \
         \"My \"\"Col\"\"\" TEXT, amount NUMERIC(12,2) DEFAULT 0, note TEXT, \
         total NUMERIC GENERATED ALWAYS AS (amount * 2) VIRTUAL)",
        "CREATE INDEX order_note_idx ON \"order\" (note)",
        "CREATE TRIGGER order_touch AFTER INSERT ON \"order\" BEGIN SELECT 1; END",
        "CREATE TABLE nokey (a INT, b TEXT)",
        "CREATE TABLE uniq (a INT NOT NULL, b INT, UNIQUE (a))",
        "CREATE UNIQUE INDEX a_b_uniq ON uniq (b)",
        "CREATE TABLE wr (k TEXT PRIMARY KEY, v TEXT) WITHOUT ROWID",
        "CREATE VIEW v_order AS SELECT id, amount FROM \"order\"",
    ] {
        fx.run(sql).await;
    }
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

fn col<'a>(info: &'a TableInfo, name: &str) -> &'a ColumnInfo {
    info.column(name)
        .unwrap_or_else(|| panic!("no column {name} in {:?}", info.columns))
}

fn names(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

// ---------------------------------------------------------------------------------------
// Shared assertions (engine differences passed in)
// ---------------------------------------------------------------------------------------

struct Expect {
    amount_type: &'static str,
    /// The type without its modifier (PostgreSQL); the full type elsewhere.
    amount_base: &'static str,
    amount_default: &'static str,
    /// Engines that keep column comments.
    comments: bool,
    fk_name: &'static str,
}

async fn check_columns(fx: &Fx, ex: &Expect) {
    let order = fx.info("order").await;
    assert_eq!(order.kind, ObjectKind::Table);
    assert_eq!(order.object, fx.obj("order"));
    let cols: Vec<&str> = order.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(
        cols,
        ["id", "parent_id", "My \"Col\"", "amount", "note", "total"]
    );

    let id = col(&order, "id");
    assert!(id.auto_increment, "{id:?}");
    assert!(!id.nullable && !id.generated, "{id:?}");

    let amount = col(&order, "amount");
    assert_eq!(amount.type_name, ex.amount_type);
    assert_eq!(amount.base_type, ex.amount_base);
    assert_eq!(col(&order, "note").base_type, col(&order, "note").type_name);
    assert!(amount.nullable);
    assert_eq!(amount.default.as_deref(), Some(ex.amount_default));
    assert!(!amount.auto_increment && !amount.generated);

    let total = col(&order, "total");
    assert!(total.generated, "{total:?}");
    assert_eq!(total.default, None);

    let tricky = col(&order, "My \"Col\"");
    assert!(tricky.nullable);
    assert_eq!(tricky.default, None);

    let note = col(&order, "note");
    let want = ex.comments.then(|| "the note".to_string());
    assert_eq!(note.comment, want);
    assert_eq!(col(&order, "parent_id").comment, None);

    let parent = fx.info("parent").await;
    assert!(col(&parent, "id").auto_increment);
    let code = col(&parent, "code");
    assert!(!code.nullable && !code.auto_increment);
}

async fn check_keys(fx: &Fx) {
    let order = fx.info("order").await;
    assert_eq!(names(&order.primary_key), ["id"]);
    assert_eq!(order.row_key, Some(vec!["id".to_string()]));
    assert!(order.editable());

    let uniq = fx.info("uniq").await;
    assert!(uniq.primary_key.is_empty());
    assert_eq!(uniq.row_key, Some(vec!["a".to_string()]));
    assert!(uniq.editable());

    let nokey = fx.info("nokey").await;
    assert!(nokey.primary_key.is_empty());
    assert_eq!(nokey.row_key, None);
    assert!(!nokey.editable());

    let view = fx.info("v_order").await;
    assert_eq!(view.kind, ObjectKind::View);
    assert!(!view.editable());
    assert!(!view.has_rowid);
    assert_eq!(view.columns.len(), 2);
}

async fn check_foreign_keys(fx: &Fx, ex: &Expect) {
    let order = fx.info("order").await;
    assert_eq!(order.foreign_keys.len(), 1, "{:?}", order.foreign_keys);
    let fk = &order.foreign_keys[0];
    assert_eq!(fk.name, ex.fk_name);
    assert_eq!(names(&fk.columns), ["parent_id"]);
    assert_eq!(fk.ref_schema.as_deref(), Some(fx.schema.as_str()));
    assert_eq!(fk.ref_table, "parent");
    assert_eq!(names(&fk.ref_columns), ["id"]);
    assert_eq!(fk.on_delete, "CASCADE");
    assert!(fx.info("parent").await.foreign_keys.is_empty());
}

async fn check_indexes(fx: &Fx) {
    let parent = fx.info("parent").await;
    let code = parent
        .indexes
        .iter()
        .find(|i| i.columns == ["code"])
        .unwrap_or_else(|| panic!("no index on code: {:?}", parent.indexes));
    assert!(code.unique && !code.primary, "{code:?}");
    let pk: Vec<_> = parent.indexes.iter().filter(|i| i.primary).collect();
    assert_eq!(pk.len(), 1, "{:?}", parent.indexes);
    assert_eq!(names(&pk[0].columns), ["id"]);
    assert!(pk[0].unique);

    let order = fx.info("order").await;
    let note = order
        .indexes
        .iter()
        .find(|i| i.name == "order_note_idx")
        .unwrap_or_else(|| panic!("no order_note_idx: {:?}", order.indexes));
    assert_eq!(names(&note.columns), ["note"]);
    assert!(!note.unique && !note.primary);
}

async fn check_missing(fx: &Fx) {
    let e = fx.s.table_info(&fx.obj("nope")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
    let e = fx.s.table_ddl(&fx.obj("nope")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
    let elsewhere = ObjectRef {
        schema: Some(unique_schema()),
        name: "order".into(),
    };
    let e = fx.s.table_info(&elsewhere).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
}

async fn check_view_ddl(fx: &Fx) {
    let ddl = fx.ddl("v_order").await;
    assert!(ddl.starts_with("CREATE"), "{ddl}");
    assert!(ddl.contains("VIEW"), "{ddl}");
}

// ---------------------------------------------------------------------------------------
// PostgreSQL
// ---------------------------------------------------------------------------------------

const PG: Expect = Expect {
    amount_type: "numeric(12,2)",
    amount_base: "numeric",
    amount_default: "0",
    comments: true,
    fk_name: "order_parent_fk",
};

#[tokio::test]
async fn pg_columns_types_and_flags() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        check_columns(&fx, &PG).await;
        let order = fx.info("order").await;
        assert_eq!(col(&order, "id").type_name, "integer");
        // Identity column: no stored default; serial: its nextval() default.
        assert_eq!(col(&order, "id").default, None);
        let parent = fx.info("parent").await;
        let serial = col(&parent, "id").default.clone().unwrap_or_default();
        assert!(serial.starts_with("nextval("), "{serial}");
        assert!(!order.has_rowid);
    }
}

#[tokio::test]
async fn pg_serial_ddl_replays_without_its_sequence() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        fx.run(&format!(
            "CREATE TABLE \"{}\".gap_serial (id serial PRIMARY KEY, big bigserial, \
             small smallserial, n int DEFAULT 7)",
            fx.schema
        ))
        .await;
        let ddl = fx.ddl("gap_serial").await;
        // A nextval() default names a sequence that a fresh schema does not have: the
        // columns are written as what created them.
        assert!(!ddl.contains("nextval("), "{ddl}");
        assert!(ddl.contains("id serial NOT NULL"), "{ddl}");
        assert!(ddl.contains("big bigserial NOT NULL"), "{ddl}");
        assert!(ddl.contains("small smallserial NOT NULL"), "{ddl}");
        assert!(ddl.contains("n integer DEFAULT 7"), "{ddl}");
    }
}

#[tokio::test]
async fn pg_primary_and_row_key() {
    for url in pg_urls() {
        check_keys(&pg_fixture(&url).await).await;
    }
}

#[tokio::test]
async fn pg_foreign_keys() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        check_foreign_keys(&fx, &PG).await;
        let fk = &fx.info("order").await.foreign_keys[0];
        assert_eq!(fk.on_update, "NO ACTION");
    }
}

#[tokio::test]
async fn pg_indexes() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        check_indexes(&fx).await;
        let order = fx.info("order").await;
        let note = order
            .indexes
            .iter()
            .find(|i| i.name == "order_note_idx")
            .unwrap();
        let def = note.definition.as_deref().unwrap_or_default();
        assert!(def.starts_with("CREATE INDEX order_note_idx"), "{def}");
        // Primary first, then by name.
        let parent = fx.info("parent").await;
        let listed: Vec<&str> = parent.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(listed, ["parent_pkey", "parent_code_key"]);
    }
}

#[tokio::test]
async fn pg_ddl_mentions_columns_and_constraints() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let ddl = fx.ddl("order").await;
        for want in [
            "CREATE TABLE",
            r#""My ""Col""" text"#,
            "GENERATED ALWAYS AS IDENTITY",
            "GENERATED ALWAYS AS ((amount * (2)::numeric)) STORED",
            "amount numeric(12,2) DEFAULT 0",
            "PRIMARY KEY (id)",
            "REFERENCES",
            "ON DELETE CASCADE",
            "CREATE INDEX order_note_idx",
            "COMMENT ON COLUMN",
            "'the note'",
        ] {
            assert!(ddl.contains(want), "missing {want:?} in:\n{ddl}");
        }
        // The index backing the primary key is part of its constraint, not repeated.
        assert!(!ddl.contains("CREATE UNIQUE INDEX order_pkey"), "{ddl}");
        let parent = fx.ddl("parent").await;
        assert!(parent.contains("UNIQUE (code)"), "{parent}");
        assert!(!parent.contains("CREATE UNIQUE INDEX"), "{parent}");
        check_view_ddl(&fx).await;
        assert!(fx.ddl("v_order").await.starts_with("CREATE VIEW"));
    }
}

#[tokio::test]
async fn pg_invalid_unique_index_is_never_a_row_key() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let q = format!("\"{}\"", fx.schema);
        assert_eq!(fx.info("uniq").await.row_key, Some(vec!["a".to_string()]));
        // What a failed CREATE UNIQUE INDEX CONCURRENTLY leaves behind: an index that
        // does not enforce uniqueness (the test user is a superuser).
        fx.run(&format!(
            "UPDATE pg_index SET indisvalid = false \
             WHERE indexrelid = '{q}.uniq_a_key'::regclass"
        ))
        .await;
        let uniq = fx.info("uniq").await;
        assert_eq!(uniq.row_key, None, "{:?}", uniq.indexes);
        assert!(!uniq.editable());
        // Still listed: it exists (and shows in the DDL).
        assert!(uniq.indexes.iter().any(|i| i.name == "uniq_a_key"));
    }
}

#[tokio::test]
async fn pg_missing_table_is_not_found() {
    for url in pg_urls() {
        check_missing(&pg_fixture(&url).await).await;
    }
}

/// A unique index that does not identify every row is never a row key (#52): a partial
/// one (unique on a subset of the rows) and one with an expression part, even when a
/// column happens to be named like the expression.
#[tokio::test]
async fn pg_partial_and_expression_unique_indexes_are_never_a_row_key() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let q = format!("\"{}\"", fx.schema);
        for sql in [
            format!(
                "CREATE TABLE {q}.pe (a int NOT NULL, code text NOT NULL, \
                 \"lower(code)\" text NOT NULL)"
            ),
            format!("CREATE UNIQUE INDEX pe_a_partial ON {q}.pe (a) WHERE a > 0"),
            format!("CREATE UNIQUE INDEX pe_lower ON {q}.pe (lower(code))"),
            format!("CREATE UNIQUE INDEX pe_mixed ON {q}.pe (a, lower(code))"),
        ] {
            fx.run(&sql).await;
        }
        let pe = fx.info("pe").await;
        assert_eq!(pe.row_key, None, "{:?}", pe.indexes);
        assert!(!pe.editable());
        // Still listed as they are.
        let index = |name: &str| {
            pe.indexes
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("no {name}: {:?}", pe.indexes))
        };
        assert!(index("pe_lower").unique);
        assert_eq!(names(&index("pe_lower").columns), ["lower(code)"]);
        assert_eq!(names(&index("pe_mixed").columns), ["a", "lower(code)"]);
        let partial = index("pe_a_partial");
        assert!(partial.unique);
        let def = partial.definition.as_deref().unwrap_or_default();
        assert!(def.ends_with("WHERE (a > 0)"), "{def}");
        // A plain unique index on NOT NULL columns is one.
        fx.run(&format!("CREATE UNIQUE INDEX pe_z_code ON {q}.pe (code)"))
            .await;
        assert_eq!(fx.info("pe").await.row_key, Some(vec!["code".to_string()]));
    }
}

/// `type_name` is `format_type` with the modifier, `base_type` without it (#52).
#[tokio::test]
async fn pg_type_names_of_arrays_enums_varchar_and_timestamptz() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let s = fx.schema.clone();
        let q = format!("\"{s}\"");
        fx.run(&format!("CREATE TYPE {q}.mood AS ENUM ('sad', 'ok')"))
            .await;
        fx.run(&format!(
            "CREATE TABLE {q}.typed (ints int[], tags varchar(20)[], grid int[][], \
             mood {q}.mood, moods {q}.mood[], name varchar(20), free varchar, \
             ts timestamptz, ts3 timestamptz(3), code char(3))"
        ))
        .await;
        let info = fx.info("typed").await;
        let got: Vec<(&str, &str, &str)> = info
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str(), c.base_type.as_str()))
            .collect();
        // The enum lives in a schema off the search path: qualified, as format_type says.
        let mood = format!("{s}.mood");
        let moods = format!("{s}.mood[]");
        assert_eq!(
            got,
            [
                ("ints", "integer[]", "integer[]"),
                ("tags", "character varying(20)[]", "character varying[]"),
                // PostgreSQL does not keep the number of dimensions.
                ("grid", "integer[]", "integer[]"),
                ("mood", mood.as_str(), mood.as_str()),
                ("moods", moods.as_str(), moods.as_str()),
                ("name", "character varying(20)", "character varying"),
                ("free", "character varying", "character varying"),
                ("ts", "timestamp with time zone", "timestamp with time zone"),
                (
                    "ts3",
                    "timestamp(3) with time zone",
                    "timestamp with time zone"
                ),
                ("code", "character(3)", "bpchar"),
            ]
        );
        assert!(info.columns.iter().all(|c| !c.binary && !c.generated));
    }
}

/// An unqualified name resolves like the server resolves it: the first schema of the
/// search path holding a relation of that name (#52), not `public`.
#[tokio::test]
async fn pg_unqualified_name_resolves_through_the_search_path() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let a = fx.schema.clone();
        let b = format!("{a}_b");
        let _drop_b = Cleanup {
            params: params_from_url(&url, DriverKind::Postgres),
            sql: format!("DROP SCHEMA IF EXISTS \"{b}\" CASCADE"),
        };
        for sql in [
            format!("CREATE SCHEMA \"{b}\""),
            format!("CREATE TABLE \"{a}\".dup (in_a int)"),
            format!("CREATE TABLE \"{b}\".dup (in_b int)"),
            format!("CREATE TABLE \"{a}\".only_a (x int)"),
            // A sequence earlier in the path hides a table of the same name further down.
            format!("CREATE SEQUENCE \"{b}\".hidden"),
            format!("CREATE TABLE \"{a}\".hidden (x int)"),
            format!("SET search_path TO \"{b}\", \"{a}\""),
        ] {
            fx.run(&sql).await;
        }
        let bare = |name: &str| ObjectRef {
            schema: None,
            name: name.into(),
        };
        let dup = fx.s.table_info(&bare("dup")).await.unwrap();
        assert_eq!(dup.object, fx_obj(&b, "dup"));
        assert_eq!(dup.columns[0].name, "in_b");
        let ddl = fx.s.table_ddl(&bare("dup")).await.unwrap();
        assert!(ddl.starts_with(&format!("CREATE TABLE {b}.dup")), "{ddl}");
        let only = fx.s.table_info(&bare("only_a")).await.unwrap();
        assert_eq!(only.object, fx_obj(&a, "only_a"));
        let e = fx.s.table_info(&bare("hidden")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");

        fx.run(&format!("SET search_path TO \"{a}\", \"{b}\""))
            .await;
        let dup = fx.s.table_info(&bare("dup")).await.unwrap();
        assert_eq!(dup.object, fx_obj(&a, "dup"));
        assert_eq!(dup.columns[0].name, "in_a");

        fx.run(&format!("SET search_path TO \"{b}\"")).await;
        let e = fx.s.table_info(&bare("only_a")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
        let e = fx.s.table_ddl(&bare("only_a")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
    }
}

fn fx_obj(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(schema.into()),
        name: name.into(),
    }
}

/// A materialized view's DDL lists its indexes after its query (#52).
#[tokio::test]
async fn pg_materialized_view_ddl_lists_its_indexes() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let s = fx.schema.clone();
        let q = format!("\"{s}\"");
        for sql in [
            format!("CREATE MATERIALIZED VIEW {q}.mv AS SELECT id, amount FROM {q}.\"order\""),
            format!("CREATE UNIQUE INDEX mv_id ON {q}.mv (id)"),
            format!("CREATE INDEX mv_amount ON {q}.mv (amount) WHERE amount > 0"),
        ] {
            fx.run(&sql).await;
        }
        let ddl = fx.ddl("mv").await;
        assert!(
            ddl.starts_with(&format!("CREATE MATERIALIZED VIEW {s}.mv AS")),
            "{ddl}"
        );
        let unique = format!("\n\nCREATE UNIQUE INDEX mv_id ON {s}.mv USING btree (id);");
        let partial = format!(
            "\n\nCREATE INDEX mv_amount ON {s}.mv USING btree (amount) WHERE (amount > (0)::numeric);"
        );
        // By name, after the query (which ends with its own `;`).
        let (at_partial, at_unique) = (ddl.find(&partial), ddl.find(&unique));
        assert!(at_partial.is_some() && at_unique.is_some(), "{ddl}");
        assert!(at_partial < at_unique, "{ddl}");
        assert!(ddl.ends_with(&unique[2..]), "{ddl}");

        let info = fx.info("mv").await;
        assert_eq!(info.kind, ObjectKind::View);
        let listed: Vec<&str> = info.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(listed, ["mv_amount", "mv_id"]);
        assert!(!info.editable());
        // A plain view has no index: its DDL is the query alone.
        assert!(fx.ddl("v_order").await.ends_with(';'));
    }
}

/// The major version of a `server_version()` such as `16.4 (Debian …)`.
fn pg_major(version: &str) -> u32 {
    version
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0)
}

/// PostgreSQL 18 virtual generated columns (#52): generated (never written by the grid),
/// no default, and `VIRTUAL` in the DDL. Skipped on an older server, which has none; the
/// DDL clause is also unit-tested in `driver::postgres`.
#[tokio::test]
async fn pg_virtual_generated_columns() {
    for url in pg_urls() {
        let fx = pg_fixture(&url).await;
        let version = fx.s.server_version();
        if pg_major(&version) < 18 {
            eprintln!("pg_virtual_generated_columns: skipped on PostgreSQL {version} (< 18)");
            continue;
        }
        let q = format!("\"{}\"", fx.schema);
        fx.run(&format!(
            "CREATE TABLE {q}.virt (id int PRIMARY KEY, a int, \
             twice int GENERATED ALWAYS AS (a * 2) VIRTUAL, \
             thrice int GENERATED ALWAYS AS (a * 3) STORED)"
        ))
        .await;
        let info = fx.info("virt").await;
        for name in ["twice", "thrice"] {
            let c = col(&info, name);
            assert!(c.generated && c.default.is_none(), "{c:?}");
        }
        let ddl = fx.ddl("virt").await;
        assert!(
            ddl.contains("twice integer GENERATED ALWAYS AS ((a * 2)) VIRTUAL"),
            "{ddl}"
        );
        assert!(
            ddl.contains("thrice integer GENERATED ALWAYS AS ((a * 3)) STORED"),
            "{ddl}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// MySQL / MariaDB
// ---------------------------------------------------------------------------------------

const MYSQL: Expect = Expect {
    amount_type: "decimal(12,2)",
    amount_base: "decimal(12,2)",
    amount_default: "0.00",
    comments: true,
    fk_name: "order_parent_fk",
};

#[tokio::test]
async fn mysql_columns_types_and_flags() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        check_columns(&fx, &MYSQL).await;
        let order = fx.info("order").await;
        // MySQL 8 prints `int`, MariaDB `int(11)`: read as `int` on both (#52).
        assert_eq!(col(&order, "id").type_name, "int", "{kind:?}");
        assert_eq!(col(&order, "id").default, None);
        assert!(!order.has_rowid);
    }
}

/// The same DDL reports the same defaults on MySQL and MariaDB: an SQL expression with
/// string literals quoted, no default (or DEFAULT NULL) as `None`.
#[tokio::test]
async fn mysql_defaults_are_normalised() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        fx.run(&format!(
            "CREATE TABLE `{}`.defaults (\
             quote varchar(20) DEFAULT 'it''s', \
             null_text varchar(20) DEFAULT 'NULL', \
             blank varchar(20) DEFAULT '', \
             backslash varchar(20) DEFAULT 'a\\\\b', \
             plain varchar(20), \
             explicit_null varchar(20) DEFAULT NULL, \
             required varchar(20) NOT NULL, \
             day date DEFAULT '2020-01-02', \
             choice enum('x','y') DEFAULT 'y', \
             n int DEFAULT -3, \
             f double DEFAULT 1.5, \
             flags bit(3) DEFAULT b'101', \
             ts timestamp NULL DEFAULT CURRENT_TIMESTAMP, \
             ts3 datetime(3) DEFAULT CURRENT_TIMESTAMP(3), \
             uid varchar(36) DEFAULT (uuid()), \
             doc json)",
            fx.schema
        ))
        .await;
        let info = fx.info("defaults").await;
        let got: Vec<(&str, Option<&str>)> = info
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.default.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("quote", Some("'it''s'")),
                ("null_text", Some("'NULL'")),
                ("blank", Some("''")),
                ("backslash", Some(r"'a\\b'")),
                ("plain", None),
                ("explicit_null", None),
                ("required", None),
                ("day", Some("'2020-01-02'")),
                ("choice", Some("'y'")),
                ("n", Some("-3")),
                ("f", Some("1.5")),
                ("flags", Some("b'101'")),
                ("ts", Some("CURRENT_TIMESTAMP")),
                ("ts3", Some("CURRENT_TIMESTAMP(3)")),
                ("uid", Some("uuid()")),
                ("doc", None),
            ],
            "{kind:?}"
        );
        // MariaDB stores JSON as LONGTEXT + CHECK json_valid: still reported as json.
        assert_eq!(col(&info, "doc").type_name, "json", "{kind:?}");
        assert!(
            info.columns
                .iter()
                .all(|c| !c.generated && !c.auto_increment)
        );
    }
}

#[tokio::test]
async fn mysql_primary_and_row_key() {
    for (url, kind) in mysql_targets() {
        check_keys(&mysql_fixture(&url, kind).await).await;
    }
}

#[tokio::test]
async fn mysql_foreign_keys() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        check_foreign_keys(&fx, &MYSQL).await;
        // Unspecified ON UPDATE: MySQL reports NO ACTION, MariaDB RESTRICT (the same
        // check in InnoDB): NO ACTION on both (#52).
        let fk = &fx.info("order").await.foreign_keys[0];
        assert_eq!(fk.on_update, "NO ACTION", "{kind:?}");
    }
}

#[tokio::test]
async fn mysql_indexes() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        check_indexes(&fx).await;
        let parent = fx.info("parent").await;
        let pk = parent.indexes.iter().find(|i| i.primary).unwrap();
        assert_eq!(pk.name, "PRIMARY");
    }
}

#[tokio::test]
async fn mysql_ddl_mentions_columns_and_constraints() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        let ddl = fx.ddl("order").await;
        for want in [
            "CREATE TABLE `order`",
            "`My \"Col\"` text",
            "REFERENCES `parent`",
            "ON DELETE CASCADE",
            "KEY `order_note_idx`",
            "COMMENT 'the note'",
        ] {
            assert!(ddl.contains(want), "{kind:?}: missing {want:?} in:\n{ddl}");
        }
        check_view_ddl(&fx).await;
    }
}

#[tokio::test]
async fn mysql_missing_table_is_not_found() {
    for (url, kind) in mysql_targets() {
        check_missing(&mysql_fixture(&url, kind).await).await;
    }
}

/// STORED and VIRTUAL generated columns (and MariaDB's PERSISTENT) are flagged, so the grid
/// never writes them (#52); an expression default or ON UPDATE is not a generated column.
#[tokio::test]
async fn mysql_stored_and_virtual_generated_columns() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        let persistent = if kind == DriverKind::MariaDb {
            ", p int AS (a + 4) PERSISTENT"
        } else {
            ""
        };
        fx.run(&format!(
            "CREATE TABLE `{}`.gen (id int PRIMARY KEY, a int, \
             s int AS (a + 1) STORED, v int AS (a + 2) VIRTUAL, \
             g int GENERATED ALWAYS AS (a + 3) STORED, \
             e int DEFAULT (abs(-5)), \
             ts timestamp NULL DEFAULT CURRENT_TIMESTAMP ON UPDATE CURRENT_TIMESTAMP{persistent})",
            fx.schema
        ))
        .await;
        let info = fx.info("gen").await;
        let generated: Vec<&str> = info
            .columns
            .iter()
            .filter(|c| c.generated)
            .map(|c| c.name.as_str())
            .collect();
        let want: &[&str] = if kind == DriverKind::MariaDb {
            &["s", "v", "g", "p"]
        } else {
            &["s", "v", "g"]
        };
        assert_eq!(generated, want, "{kind:?}");
        for name in want {
            let c = col(&info, name);
            assert!(c.default.is_none() && !c.auto_increment, "{kind:?}: {c:?}");
        }
        assert!(col(&info, "e").default.is_some(), "{kind:?}");
        assert!(info.editable());
    }
}

/// A MariaDB SEQUENCE is no table (#52): not found, like a PostgreSQL sequence (the object
/// list never shows it).
#[tokio::test]
async fn mariadb_sequence_is_not_a_table() {
    for (url, kind) in mysql_targets() {
        if kind != DriverKind::MariaDb {
            continue;
        }
        let fx = mysql_fixture(&url, kind).await;
        fx.run(&format!("CREATE SEQUENCE `{}`.seq", fx.schema))
            .await;
        let e = fx.s.table_info(&fx.obj("seq")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
        let e = fx.s.table_ddl(&fx.obj("seq")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{e:?}");
        let listed = fx.s.list_objects(Some(&fx.schema)).await.unwrap();
        assert!(listed.iter().all(|o| o.name != "seq"), "{listed:?}");
    }
}

/// Each index carries a definition read from the catalog (#52): `CREATE … INDEX` with its
/// key parts (prefix length, DESC, expression), method and visibility, `ADD PRIMARY KEY`
/// for the primary key; the index COMMENT is left out. Every definition is valid SQL: run on
/// a copy of the table without indexes, they rebuild the same indexes. An index with an
/// expression part is never a row key.
#[tokio::test]
async fn mysql_index_definitions() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        let s = fx.schema.clone();
        let mysql = kind == DriverKind::MySql;
        let t = format!("`{s}`.`ix`");
        let copy = format!("`{s}`.`ix_copy`");
        let columns = "id int NOT NULL, code varchar(40) NOT NULL, body text, \
                       `odd``name` int, g point NOT NULL";
        fx.run(&format!("CREATE TABLE {t} ({columns})")).await;
        fx.run(&format!("CREATE TABLE {copy} ({columns})")).await;
        let hidden = if mysql { "INVISIBLE" } else { "IGNORED" };
        let mut create = vec![
            format!("ALTER TABLE {t} ADD PRIMARY KEY (id)"),
            format!("CREATE UNIQUE INDEX ix_code ON {t} (code(10), id DESC)"),
            format!("CREATE INDEX ix_odd ON {t} (`odd``name`) COMMENT 'left out'"),
            format!("CREATE FULLTEXT INDEX ix_body ON {t} (body)"),
            // The server reports a prefix length (32) for a SPATIAL part, and refuses it back.
            format!("CREATE SPATIAL INDEX ix_g ON {t} (g)"),
            format!("CREATE INDEX ix_hidden ON {t} (code) {hidden}"),
        ];
        if mysql {
            // MySQL writes the literal's quotes as \' in STATISTICS.EXPRESSION.
            create.push(format!(
                "CREATE INDEX ix_concat ON {t} ((concat(code, 'it''s')))"
            ));
        }
        for sql in &create {
            fx.run(sql).await;
        }
        let info = fx.info("ix").await;
        let def = |name: &str| {
            info.indexes
                .iter()
                .find(|i| i.name == name)
                .unwrap_or_else(|| panic!("{kind:?}: no {name} in {:?}", info.indexes))
                .definition
                .clone()
                .unwrap_or_else(|| panic!("{kind:?}: {name} has no definition"))
        };
        for (name, want) in [
            (
                "PRIMARY",
                format!("ALTER TABLE {t} ADD PRIMARY KEY (`id`) USING BTREE"),
            ),
            (
                "ix_code",
                format!("CREATE UNIQUE INDEX `ix_code` ON {t} (`code`(10), `id` DESC) USING BTREE"),
            ),
            (
                "ix_odd",
                format!("CREATE INDEX `ix_odd` ON {t} (`odd``name`) USING BTREE"),
            ),
            (
                "ix_body",
                format!("CREATE FULLTEXT INDEX `ix_body` ON {t} (`body`)"),
            ),
            ("ix_g", format!("CREATE SPATIAL INDEX `ix_g` ON {t} (`g`)")),
            (
                "ix_hidden",
                format!("CREATE INDEX `ix_hidden` ON {t} (`code`) USING BTREE {hidden}"),
            ),
        ] {
            assert_eq!(def(name), want, "{kind:?}");
        }
        if mysql {
            let concat = def("ix_concat");
            assert!(
                concat.contains("'it''s'") || concat.contains(r"'it\'s'"),
                "{concat}"
            );
            assert!(!concat.contains(r"\'it"), "{concat}");
        }
        assert_eq!(info.row_key, Some(vec!["id".to_string()]));

        // Valid SQL that means the same index: run on the copy, the same indexes come back.
        for i in &info.indexes {
            let sql = def(&i.name).replace(&t, &copy);
            fx.s.execute(&sql)
                .await
                .unwrap_or_else(|e| panic!("{kind:?}: {sql}: {e:?}"));
        }
        let rebuilt = fx.info("ix_copy").await;
        let shape = |i: &tablemax_lib::driver::meta::IndexInfo, table: &str| {
            (
                i.name.clone(),
                i.columns.clone(),
                i.unique,
                i.primary,
                i.definition.clone().map(|d| d.replace(table, &t)),
            )
        };
        let want: Vec<_> = info.indexes.iter().map(|i| shape(i, &t)).collect();
        let got: Vec<_> = rebuilt.indexes.iter().map(|i| shape(i, &copy)).collect();
        assert_eq!(got, want, "{kind:?}");

        // Functional key parts: MySQL 8 only.
        if kind != DriverKind::MySql {
            continue;
        }
        fx.run(&format!(
            "CREATE TABLE `{s}`.fx (code varchar(10) NOT NULL, \
             `(lower(``code``))` varchar(10) NOT NULL)"
        ))
        .await;
        fx.run(&format!(
            "CREATE UNIQUE INDEX fx_lower ON `{s}`.fx ((lower(code)))"
        ))
        .await;
        let info = fx.info("fx").await;
        let lower = info.indexes.iter().find(|i| i.name == "fx_lower").unwrap();
        assert_eq!(names(&lower.columns), ["(lower(`code`))"]);
        assert_eq!(
            lower.definition.as_deref(),
            Some(
                format!(
                    "CREATE UNIQUE INDEX `fx_lower` ON `{s}`.`fx` ((lower(`code`))) USING BTREE"
                )
                .as_str()
            )
        );
        // The expression is no column, even one named like it.
        assert_eq!(info.row_key, None, "{:?}", info.indexes);
    }
}

/// The same DDL reads the same on MySQL and MariaDB (#52). Integer display widths are
/// dropped as MySQL 8.0.19+ does (`int(11)` → `int`), except a signed `tinyint(1)` (the
/// boolean convention) and ZEROFILL columns (the width pads the value); RESTRICT reads NO ACTION
/// (one immediate check in InnoDB, synonyms in MariaDB).
#[tokio::test]
async fn mysql_and_mariadb_report_the_same_actions_and_integer_types() {
    for (url, kind) in mysql_targets() {
        let fx = mysql_fixture(&url, kind).await;
        let q = format!("`{}`", fx.schema);
        fx.run(&format!(
            "CREATE TABLE {q}.ints (i int, i11 int(11), u int unsigned, u10 int(10) unsigned, \
             b bigint, b20 bigint(20) unsigned, s smallint(5), m mediumint, t tinyint, \
             t4 tinyint(4), flag tinyint(1), flag_u tinyint(1) unsigned, yes bool, \
             z int(5) zerofill, y year, bits bit(1), amount decimal(10,2), d double, f float)"
        ))
        .await;
        let info = fx.info("ints").await;
        let got: Vec<(&str, &str)> = info
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("i", "int"),
                ("i11", "int"),
                ("u", "int unsigned"),
                ("u10", "int unsigned"),
                ("b", "bigint"),
                ("b20", "bigint unsigned"),
                ("s", "smallint"),
                ("m", "mediumint"),
                ("t", "tinyint"),
                ("t4", "tinyint"),
                ("flag", "tinyint(1)"),
                // MySQL 8 keeps the boolean width only when signed.
                ("flag_u", "tinyint unsigned"),
                ("yes", "tinyint(1)"),
                ("z", "int(5) unsigned zerofill"),
                ("y", "year"),
                ("bits", "bit(1)"),
                ("amount", "decimal(10,2)"),
                ("d", "double"),
                ("f", "float"),
            ],
            "{kind:?}"
        );
        assert!(info.columns.iter().all(|c| c.base_type == c.type_name));
        let types = got;

        fx.run(&format!(
            "CREATE TABLE {q}.acts (id int PRIMARY KEY, p1 int, p2 int, p3 int, p4 int, p5 int, \
             CONSTRAINT f1_default FOREIGN KEY (p1) REFERENCES {q}.parent(id), \
             CONSTRAINT f2_restrict FOREIGN KEY (p2) REFERENCES {q}.parent(id) \
               ON DELETE RESTRICT ON UPDATE RESTRICT, \
             CONSTRAINT f3_no_action FOREIGN KEY (p3) REFERENCES {q}.parent(id) \
               ON DELETE NO ACTION ON UPDATE NO ACTION, \
             CONSTRAINT f4_cascade FOREIGN KEY (p4) REFERENCES {q}.parent(id) \
               ON DELETE CASCADE ON UPDATE CASCADE, \
             CONSTRAINT f5_set_null FOREIGN KEY (p5) REFERENCES {q}.parent(id) \
               ON DELETE SET NULL ON UPDATE SET NULL)"
        ))
        .await;
        let acts = fx.info("acts").await;
        let got: Vec<(&str, &str, &str)> = acts
            .foreign_keys
            .iter()
            .map(|f| (f.name.as_str(), f.on_update.as_str(), f.on_delete.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("f1_default", "NO ACTION", "NO ACTION"),
                ("f2_restrict", "NO ACTION", "NO ACTION"),
                ("f3_no_action", "NO ACTION", "NO ACTION"),
                ("f4_cascade", "CASCADE", "CASCADE"),
                ("f5_set_null", "SET NULL", "SET NULL"),
            ],
            "{kind:?}"
        );

        // The diagram reads them as the Structure view does.
        let graph = fx.s.schema_graph(Some(&fx.schema)).await.unwrap();
        let ints = graph.tables.iter().find(|t| t.name == "ints").unwrap();
        let drawn: Vec<(&str, &str)> = ints
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(drawn, types, "{kind:?}");
        let drawn: Vec<(&str, &str, &str)> = graph
            .links
            .iter()
            .filter(|l| l.table == "acts")
            .map(|l| (l.name.as_str(), l.on_update.as_str(), l.on_delete.as_str()))
            .collect();
        assert_eq!(drawn, got, "{kind:?}");
    }
}

// ---------------------------------------------------------------------------------------
// SQLite
// ---------------------------------------------------------------------------------------

const SQLITE: Expect = Expect {
    amount_type: "NUMERIC(12,2)",
    amount_base: "NUMERIC(12,2)",
    amount_default: "0",
    comments: false,
    // SQLite keeps no name for an unnamed foreign key: `<table>_<columns>_fkey`.
    fk_name: "order_parent_id_fkey",
};

#[tokio::test]
async fn sqlite_columns_types_and_flags() {
    let fx = sqlite_fixture().await;
    check_columns(&fx, &SQLITE).await;
    let order = fx.info("order").await;
    assert_eq!(col(&order, "id").type_name, "INTEGER");
    assert!(order.has_rowid);
    // A primary key that is not INTEGER is no rowid alias.
    let wr = fx.info("wr").await;
    assert!(!col(&wr, "k").auto_increment);
    assert!(!col(&wr, "k").nullable);
    assert!(!wr.has_rowid);
    // No schema given: `main`.
    let bare =
        fx.s.table_info(&ObjectRef {
            schema: None,
            name: "order".into(),
        })
        .await
        .unwrap();
    assert_eq!(bare.columns, order.columns);
}

#[tokio::test]
async fn sqlite_primary_and_row_key() {
    let fx = sqlite_fixture().await;
    check_keys(&fx).await;
    let wr = fx.info("wr").await;
    assert_eq!(wr.row_key, Some(vec!["k".to_string()]));
}

#[tokio::test]
async fn sqlite_foreign_keys() {
    let fx = sqlite_fixture().await;
    check_foreign_keys(&fx, &SQLITE).await;
    let fk = &fx.info("order").await.foreign_keys[0];
    assert_eq!(fk.on_update, "NO ACTION");
    // `REFERENCES parent` without columns targets the parent's primary key.
    fx.run("CREATE TABLE child (p INTEGER REFERENCES parent)")
        .await;
    let child = fx.info("child").await;
    assert_eq!(names(&child.foreign_keys[0].ref_columns), ["id"]);
}

#[tokio::test]
async fn sqlite_indexes() {
    let fx = sqlite_fixture().await;
    check_indexes(&fx).await;
    let order = fx.info("order").await;
    let note = order
        .indexes
        .iter()
        .find(|i| i.name == "order_note_idx")
        .unwrap();
    assert_eq!(
        note.definition.as_deref(),
        Some("CREATE INDEX order_note_idx ON \"order\" (note)")
    );
}

#[tokio::test]
async fn sqlite_ddl_mentions_columns_and_constraints() {
    let fx = sqlite_fixture().await;
    let ddl = fx.ddl("order").await;
    for want in [
        "CREATE TABLE \"order\"",
        r#""My ""Col""" TEXT"#,
        "REFERENCES parent(id) ON DELETE CASCADE",
        "CREATE INDEX order_note_idx",
        "CREATE TRIGGER order_touch",
    ] {
        assert!(ddl.contains(want), "missing {want:?} in:\n{ddl}");
    }
    check_view_ddl(&fx).await;
}

#[tokio::test]
async fn sqlite_missing_table_is_not_found() {
    check_missing(&sqlite_fixture().await).await;
}
