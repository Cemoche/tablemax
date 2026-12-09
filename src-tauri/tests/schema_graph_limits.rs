//! The limits of a schema graph read (`driver::graph::GraphLimits`), the same on every
//! engine: one scenario, run against PostgreSQL, MySQL, MariaDB (the test servers,
//! `TABLEMAX_TEST_PG_URLS` / `TABLEMAX_TEST_MYSQL_URLS`) and SQLite (a temp file). A cap
//! met exactly passes, one less refuses the schema with the same words and kind on every
//! engine; the name budget is exact; a read past its time is the same timeout; a cancel
//! ends it as `Cancelled`. No sleep, no wall-clock threshold: the bounds are shrunk
//! through the test-only `Session::schema_graph_limited`.
//!
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`. The servers are
//! shared: each engine reads a schema (database) of its own, `t_<random>`, dropped at the
//! end even when an assertion fails.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::graph::{self, GraphCap, GraphLimits, SchemaGraph};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
use tablemax_lib::error::{AppError, ErrorKind};

/// Runs `sql` on a throwaway connection when dropped (cleanup even if an assertion fails).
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
                let session = match params.kind {
                    DriverKind::Postgres => connect_postgres(&params).await,
                    _ => connect_mysql(&params).await,
                };
                if let Ok(s) = session {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// One engine under test, with a schema of its own that its session reads by default.
struct Engine {
    label: String,
    session: Arc<dyn Session>,
    schema: String,
    /// Drops the server schema at the end.
    _cleanup: Option<Cleanup>,
    /// Holds the SQLite file.
    _dir: Option<tempfile::TempDir>,
}

impl Engine {
    async fn run(&self, sql: &str) {
        self.session
            .execute(sql)
            .await
            .unwrap_or_else(|e| panic!("{}: {sql}: {e:?}", self.label));
    }

    /// The read under `limits`, and the bytes of text it charged.
    async fn read(&self, limits: GraphLimits) -> (Result<SchemaGraph, AppError>, usize) {
        self.session
            .schema_graph_limited(Some(&self.schema), limits)
            .await
    }

    async fn graph(&self) -> SchemaGraph {
        self.session
            .schema_graph(Some(&self.schema))
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", self.label))
    }

    /// `message` with this engine's schema name written `S`, to compare engines.
    fn generic(&self, message: &str) -> String {
        message.replace(&self.schema, "S")
    }
}

async fn postgres(url: &str) -> Engine {
    let params = params_from_url(url, DriverKind::Postgres);
    let session = connect_postgres(&params).await.unwrap();
    let schema = unique_schema();
    let cleanup = Cleanup {
        params,
        sql: format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    };
    let e = Engine {
        label: format!("PostgreSQL {}", session.server_version()),
        session,
        schema: schema.clone(),
        _cleanup: Some(cleanup),
        _dir: None,
    };
    e.run(&format!("CREATE SCHEMA \"{schema}\"")).await;
    e.run(&format!("SET search_path TO \"{schema}\"")).await;
    e
}

async fn mysql(url: &str, kind: DriverKind) -> Engine {
    let params = params_from_url(url, kind);
    let session = connect_mysql(&params).await.unwrap();
    let schema = unique_schema();
    let cleanup = Cleanup {
        params,
        sql: format!("DROP DATABASE IF EXISTS `{schema}`"),
    };
    let e = Engine {
        label: session.server_version(),
        session,
        schema: schema.clone(),
        _cleanup: Some(cleanup),
        _dir: None,
    };
    e.run(&format!("CREATE DATABASE `{schema}`")).await;
    e.run(&format!("USE `{schema}`")).await;
    e
}

async fn sqlite() -> Engine {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    rusqlite::Connection::open(&path).unwrap();
    Engine {
        label: "SQLite".into(),
        session: connect_sqlite(&path).await.unwrap(),
        schema: "main".into(),
        _cleanup: None,
        _dir: Some(dir),
    }
}

/// Every engine: each PostgreSQL server, MySQL then MariaDB, and SQLite.
async fn engines() -> Vec<Engine> {
    let mut out = Vec::new();
    for url in pg_urls() {
        out.push(postgres(&url).await);
    }
    for (i, url) in mysql_urls().into_iter().enumerate() {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        out.push(mysql(&url, kind).await);
    }
    out.push(sqlite().await);
    out
}

/// The same schema on every engine (SQL that all of them read alike): 2 tables of 3 and 4
/// columns, 4 key columns (the two primary keys and `UNIQUE (a, b)`), 2 foreign keys of 2
/// and 1 columns, and a view, which is no table of the graph.
const SCHEMA: [&str; 3] = [
    "CREATE TABLE p (id INT NOT NULL, a INT, b INT, PRIMARY KEY (id), UNIQUE (a, b))",
    "CREATE TABLE c (id INT NOT NULL, x INT, y INT, z INT, PRIMARY KEY (id), \
     CONSTRAINT c_p FOREIGN KEY (x, y) REFERENCES p (a, b), \
     CONSTRAINT c_z FOREIGN KEY (z) REFERENCES p (id))",
    "CREATE VIEW v AS SELECT id, a FROM p",
];

/// What [`SCHEMA`] uses of each cap, on every engine.
const USED: [(GraphCap, usize); 5] = [
    (GraphCap::Tables, 2),
    (GraphCap::Columns, 7),
    (GraphCap::KeyColumns, 4),
    (GraphCap::Links, 2),
    (GraphCap::LinkColumns, 3),
];

async fn with_schema(e: &Engine) -> SchemaGraph {
    for sql in SCHEMA {
        e.run(sql).await;
    }
    let g = e.graph().await;
    assert_eq!(g.tables.len(), 2, "{}", e.label);
    assert_eq!(g.links.len(), 2, "{}", e.label);
    g
}

/// The ordinary limits with `cap` set to `n`.
fn with_cap(cap: GraphCap, n: usize) -> GraphLimits {
    let mut l = GraphLimits::DEFAULT;
    match cap {
        GraphCap::Tables => l.tables = n,
        GraphCap::Columns => l.columns = n,
        GraphCap::KeyColumns => l.key_columns = n,
        GraphCap::Links => l.links = n,
        GraphCap::LinkColumns => l.link_columns = n,
        GraphCap::NameBytes => l.name_bytes = n,
    }
    l
}

/// Bytes of every text a graph holds (names, types, actions, notes).
fn graph_bytes(g: &SchemaGraph) -> usize {
    let sum = |names: &[String]| names.iter().map(String::len).sum::<usize>();
    let tables: usize = g
        .tables
        .iter()
        .map(|t| {
            let columns: usize = t
                .columns
                .iter()
                .map(|c| c.name.len() + c.type_name.len())
                .sum();
            let unique: usize = t.unique_keys.iter().flatten().map(String::len).sum();
            t.name.len() + columns + sum(&t.primary_key) + unique
        })
        .sum();
    let links: usize = g
        .links
        .iter()
        .map(|l| {
            l.name.len()
                + l.table.len()
                + l.ref_schema.as_ref().map_or(0, String::len)
                + l.ref_table.len()
                + sum(&l.columns)
                + sum(&l.ref_columns)
                + l.on_update.len()
                + l.on_delete.len()
        })
        .sum();
    tables + links
}

/// Each cap met exactly gives the whole graph; one less refuses the schema, whole, as
/// `Invalid`, in the same words on every engine.
#[tokio::test]
async fn each_cap_passes_at_its_bound_and_refuses_one_more() {
    let mut refusals: Vec<(String, Vec<String>)> = Vec::new();
    for e in engines().await {
        let whole = with_schema(&e).await;
        let mut said = Vec::new();
        for (cap, used) in USED {
            let (at, _) = e.read(with_cap(cap, used)).await;
            let at = at.unwrap_or_else(|err| panic!("{} at {cap:?} = {used}: {err:?}", e.label));
            assert_eq!(at, whole, "{} at {cap:?} = {used}", e.label);

            let (below, _) = e.read(with_cap(cap, used - 1)).await;
            let err = below.expect_err(&format!("{} under {cap:?}", e.label));
            assert_eq!(err.kind, ErrorKind::Invalid, "{}: {err:?}", e.label);
            assert_eq!(
                err.message,
                graph::too_large(&e.schema, cap, used - 1).message,
                "{}",
                e.label
            );
            said.push(e.generic(&err.message));
        }
        // The session reads whole after its refused reads.
        assert_eq!(e.graph().await, whole, "{}", e.label);
        refusals.push((e.label.clone(), said));
    }
    let (first, words) = &refusals[0];
    assert_eq!(
        words[0],
        "schema S has more than 1 tables; diagrams show up to 1"
    );
    for (label, said) in &refusals[1..] {
        assert_eq!(said, words, "{label} against {first}");
    }
}

/// Every byte of text the graph holds was charged before it was kept, the copies too:
/// the charge is at least what the graph holds, exactly the charge suffices, and one byte
/// less refuses the schema in the same words on every engine.
#[tokio::test]
async fn the_name_budget_is_exact() {
    for e in engines().await {
        with_schema(&e).await;
        let (g, charged) = e.read(GraphLimits::DEFAULT).await;
        let g = g.unwrap_or_else(|err| panic!("{}: {err:?}", e.label));
        assert!(
            charged >= graph_bytes(&g),
            "{}: {charged} charged for {}",
            e.label,
            graph_bytes(&g)
        );

        let (again, same) = e.read(with_cap(GraphCap::NameBytes, charged)).await;
        assert_eq!(again.unwrap(), g, "{}", e.label);
        assert_eq!(same, charged, "{}", e.label);

        let short = charged - 1;
        let (refused, held) = e.read(with_cap(GraphCap::NameBytes, short)).await;
        let err = refused.expect_err(&e.label);
        assert_eq!(err.kind, ErrorKind::Invalid, "{}: {err:?}", e.label);
        assert_eq!(
            e.generic(&err.message),
            format!("schema S has more than {short} bytes of names; diagrams show up to {short}"),
            "{}",
            e.label
        );
        assert!(held < charged, "{}: {held}", e.label);
        assert_eq!(e.graph().await, g, "{}", e.label);
    }
}

/// A read past its time is a timeout (`Query`, not `Cancelled`), in the same words on
/// every engine, noticed before any catalog statement starts; the session reads whole
/// afterwards.
#[tokio::test]
async fn a_read_past_its_time_is_the_same_timeout() {
    for e in engines().await {
        let whole = with_schema(&e).await;
        let none = GraphLimits {
            time: std::time::Duration::ZERO,
            ..GraphLimits::DEFAULT
        };
        let (out, _) = e.read(none).await;
        let err = out.expect_err(&e.label);
        assert_eq!(err.kind, ErrorKind::Query, "{}: {err:?}", e.label);
        assert_eq!(
            e.generic(&err.message),
            "reading schema S timed out",
            "{}",
            e.label
        );
        assert_eq!(e.graph().await, whole, "{}", e.label);
    }
}

/// An unknown schema is `NotFound`, in the same words on every engine.
#[tokio::test]
async fn an_unknown_schema_is_not_found() {
    for e in engines().await {
        let missing = unique_schema();
        let err = e
            .session
            .schema_graph(Some(&missing))
            .await
            .expect_err(&e.label);
        assert_eq!(err.kind, ErrorKind::NotFound, "{}: {err:?}", e.label);
        assert_eq!(
            err.message,
            format!("schema {missing} not found"),
            "{}",
            e.label
        );
    }
}

/// The driver's cancel (what `sql_cancel` sends, re-sent while the read runs, as the
/// manager does) ends a read as `Cancelled`, never as another error, and the session
/// reads whole afterwards. A cancel that falls between two statements may meet nothing,
/// so reads are repeated until one is hit (a bounded number of times).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_ends_the_read_as_cancelled() {
    for e in engines().await {
        let whole = with_schema(&e).await;
        let stop = Arc::new(AtomicBool::new(false));
        let spinner = {
            let (stop, canceller) = (stop.clone(), e.session.canceller());
            tokio::spawn(async move {
                while !stop.load(SeqCst) {
                    let _ = canceller.cancel().await;
                    tokio::task::yield_now().await;
                }
            })
        };
        let mut cancelled = false;
        for _ in 0..2000 {
            match e.session.schema_graph(Some(&e.schema)).await {
                Ok(g) => assert_eq!(g, whole, "{}", e.label),
                Err(err) => {
                    assert_eq!(err.kind, ErrorKind::Cancelled, "{}: {err:?}", e.label);
                    cancelled = true;
                    break;
                }
            }
        }
        stop.store(true, SeqCst);
        spinner.await.unwrap();
        assert!(cancelled, "{}: no read was cancelled", e.label);
        assert_eq!(e.graph().await, whole, "{}", e.label);
    }
}
