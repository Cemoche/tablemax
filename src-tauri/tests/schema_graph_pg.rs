//! `Session::schema_graph` on PostgreSQL (ER diagrams, plan étape 1, Task 2).
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.
//! Every test creates its own schema (and role) under a unique name: the server is shared.

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::SeqCst;
use std::time::{Duration, Instant};

use common::{params_from_url, pg_urls, ssl, unique_schema};
use tablemax_lib::driver::graph::{GraphColumn, GraphLimits, GraphLink, GraphTable, SchemaGraph};
use tablemax_lib::driver::postgres::{ROLLBACK_ATTEMPTS, connect_postgres};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::value::CellValue;

/// Runs `sql` on a throwaway connection when dropped (cleanup even if an assertion fails).
struct Cleanup {
    params: ConnectParams,
    sql: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql = self.sql.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_postgres(&params).await {
                    for q in &sql {
                        let _ = s.execute(q).await;
                    }
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// One server with a fresh schema, first in the session's `search_path`.
struct Db {
    s: Arc<dyn Session>,
    /// Another connection, to look at `s` from outside.
    watch: Arc<dyn Session>,
    /// Backend pid of `s`.
    pid: String,
    schema: String,
    params: ConnectParams,
    cleanup: Cleanup,
}

/// `ident` as a quoted identifier.
fn q(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

async fn run(s: &Arc<dyn Session>, sql: &str) {
    s.execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {}", e.message));
}

async fn run_all(s: &Arc<dyn Session>, sql: &[&str]) {
    for one in sql {
        run(s, one).await;
    }
}

/// The first cell of the first row, as text.
async fn scalar(s: &Arc<dyn Session>, sql: &str) -> String {
    let out = s
        .execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {}", e.message));
    let rows = out.result.expect("a result set").rows;
    match rows.first().and_then(|r| r.first()) {
        Some(CellValue::Text(t)) => t.clone(),
        Some(CellValue::Int(i)) => i.to_string(),
        Some(CellValue::BigInt(i)) => i.clone(),
        Some(CellValue::Bool(b)) => b.to_string(),
        other => panic!("{sql}: unexpected cell {other:?}"),
    }
}

async fn open_named(url: &str, schema: String) -> Db {
    let params = params_from_url(url, DriverKind::Postgres);
    open_on(&params, params.clone(), schema).await
}

/// [`open_named`] with the session connected through `session` (the watch and the
/// cleanup connect through `params`).
async fn open_on(session: &ConnectParams, params: ConnectParams, schema: String) -> Db {
    let s = connect_postgres(session).await.unwrap();
    let watch = connect_postgres(&params).await.unwrap();
    let cleanup = Cleanup {
        params: params.clone(),
        sql: vec![format!("DROP SCHEMA IF EXISTS {} CASCADE", q(&schema))],
    };
    run(&s, &format!("CREATE SCHEMA {}", q(&schema))).await;
    run(&s, &format!("SET search_path TO {}", q(&schema))).await;
    let pid = scalar(&s, "SELECT pg_backend_pid()").await;
    Db {
        s,
        watch,
        pid,
        schema,
        params,
        cleanup,
    }
}

async fn open(url: &str) -> Db {
    open_named(url, unique_schema()).await
}

impl Db {
    async fn graph(&self) -> SchemaGraph {
        self.s
            .schema_graph(Some(&self.schema))
            .await
            .unwrap_or_else(|e| panic!("schema_graph: {:?} {}", e.kind, e.message))
    }

    /// The read under `limits` (`Session::schema_graph_limited`, a test-only path).
    async fn graph_within(&self, limits: GraphLimits) -> Result<SchemaGraph, AppError> {
        self.s
            .schema_graph_limited(Some(&self.schema), limits)
            .await
            .0
    }

    /// `pg_stat_activity.state` of the session: `idle` when no transaction is open.
    async fn state(&self) -> String {
        scalar(
            &self.watch,
            &format!(
                "SELECT state FROM pg_stat_activity WHERE pid = {}",
                self.pid
            ),
        )
        .await
    }

    /// The session's `search_path` and `statement_timeout`.
    async fn settings(&self) -> (String, String) {
        (
            scalar(&self.s, "SHOW search_path").await,
            scalar(&self.s, "SHOW statement_timeout").await,
        )
    }

    /// A second schema, dropped with the first.
    async fn other_schema(&mut self) -> String {
        let other = unique_schema();
        self.cleanup
            .sql
            .push(format!("DROP SCHEMA IF EXISTS {} CASCADE", q(&other)));
        run(&self.s, &format!("CREATE SCHEMA {}", q(&other))).await;
        other
    }

    async fn close(self) {
        let _ = self.s.close().await;
        let _ = self.watch.close().await;
    }
}

fn table<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphTable {
    g.tables
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("table {name:?} missing in {:?}", table_names(g)))
}

fn table_names(g: &SchemaGraph) -> Vec<&str> {
    g.tables.iter().map(|t| t.name.as_str()).collect()
}

fn col(name: &str, type_name: &str, nullable: bool) -> GraphColumn {
    GraphColumn {
        name: name.into(),
        type_name: type_name.into(),
        nullable,
    }
}

fn v(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// A link inside the schema read, with the default actions.
fn link(
    name: &str,
    table: &str,
    columns: &[&str],
    ref_table: &str,
    ref_columns: &[&str],
) -> GraphLink {
    GraphLink {
        name: name.into(),
        table: table.into(),
        columns: v(columns),
        ref_schema: None,
        ref_table: ref_table.into(),
        ref_columns: v(ref_columns),
        on_update: "NO ACTION".into(),
        on_delete: "NO ACTION".into(),
    }
}

fn types(t: &GraphTable) -> Vec<(&str, &str)> {
    t.columns
        .iter()
        .map(|c| (c.name.as_str(), c.type_name.as_str()))
        .collect()
}

/// Tables wide enough for the column read to take far longer than a millisecond.
async fn create_wide_tables(s: &Arc<dyn Session>) {
    run(
        s,
        "DO $$ DECLARE cols text; BEGIN \
           SELECT string_agg(format('c%s integer', g), ', ') INTO cols \
             FROM generate_series(1, 400) g; \
           FOR i IN 1..40 LOOP \
             EXECUTE format('CREATE TABLE wide_%s (%s)', i, cols); \
           END LOOP; \
         END $$",
    )
    .await;
}

#[tokio::test]
async fn reads_tables_columns_keys_and_links() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE customers (id integer PRIMARY KEY, \
                 email varchar(120) NOT NULL UNIQUE, name text)",
                "CREATE TABLE products (id bigint PRIMARY KEY, sku text NOT NULL, \
                 price numeric(10,2))",
                "CREATE TABLE orders (id integer PRIMARY KEY, \
                 customer_id integer NOT NULL REFERENCES customers (id) ON DELETE CASCADE, \
                 placed_at timestamptz NOT NULL DEFAULT now(), \
                 paid boolean NOT NULL DEFAULT false)",
                "CREATE TABLE order_items (\
                 order_id integer NOT NULL REFERENCES orders (id) ON DELETE CASCADE, \
                 product_id bigint NOT NULL REFERENCES products (id) \
                   ON UPDATE CASCADE ON DELETE RESTRICT, \
                 qty integer NOT NULL, PRIMARY KEY (order_id, product_id))",
                "CREATE TABLE addresses (id integer PRIMARY KEY, \
                 customer_id integer UNIQUE REFERENCES customers (id) ON DELETE SET NULL, \
                 city text)",
                "CREATE TABLE employees (id integer PRIMARY KEY, \
                 manager_id integer REFERENCES employees (id) ON DELETE SET DEFAULT, \
                 name text NOT NULL)",
                "CREATE VIEW paid_orders AS SELECT id FROM orders WHERE paid",
                "CREATE MATERIALIZED VIEW order_counts AS \
                 SELECT customer_id, count(*) AS n FROM orders GROUP BY customer_id",
                "CREATE SEQUENCE ticket_numbers",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(g.schema, db.schema);
        assert!(g.notes.is_empty());
        // Tables only, sorted by name: no view, materialized view, sequence or index.
        assert_eq!(
            table_names(&g),
            [
                "addresses",
                "customers",
                "employees",
                "order_items",
                "orders",
                "products"
            ]
        );

        let customers = table(&g, "customers");
        assert_eq!(
            customers.columns,
            [
                col("id", "integer", false),
                col("email", "character varying(120)", false),
                col("name", "text", true),
            ]
        );
        assert_eq!(customers.primary_key, v(&["id"]));
        assert_eq!(customers.unique_keys, [v(&["email"])]);

        assert_eq!(
            table(&g, "orders").columns,
            [
                col("id", "integer", false),
                col("customer_id", "integer", false),
                col("placed_at", "timestamp with time zone", false),
                col("paid", "boolean", false),
            ]
        );
        assert_eq!(
            table(&g, "products").columns,
            [
                col("id", "bigint", false),
                col("sku", "text", false),
                col("price", "numeric(10,2)", true),
            ]
        );
        let items = table(&g, "order_items");
        assert_eq!(items.primary_key, v(&["order_id", "product_id"]));
        assert!(items.unique_keys.is_empty());
        let addresses = table(&g, "addresses");
        assert_eq!(addresses.columns[1], col("customer_id", "integer", true));
        assert_eq!(addresses.unique_keys, [v(&["customer_id"])]);

        // Sorted by table, then name; the schema read is never named.
        assert_eq!(
            g.links,
            [
                GraphLink {
                    on_delete: "SET NULL".into(),
                    ..link(
                        "addresses_customer_id_fkey",
                        "addresses",
                        &["customer_id"],
                        "customers",
                        &["id"]
                    )
                },
                GraphLink {
                    on_delete: "SET DEFAULT".into(),
                    ..link(
                        "employees_manager_id_fkey",
                        "employees",
                        &["manager_id"],
                        "employees",
                        &["id"]
                    )
                },
                GraphLink {
                    on_delete: "CASCADE".into(),
                    ..link(
                        "order_items_order_id_fkey",
                        "order_items",
                        &["order_id"],
                        "orders",
                        &["id"]
                    )
                },
                GraphLink {
                    on_update: "CASCADE".into(),
                    on_delete: "RESTRICT".into(),
                    ..link(
                        "order_items_product_id_fkey",
                        "order_items",
                        &["product_id"],
                        "products",
                        &["id"]
                    )
                },
                GraphLink {
                    on_delete: "CASCADE".into(),
                    ..link(
                        "orders_customer_id_fkey",
                        "orders",
                        &["customer_id"],
                        "customers",
                        &["id"]
                    )
                },
            ]
        );
        db.close().await;
    }
}

#[tokio::test]
async fn composite_fk_keeps_column_order() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                // Key orders that differ from the definition order, on both sides.
                "CREATE TABLE p (x integer, y integer, z integer, PRIMARY KEY (y, x))",
                "CREATE TABLE c (a integer, b integer, FOREIGN KEY (b, a) REFERENCES p (y, x))",
                "CREATE TABLE q3 (k1 integer, k2 integer, k3 integer, UNIQUE (k2, k3, k1))",
                "CREATE TABLE c3 (c1 integer, c2 integer, c3 integer, \
                 CONSTRAINT scrambled FOREIGN KEY (c3, c1, c2) REFERENCES q3 (k2, k3, k1))",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(table(&g, "p").primary_key, v(&["y", "x"]));
        assert_eq!(table(&g, "q3").unique_keys, [v(&["k2", "k3", "k1"])]);
        assert_eq!(
            g.links,
            [
                link("c_b_a_fkey", "c", &["b", "a"], "p", &["y", "x"]),
                link(
                    "scrambled",
                    "c3",
                    &["c3", "c1", "c2"],
                    "q3",
                    &["k2", "k3", "k1"]
                ),
            ]
        );
        db.close().await;
    }
}

#[tokio::test]
async fn cross_schema_link_names_the_other_schema() {
    for url in pg_urls() {
        let mut db = open(&url).await;
        let other = db.other_schema().await;
        let (here, there) = (q(&db.schema), q(&other));
        run_all(
            &db.s,
            &[
                &format!("CREATE TABLE {there}.accounts (id integer PRIMARY KEY, label text)"),
                &format!(
                    "CREATE TABLE {here}.local (id integer PRIMARY KEY, \
                     account_id integer REFERENCES {there}.accounts (id) ON DELETE CASCADE)"
                ),
                // The same table name in both schemas: the reference stays the other one.
                &format!("CREATE TABLE {here}.accounts (id integer PRIMARY KEY)"),
                &format!(
                    "CREATE TABLE {there}.inbound (id integer PRIMARY KEY, \
                     local_id integer REFERENCES {here}.local (id))"
                ),
            ],
        )
        .await;
        let g = db.graph().await;
        // The other schema's table is not read: named by the link only.
        assert_eq!(table_names(&g), ["accounts", "local"]);
        assert_eq!(table(&g, "accounts").columns, [col("id", "integer", false)]);
        assert_eq!(
            g.links,
            [GraphLink {
                ref_schema: Some(other.clone()),
                on_delete: "CASCADE".into(),
                ..link(
                    "local_account_id_fkey",
                    "local",
                    &["account_id"],
                    "accounts",
                    &["id"]
                )
            }]
        );
        // Seen from the other side: its own link out, nothing of the links coming in.
        let g = db.s.schema_graph(Some(&other)).await.unwrap();
        assert_eq!(g.schema, other);
        assert_eq!(table_names(&g), ["accounts", "inbound"]);
        assert_eq!(
            g.links,
            [GraphLink {
                ref_schema: Some(db.schema.clone()),
                ..link(
                    "inbound_local_id_fkey",
                    "inbound",
                    &["local_id"],
                    "local",
                    &["id"]
                )
            }]
        );
        db.close().await;
    }
}

#[tokio::test]
async fn partitions_are_folded_into_their_parent() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE customers (id integer PRIMARY KEY)",
                "CREATE TABLE events (id integer NOT NULL, \
                 customer_id integer REFERENCES customers (id), day date NOT NULL, \
                 PRIMARY KEY (id, day)) PARTITION BY RANGE (day)",
                "CREATE TABLE events_2025 PARTITION OF events \
                 FOR VALUES FROM ('2025-01-01') TO ('2026-01-01')",
                "CREATE TABLE events_2026 PARTITION OF events \
                 FOR VALUES FROM ('2026-01-01') TO ('2027-01-01')",
                "CREATE TABLE event_notes (id integer PRIMARY KEY, event_id integer, \
                 event_day date, FOREIGN KEY (event_id, event_day) REFERENCES events (id, day))",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(table_names(&g), ["customers", "event_notes", "events"]);
        let events = table(&g, "events");
        assert_eq!(
            events.columns,
            [
                col("id", "integer", false),
                col("customer_id", "integer", true),
                col("day", "date", false),
            ]
        );
        assert_eq!(events.primary_key, v(&["id", "day"]));
        // Neither the partitions' copies of the key out of `events` nor the per-partition
        // rows of the key into it.
        assert_eq!(
            g.links,
            [
                link(
                    "event_notes_event_id_event_day_fkey",
                    "event_notes",
                    &["event_id", "event_day"],
                    "events",
                    &["id", "day"]
                ),
                link(
                    "events_customer_id_fkey",
                    "events",
                    &["customer_id"],
                    "customers",
                    &["id"]
                ),
            ]
        );
        db.close().await;
    }
}

/// A key that names a partition as its target (two levels down here) is drawn to the
/// partitioned table, the only one of them in the graph.
#[tokio::test]
async fn link_to_a_partition_points_at_the_partitioned_table() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE m (id integer NOT NULL, day date NOT NULL, PRIMARY KEY (id, day)) \
                 PARTITION BY RANGE (day)",
                "CREATE TABLE m_2026 PARTITION OF m \
                 FOR VALUES FROM ('2026-01-01') TO ('2027-01-01') PARTITION BY RANGE (id)",
                "CREATE TABLE m_2026_low PARTITION OF m_2026 FOR VALUES FROM (0) TO (1000)",
                "CREATE TABLE notes (id integer PRIMARY KEY, m_id integer, m_day date, \
                 CONSTRAINT to_leaf FOREIGN KEY (m_id, m_day) REFERENCES m_2026_low (id, day), \
                 CONSTRAINT to_middle FOREIGN KEY (m_id, m_day) REFERENCES m_2026 (id, day), \
                 CONSTRAINT to_root FOREIGN KEY (m_id, m_day) REFERENCES m (id, day))",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(table_names(&g), ["m", "notes"]);
        let to_m = |name: &str| link(name, "notes", &["m_id", "m_day"], "m", &["id", "day"]);
        assert_eq!(
            g.links,
            [to_m("to_leaf"), to_m("to_middle"), to_m("to_root")]
        );
        db.close().await;
    }
}

/// Old-style inheritance is not partitioning: the child is a table of its own, with the
/// columns it inherits and none of the parent's keys.
#[tokio::test]
async fn inheritance_children_are_ordinary_tables() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE owners (id integer PRIMARY KEY)",
                "CREATE TABLE base (id integer NOT NULL PRIMARY KEY, \
                 owner_id integer REFERENCES owners (id), label text)",
                "CREATE TABLE child (extra integer) INHERITS (base)",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(table_names(&g), ["base", "child", "owners"]);
        let child = table(&g, "child");
        assert_eq!(
            child.columns,
            [
                col("id", "integer", false),
                col("owner_id", "integer", true),
                col("label", "text", true),
                col("extra", "integer", true),
            ]
        );
        assert!(child.primary_key.is_empty());
        assert_eq!(
            g.links,
            [link(
                "base_owner_id_fkey",
                "base",
                &["owner_id"],
                "owners",
                &["id"]
            )]
        );
        db.close().await;
    }
}

#[tokio::test]
async fn unique_index_counts_but_partial_and_expression_do_not() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE u (id integer PRIMARY KEY, a integer, b integer, c text, \
                 d integer, e integer)",
                "CREATE UNIQUE INDEX u_b_a ON u (b, a)",
                "CREATE UNIQUE INDEX u_partial ON u (c) WHERE c IS NOT NULL",
                "CREATE UNIQUE INDEX u_expression ON u (lower(c))",
                "CREATE UNIQUE INDEX u_mixed ON u (a, (e + 1))",
                // Unique on `d` alone: the INCLUDE column is not part of the key.
                "CREATE UNIQUE INDEX u_include ON u (d) INCLUDE (e)",
                "CREATE INDEX u_plain ON u (e)",
                "ALTER TABLE u ADD CONSTRAINT u_e_d UNIQUE (e, d)",
                // The primary key again, and a key already known in another order.
                "CREATE UNIQUE INDEX u_id_again ON u (id)",
                "CREATE UNIQUE INDEX u_a_b ON u (a, b)",
                "CREATE TABLE no_key (x integer, y integer)",
            ],
        )
        .await;
        let g = db.graph().await;
        let u = table(&g, "u");
        assert_eq!(u.primary_key, v(&["id"]));
        let mut keys = u.unique_keys.clone();
        keys.sort();
        assert_eq!(keys, [v(&["b", "a"]), v(&["d"]), v(&["e", "d"])]);
        let none = table(&g, "no_key");
        assert!(none.primary_key.is_empty() && none.unique_keys.is_empty());
        db.close().await;
    }
}

#[tokio::test]
async fn odd_names() {
    for url in pg_urls() {
        let db = open(&url).await;
        // 63 bytes, the longest name the server keeps.
        let long = format!("{}x", "é".repeat(31));
        assert_eq!(long.len(), 63);
        run_all(
            &db.s,
            &[
                "CREATE TABLE \"we\"\"ird\" (\"co\"\"l\" integer PRIMARY KEY, \
                 \"line\nbreak\" text, \"semi;colon--\" text, \"$1\" text, \"per%cent\" text, \
                 \"back\\slash\" text, \"'single'\" text)",
                "CREATE TABLE \"Ünï code <&>\" (\"clé\" integer PRIMARY KEY, \
                 \"we\"\"ird id\" integer, \
                 CONSTRAINT \"fk \"\"q\"\" 'x'\n<b>\" FOREIGN KEY (\"we\"\"ird id\") \
                 REFERENCES \"we\"\"ird\" (\"co\"\"l\"))",
                "CREATE TABLE \"__proto__\" (\"constructor\" integer PRIMARY KEY, \
                 \"toString\" text, \"hasOwnProperty\" text)",
                // Names that differ only by case are different tables and columns.
                "CREATE TABLE orders (id integer PRIMARY KEY, \"ID\" integer)",
                "CREATE TABLE \"Orders\" (id integer PRIMARY KEY, \
                 lower_id integer REFERENCES orders (id))",
                "CREATE TABLE \"ORDERS\" (id integer PRIMARY KEY, \
                 mixed_id integer REFERENCES \"Orders\" (id))",
                &format!(
                    "CREATE TABLE {l} ({l} integer PRIMARY KEY, \
                     CONSTRAINT {l} FOREIGN KEY ({l}) REFERENCES \"__proto__\" (\"constructor\"))",
                    l = q(&long)
                ),
            ],
        )
        .await;
        let g = db.graph().await;
        let mut expected = vec![
            "ORDERS",
            "Orders",
            "__proto__",
            "orders",
            "we\"ird",
            "Ünï code <&>",
            long.as_str(),
        ];
        expected.sort();
        assert_eq!(table_names(&g), expected);
        assert_eq!(
            types(table(&g, "we\"ird")),
            [
                ("co\"l", "integer"),
                ("line\nbreak", "text"),
                ("semi;colon--", "text"),
                ("$1", "text"),
                ("per%cent", "text"),
                ("back\\slash", "text"),
                ("'single'", "text"),
            ]
        );
        assert_eq!(table(&g, "we\"ird").primary_key, v(&["co\"l"]));
        assert_eq!(
            types(table(&g, "__proto__")),
            [
                ("constructor", "integer"),
                ("toString", "text"),
                ("hasOwnProperty", "text")
            ]
        );
        assert_eq!(
            types(table(&g, "orders")),
            [("id", "integer"), ("ID", "integer")]
        );
        let mut links = vec![
            link(
                "ORDERS_mixed_id_fkey",
                "ORDERS",
                &["mixed_id"],
                "Orders",
                &["id"],
            ),
            link(
                "Orders_lower_id_fkey",
                "Orders",
                &["lower_id"],
                "orders",
                &["id"],
            ),
            link(
                "fk \"q\" 'x'\n<b>",
                "Ünï code <&>",
                &["we\"ird id"],
                "we\"ird",
                &["co\"l"],
            ),
            link(
                &long,
                &long,
                &[long.as_str()],
                "__proto__",
                &["constructor"],
            ),
        ];
        links.sort_by(|a, b| a.table.cmp(&b.table).then_with(|| a.name.cmp(&b.name)));
        assert_eq!(g.links, links);
        db.close().await;
    }
}

/// The schema name is a bound value: quotes, a newline, a comment and SQL in it name a
/// schema, exactly, and nothing else.
#[tokio::test]
async fn schema_name_is_bound_never_spliced() {
    for url in pg_urls() {
        let name = format!("{} \"q\" 'x'\n;--$1%", unique_schema());
        assert!(name.len() <= 63);
        let db = open_named(&url, name.clone()).await;
        run_all(
            &db.s,
            &[
                "CREATE TYPE mood AS ENUM ('ok')",
                "CREATE TABLE t (id integer PRIMARY KEY, m mood, ms mood[])",
                "CREATE TABLE r (id integer PRIMARY KEY, t_id integer REFERENCES t (id))",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(g.schema, name);
        assert_eq!(table_names(&g), ["r", "t"]);
        // The schema's own types lose its prefix, however the schema is spelled.
        assert_eq!(
            types(table(&g, "t")),
            [("id", "integer"), ("m", "mood"), ("ms", "mood[]")]
        );
        assert_eq!(g.links, [link("r_t_id_fkey", "r", &["t_id"], "t", &["id"])]);

        // Close spellings are other schemas: no pattern, no case folding, no trimming.
        for near in [
            name.to_uppercase(),
            name.replace('%', "_"),
            format!("{name} "),
            name.replace('\n', " "),
            format!("\"{name}\""),
        ] {
            let err = db.s.schema_graph(Some(&near)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{near:?}: {}", err.message);
        }
        db.close().await;
    }
}

#[tokio::test]
async fn empty_schema_gives_an_empty_graph() {
    for url in pg_urls() {
        let db = open(&url).await;
        // Things that are not tables do not count.
        run_all(
            &db.s,
            &[
                "CREATE VIEW only_view AS SELECT 1 AS one",
                "CREATE SEQUENCE only_sequence",
                "CREATE TYPE only_type AS ENUM ('a')",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(g.schema, db.schema);
        assert!(g.tables.is_empty() && g.links.is_empty() && g.notes.is_empty());
        db.close().await;
    }
}

#[tokio::test]
async fn unknown_schema_is_not_found() {
    for url in pg_urls() {
        let db = open(&url).await;
        let missing = unique_schema();
        let err = db.s.schema_graph(Some(&missing)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(err.message, format!("schema {missing} not found"));
        for name in [
            "",
            "%",
            "publi_",
            "PUBLIC",
            "public'; DROP SCHEMA public CASCADE; --",
            "public\" OR \"1\"=\"1",
            "$1",
        ] {
            let err = db.s.schema_graph(Some(name)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{name:?}: {}", err.message);
        }
        // Nothing is left open by a refusal, and the session still reads.
        assert_eq!(db.state().await, "idle");
        assert!(db.graph().await.tables.is_empty());
        db.close().await;
    }
}

/// No schema given: the session's current schema, which is `public` under the server's
/// default `search_path` when no schema bears the role's name.
#[tokio::test]
async fn default_schema_is_public() {
    for url in pg_urls() {
        let db = open(&url).await;
        let plain = connect_postgres(&db.params).await.unwrap();
        assert_eq!(
            scalar(&plain, "SHOW search_path").await,
            "\"$user\", public"
        );
        let g = plain.schema_graph(None).await.unwrap();
        assert_eq!(g.schema, "public");
        assert_eq!(g, plain.schema_graph(Some("public")).await.unwrap());
        let _ = plain.close().await;
        db.close().await;
    }
}

/// No schema given: resolved as the server resolves an unqualified name, through the
/// session's `search_path` (the first schema that exists and that the role may use), not
/// a fixed `public`.
#[tokio::test]
async fn default_schema_follows_the_search_path() {
    for url in pg_urls() {
        let mut db = open(&url).await;
        run(&db.s, "CREATE TABLE here (id integer PRIMARY KEY)").await;
        // The session of `open`: the test schema alone.
        let g = db.s.schema_graph(None).await.unwrap();
        assert_eq!(g.schema, db.schema);
        assert_eq!(table_names(&g), ["here"]);
        // A schema of the path that does not exist is skipped.
        run(
            &db.s,
            &format!(
                "SET search_path TO {}, {}, public",
                q(&unique_schema()),
                q(&db.schema)
            ),
        )
        .await;
        assert_eq!(db.s.schema_graph(None).await.unwrap().schema, db.schema);

        // The server's default path, `"$user", public`, for a role that has a schema of
        // its own name: that schema comes first.
        let role = format!("r_{}", unique_schema());
        let password = unique_schema();
        db.cleanup
            .sql
            .push(format!("DROP SCHEMA IF EXISTS {} CASCADE", q(&role)));
        db.cleanup
            .sql
            .push(format!("DROP ROLE IF EXISTS {}", q(&role)));
        run_all(
            &db.s,
            &[
                &format!("CREATE ROLE {} LOGIN PASSWORD '{password}'", q(&role)),
                &format!("CREATE SCHEMA {r} AUTHORIZATION {r}", r = q(&role)),
                &format!("CREATE TABLE {}.mine (id integer PRIMARY KEY)", q(&role)),
            ],
        )
        .await;
        let mut params = db.params.clone();
        params.user = role.clone();
        params.password = Some(password);
        let own = connect_postgres(&params).await.unwrap();
        assert_eq!(scalar(&own, "SHOW search_path").await, "\"$user\", public");
        let g = own.schema_graph(None).await.unwrap();
        assert_eq!(g.schema, role);
        assert_eq!(table_names(&g), ["mine"]);
        // A schema the role may not use is skipped, as the server skips it: the test
        // schema first in the path, without USAGE on it, still gives the role's own.
        run(
            &own,
            &format!("SET search_path TO {}, \"$user\"", q(&db.schema)),
        )
        .await;
        assert_eq!(own.schema_graph(None).await.unwrap().schema, role);
        let _ = own.close().await;

        // No usable schema in the path: nothing to default to. A named schema still reads.
        run(&db.s, "SET search_path TO ''").await;
        let err = db.s.schema_graph(None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
        assert_eq!(err.message, "no default schema on this session");
        assert_eq!(table_names(&db.graph().await), ["here"]);
        assert_eq!(db.state().await, "idle");
        db.close().await;
    }
}

#[tokio::test]
async fn cap_is_checked_before_reading_columns() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE a (id integer PRIMARY KEY)",
                "CREATE TABLE b (id integer PRIMARY KEY)",
                "CREATE TABLE c (id integer PRIMARY KEY) PARTITION BY RANGE (id)",
                // Partitions and views are not counted.
                "CREATE TABLE c_1 PARTITION OF c FOR VALUES FROM (0) TO (10)",
                "CREATE TABLE c_2 PARTITION OF c FOR VALUES FROM (10) TO (20)",
                "CREATE VIEW w AS SELECT id FROM a",
            ],
        )
        .await;
        let three = GraphLimits {
            tables: 3,
            ..GraphLimits::DEFAULT
        };
        assert_eq!(
            table_names(&db.graph_within(three).await.unwrap()),
            ["a", "b", "c"]
        );

        run(&db.s, "CREATE TABLE d (id integer PRIMARY KEY)").await;
        // Any column read would be refused as one too many: the table count answers first.
        let err = db
            .graph_within(GraphLimits {
                columns: 0,
                ..three
            })
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            format!(
                "schema {} has more than 3 tables; diagrams show up to 3",
                db.schema
            )
        );
        assert_eq!(db.state().await, "idle");

        assert_eq!(db.graph().await.tables.len(), 4);
        db.close().await;
    }
}

/// The reads after the count are bounded too. The wire type cannot mark a partial graph,
/// so one row too many refuses the schema instead of drawing part of it.
#[tokio::test]
async fn row_limits_refuse_the_schema_instead_of_truncating() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE a (id integer PRIMARY KEY, x integer UNIQUE, y integer)",
                "CREATE TABLE b (id integer PRIMARY KEY, a_id integer REFERENCES a (id), \
                 a_x integer REFERENCES a (x))",
            ],
        )
        .await;
        // 6 columns, 3 key columns (2 primary keys and `UNIQUE (x)`), 2 foreign keys of
        // one column each.
        let roomy = GraphLimits {
            columns: 6,
            key_columns: 3,
            links: 2,
            link_columns: 2,
            ..GraphLimits::DEFAULT
        };
        let g = db.graph_within(roomy).await.unwrap();
        assert_eq!((g.tables.len(), g.links.len()), (2, 2));

        for (limits, what) in [
            (
                GraphLimits {
                    columns: 5,
                    ..roomy
                },
                "5 columns",
            ),
            (
                GraphLimits {
                    key_columns: 2,
                    ..roomy
                },
                "2 key columns",
            ),
            (GraphLimits { links: 1, ..roomy }, "1 foreign keys"),
            (
                GraphLimits {
                    link_columns: 1,
                    ..roomy
                },
                "1 foreign key columns",
            ),
        ] {
            let err = db.graph_within(limits).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{what}: {}", err.message);
            assert!(
                err.message
                    .starts_with(&format!("schema {} has more than {what};", db.schema)),
                "{what}: {}",
                err.message
            );
            // The transaction of the refused read is over.
            assert_eq!(db.state().await, "idle", "{what}");
        }
        assert_eq!(db.graph().await, g);
        db.close().await;
    }
}

#[tokio::test]
async fn reads_three_hundred_tables() {
    for url in pg_urls() {
        let db = open(&url).await;
        run(
            &db.s,
            "DO $$ BEGIN \
               EXECUTE 'CREATE TABLE t000 (id integer PRIMARY KEY, prev_id integer)'; \
               FOR i IN 1..299 LOOP \
                 EXECUTE format( \
                   'CREATE TABLE %I (id integer PRIMARY KEY, prev_id integer REFERENCES %I (id))', \
                   't' || to_char(i, 'FM000'), 't' || to_char(i - 1, 'FM000')); \
               END LOOP; \
             END $$",
        )
        .await;
        let start = Instant::now();
        let g = db.graph().await;
        let took = start.elapsed();
        assert!(took < Duration::from_secs(10), "took {took:?}");
        assert_eq!(g.tables.len(), 300);
        assert_eq!(g.links.len(), 299);
        for (i, t) in g.tables.iter().enumerate() {
            assert_eq!(t.name, format!("t{i:03}"));
            assert_eq!(
                t.columns,
                [col("id", "integer", false), col("prev_id", "integer", true)]
            );
            assert_eq!(t.primary_key, v(&["id"]));
        }
        for (i, l) in g.links.iter().enumerate() {
            let (from, to) = (format!("t{:03}", i + 1), format!("t{i:03}"));
            assert_eq!(
                *l,
                link(
                    &format!("{from}_prev_id_fkey"),
                    &from,
                    &["prev_id"],
                    &to,
                    &["id"]
                )
            );
        }
        db.close().await;
    }
}

#[tokio::test]
async fn self_references_and_several_links_between_two_tables() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE people (id integer PRIMARY KEY, \
                 boss_id integer REFERENCES people (id), \
                 mentor_id integer REFERENCES people (id))",
                "CREATE TABLE messages (id integer PRIMARY KEY, \
                 sender_id integer NOT NULL REFERENCES people (id), \
                 recipient_id integer NOT NULL REFERENCES people (id) ON DELETE CASCADE, \
                 CONSTRAINT \"reviewed by\" FOREIGN KEY (id) REFERENCES people (id) \
                   DEFERRABLE INITIALLY DEFERRED)",
            ],
        )
        .await;
        let g = db.graph().await;
        assert_eq!(
            g.links,
            [
                GraphLink {
                    on_delete: "CASCADE".into(),
                    ..link(
                        "messages_recipient_id_fkey",
                        "messages",
                        &["recipient_id"],
                        "people",
                        &["id"]
                    )
                },
                link(
                    "messages_sender_id_fkey",
                    "messages",
                    &["sender_id"],
                    "people",
                    &["id"]
                ),
                link("reviewed by", "messages", &["id"], "people", &["id"]),
                link(
                    "people_boss_id_fkey",
                    "people",
                    &["boss_id"],
                    "people",
                    &["id"]
                ),
                link(
                    "people_mentor_id_fkey",
                    "people",
                    &["mentor_id"],
                    "people",
                    &["id"]
                ),
            ]
        );
        db.close().await;
    }
}

/// Type names do not depend on the session's `search_path`: built-in types bare, the
/// schema's own types without its prefix, the others with their schema. Dropped columns
/// are gone.
#[tokio::test]
async fn types_are_named_relative_to_the_schema_read() {
    for url in pg_urls() {
        let mut db = open(&url).await;
        let other = db.other_schema().await;
        run_all(
            &db.s,
            &[
                "CREATE TYPE mood AS ENUM ('ok')",
                "CREATE TYPE \"Odd Type\" AS ENUM ('x')",
                "CREATE DOMAIN positive AS integer CHECK (VALUE > 0)",
                &format!("CREATE TYPE {}.rating AS ENUM ('a')", q(&other)),
                &format!(
                    "CREATE TABLE typed (a mood, b mood[], c \"Odd Type\" NOT NULL, d positive, \
                     e {o}.rating, f varchar(20)[], g numeric(12,3), \
                     h timestamp(3) with time zone, i integer, j bit varying(5), k \"char\", \
                     l interval day to second, m {o}.rating[])",
                    o = q(&other)
                ),
                "ALTER TABLE typed DROP COLUMN i",
            ],
        )
        .await;
        let expected = [
            ("a", "mood".to_string()),
            ("b", "mood[]".to_string()),
            ("c", "\"Odd Type\"".to_string()),
            ("d", "positive".to_string()),
            ("e", format!("{other}.rating")),
            ("f", "character varying(20)[]".to_string()),
            ("g", "numeric(12,3)".to_string()),
            ("h", "timestamp(3) with time zone".to_string()),
            ("j", "bit varying(5)".to_string()),
            ("k", "\"char\"".to_string()),
            ("l", "interval day to second".to_string()),
            ("m", format!("{other}.rating[]")),
        ];
        let expected: Vec<(&str, &str)> = expected.iter().map(|(n, t)| (*n, t.as_str())).collect();
        // The same under any search_path of the session.
        for path in [
            q(&db.schema),
            format!("{}, {}", q(&other), q(&db.schema)),
            "pg_catalog".to_string(),
        ] {
            run(&db.s, &format!("SET search_path TO {path}")).await;
            let g = db.graph().await;
            assert_eq!(types(table(&g, "typed")), expected, "search_path {path}");
            assert!(!table(&g, "typed").columns[2].nullable);
        }
        db.close().await;
    }
}

/// A schema placed before `pg_catalog` in the session's `search_path` (a database or role
/// setting can do it) holds a table named like a catalog and a function named like one
/// the read calls: the read names the catalog and pins its own `search_path`.
#[tokio::test]
async fn schema_objects_cannot_shadow_the_catalog() {
    for url in pg_urls() {
        let db = open(&url).await;
        let here = q(&db.schema);
        run_all(
            &db.s,
            &[
                &format!("CREATE TABLE {here}.pg_class (relname text PRIMARY KEY, relkind text)"),
                &format!("CREATE TABLE {here}.pg_namespace (nspname text, nspowner integer)"),
                &format!(
                    "CREATE FUNCTION {here}.format_type(oid, integer) RETURNS text \
                     LANGUAGE sql AS 'SELECT ''hijacked''::text'"
                ),
                &format!(
                    "CREATE FUNCTION {here}.quote_ident(text) RETURNS text \
                     LANGUAGE sql AS 'SELECT ''hijacked''::text'"
                ),
                &format!("SET search_path TO {here}, pg_catalog"),
            ],
        )
        .await;
        // The trap is armed: the session itself now calls the schema's function.
        assert_eq!(
            scalar(&db.s, "SELECT format_type(23, -1)").await,
            "hijacked"
        );
        let g = db.graph().await;
        assert_eq!(table_names(&g), ["pg_class", "pg_namespace"]);
        assert_eq!(
            types(table(&g, "pg_class")),
            [("relname", "text"), ("relkind", "text")]
        );
        assert_eq!(table(&g, "pg_class").primary_key, v(&["relname"]));
        // And the session's setting is back once the read is over.
        assert_eq!(
            scalar(&db.s, "SELECT format_type(23, -1)").await,
            "hijacked"
        );
        db.close().await;
    }
}

/// An account without any right on the schema reads the same graph as its owner, with no
/// error: the catalog is public, as in the sidebar. A table of a schema it cannot use is
/// still only named by the link, never read.
#[tokio::test]
async fn account_without_privileges_reads_the_graph_without_error() {
    for url in pg_urls() {
        let mut db = open(&url).await;
        let vault = db.other_schema().await;
        let role = format!("r_{}", unique_schema());
        let password = unique_schema();
        db.cleanup
            .sql
            .push(format!("DROP ROLE IF EXISTS {}", q(&role)));
        run_all(
            &db.s,
            &[
                &format!("CREATE ROLE {} LOGIN PASSWORD '{password}'", q(&role)),
                &format!(
                    "CREATE TABLE {}.keys (id integer PRIMARY KEY, secret text)",
                    q(&vault)
                ),
                "CREATE TABLE hidden (id integer PRIMARY KEY, note text)",
                &format!(
                    "CREATE TABLE shown (id integer PRIMARY KEY, \
                     hidden_id integer REFERENCES hidden (id), \
                     key_id integer REFERENCES {}.keys (id))",
                    q(&vault)
                ),
            ],
        )
        .await;
        let owner_view = db.graph().await;

        let mut params = db.params.clone();
        params.user = role.clone();
        params.password = Some(password);
        let low = connect_postgres(&params).await.unwrap();
        // The account really has nothing: not even the right to name the tables.
        for sql in [
            format!("SELECT id FROM {}.hidden", q(&db.schema)),
            format!("SELECT id FROM {}.shown", q(&db.schema)),
            format!("SELECT id FROM {}.keys", q(&vault)),
        ] {
            let err = low.execute(&sql).await.unwrap_err();
            assert!(
                err.message.contains("permission denied"),
                "{sql}: {}",
                err.message
            );
        }
        let g = low.schema_graph(Some(&db.schema)).await.unwrap();
        assert_eq!(g, owner_view);
        assert_eq!(table_names(&g), ["hidden", "shown"]);
        assert_eq!(
            g.links,
            [
                link(
                    "shown_hidden_id_fkey",
                    "shown",
                    &["hidden_id"],
                    "hidden",
                    &["id"]
                ),
                GraphLink {
                    ref_schema: Some(vault.clone()),
                    ..link("shown_key_id_fkey", "shown", &["key_id"], "keys", &["id"])
                },
            ]
        );
        // With one table granted, the graph is the same again: no error for the rest.
        run_all(
            &db.s,
            &[
                &format!("GRANT USAGE ON SCHEMA {} TO {}", q(&db.schema), q(&role)),
                &format!("GRANT SELECT ON {}.shown TO {}", q(&db.schema), q(&role)),
            ],
        )
        .await;
        assert_eq!(
            low.schema_graph(Some(&db.schema)).await.unwrap(),
            owner_view
        );
        let _ = low.close().await;
        db.close().await;
    }
}

/// The read opens no table: a table locked exclusively by another session (a long DDL
/// transaction) does not make the diagram wait.
#[tokio::test]
async fn read_does_not_wait_for_table_locks() {
    for url in pg_urls() {
        let db = open(&url).await;
        run_all(
            &db.s,
            &[
                "CREATE TABLE parent (id integer PRIMARY KEY)",
                "CREATE TABLE locked (id integer PRIMARY KEY, \
                 parent_id integer REFERENCES parent (id), label varchar(10))",
            ],
        )
        .await;
        run_all(
            &db.watch,
            &[
                "BEGIN",
                &format!(
                    "LOCK TABLE {}.locked IN ACCESS EXCLUSIVE MODE",
                    q(&db.schema)
                ),
            ],
        )
        .await;
        let g = tokio::time::timeout(Duration::from_secs(15), db.graph())
            .await
            .expect("the read waited for a table lock");
        run(&db.watch, "ROLLBACK").await;
        assert_eq!(
            table(&g, "locked").columns,
            [
                col("id", "integer", false),
                col("parent_id", "integer", true),
                col("label", "character varying(10)", true),
            ]
        );
        assert_eq!(
            g.links,
            [link(
                "locked_parent_id_fkey",
                "locked",
                &["parent_id"],
                "parent",
                &["id"]
            )]
        );
        db.close().await;
    }
}

/// The read's settings (statement timeout, search_path) end with its transaction.
#[tokio::test]
async fn session_settings_survive_the_read() {
    for url in pg_urls() {
        let db = open(&url).await;
        run(&db.s, "CREATE TABLE t (id integer PRIMARY KEY)").await;
        run(&db.s, "SET statement_timeout = '7s'").await;
        let before = db.settings().await;
        assert_eq!(before.1, "7s");
        assert_eq!(table_names(&db.graph().await), ["t"]);
        assert_eq!(db.settings().await, before);
        assert_eq!(db.state().await, "idle");
        // After a refused read too.
        let _ = db.s.schema_graph(Some(&unique_schema())).await.unwrap_err();
        assert_eq!(db.settings().await, before);
        db.close().await;
    }
}

/// The read's time limit (here 1 ms through the test-only path): past it the read fails
/// as a query error (not as a cancellation, and never as "current transaction is
/// aborted"), wherever it was noticed (this side's deadline before a statement, or the
/// server's statement timeout, which the read sets to the same limit), and leaves neither
/// a transaction nor its settings.
#[tokio::test]
async fn statement_timeout_bounds_the_read() {
    for url in pg_urls() {
        let db = open(&url).await;
        create_wide_tables(&db.s).await;
        let before = db.settings().await;
        let start = Instant::now();
        assert_eq!(db.graph().await.tables.len(), 40);
        eprintln!(
            "statement_timeout_bounds_the_read: an unbounded read took {:?}",
            start.elapsed()
        );

        let tiny = GraphLimits {
            time: Duration::from_millis(1),
            ..GraphLimits::DEFAULT
        };
        for round in 0..40 {
            let err = db.graph_within(tiny).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Query, "round {round}: {}", err.message);
            assert_eq!(
                err.message,
                format!("reading schema {} timed out", db.schema),
                "round {round}"
            );
            assert_eq!(db.state().await, "idle", "round {round}");
        }
        assert_eq!(db.settings().await, before);
        // The same session reads the same schema within the ordinary bound.
        let g = db.graph().await;
        assert_eq!(g.tables.len(), 40);
        assert_eq!(g.tables[0].columns.len(), 400);
        db.close().await;
    }
}

/// The read's 30 s never relax a stricter limit of the role or the database (here the
/// session's): the smaller one bounds the read. With 30 s this read would succeed.
/// Whatever statement the session's limit stops, the probe and `BEGIN` included, the
/// read reports a timeout. Nothing else runs on this session once its limit is set.
///
/// Here the server stops the read, never this side: the outcome does not depend on the
/// moment its 2 ms timer fires. The column statement sends 16,000 rows, which no server
/// does in 2 ms, so one statement at least is stopped; and each statement is one request
/// read to its end, so the server's error always comes back with the statement it
/// stopped. Repeated, since a timer that fired as a statement ended used to lose its
/// error.
#[tokio::test]
async fn stricter_session_timeout_is_kept() {
    for url in pg_urls() {
        let db = open(&url).await;
        create_wide_tables(&db.s).await;
        run(&db.s, "SET statement_timeout = 2").await;
        for round in 0..40 {
            let err = db.s.schema_graph(Some(&db.schema)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Query, "round {round}: {}", err.message);
            assert_eq!(
                err.message,
                format!("reading schema {} timed out", db.schema),
                "round {round}"
            );
            assert_eq!(db.state().await, "idle", "round {round}");
        }
        db.close().await;
    }
}

/// Cancelled at any point (before it starts, in a statement, between two, after the
/// end), the read ends as a success or as `Cancelled`, and the session is left idle,
/// with its settings, ready for the next read.
#[tokio::test]
async fn cancel_leaves_no_transaction_behind() {
    for url in pg_urls() {
        let db = open(&url).await;
        create_wide_tables(&db.s).await;
        let before = db.settings().await;
        let canceller = db.s.canceller();
        let mut cancelled = 0;
        for delay_ms in [0u64, 1, 3, 8, 20, 50] {
            let (s, schema) = (db.s.clone(), db.schema.clone());
            let mut task = tokio::spawn(async move { s.schema_graph(Some(&schema)).await });
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            let res = tokio::time::timeout(Duration::from_secs(60), async {
                loop {
                    let _ = canceller.cancel().await;
                    tokio::select! {
                        r = &mut task => break r.unwrap(),
                        _ = tokio::time::sleep(Duration::from_millis(4)) => {}
                    }
                }
            })
            .await
            .expect("the read did not end");
            match res {
                Ok(g) => assert_eq!(g.tables.len(), 40),
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
                    cancelled += 1;
                }
            }
            // A cancel request still on its way finds an idle session and does nothing.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert_eq!(db.state().await, "idle", "after a cancel at {delay_ms} ms");
        }
        eprintln!("cancel_leaves_no_transaction_behind: {cancelled} of 6 reads cancelled");
        assert_eq!(db.settings().await, before);
        assert_eq!(db.graph().await.tables.len(), 40);
        db.close().await;
    }
}

/// The statement a [`Refuser`] answers itself, as the server answers a statement that
/// a query-cancel interrupt reached (57014 "due to user request").
#[derive(Clone, Copy)]
enum Refused {
    /// `ROLLBACK`, inside the read's failed transaction (it stays open). On a busy server
    /// that happens to two `ROLLBACK`s in a row (#676): a request still on its way when
    /// the read's statement failed lands on the next statement, and the server signals
    /// the backend twice per request.
    Rollback,
    /// The read's first statement (its transaction probe), outside any transaction.
    /// PostgreSQL answers so when the session's own `statement_timeout` fires while the
    /// statement is parsed (#686): the timeout is re-armed for the statement and its
    /// "timed out" mark cleared, so the pending interrupt reads as a user's cancel.
    Probe,
    /// The message that opens the read's transaction, refused at its `BEGIN` (no
    /// transaction opened), as a statement timeout can be at its parse, like `Probe`.
    Begin,
}

impl Refused {
    /// The body of a simple query (`Q`) message this refusal answers.
    fn matches(self, body: &[u8]) -> bool {
        match self {
            Self::Rollback => body == b"ROLLBACK\0",
            Self::Probe => body.starts_with(b"SELECT pg_catalog.now() OPERATOR(pg_catalog.=)"),
            Self::Begin => body.starts_with(b"BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;"),
        }
    }

    /// The transaction status of the `ReadyForQuery` after the error.
    fn status(self) -> u8 {
        match self {
            Self::Rollback => b'E',
            Self::Probe | Self::Begin => b'I',
        }
    }
}

/// A relay to the server that answers the next `refuse` statements of one kind
/// ([`Refused`]) itself with the server's cancel reply, and passes everything else on:
/// what happens on a busy server once in a while, every time. Plain text only (TLS off).
struct Refuser {
    port: u16,
    refuse: Arc<AtomicUsize>,
    hold: Arc<Hold>,
    task: tokio::task::JoinHandle<()>,
}

/// When `held`, a refusal waits for `release` before it is written, after telling `seen`:
/// the test acts while the statement is, for the client, still running.
#[derive(Default)]
struct Hold {
    held: std::sync::atomic::AtomicBool,
    /// The refusal is worded as a statement timeout by a server whose `lc_messages` is not
    /// English (#717), instead of the English cancel.
    translated: std::sync::atomic::AtomicBool,
    seen: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Refuser {
    async fn start(server: &ConnectParams, what: Refused) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let refuse = Arc::new(AtomicUsize::new(0));
        let hold = Arc::new(Hold::default());
        let upstream = (server.host.clone(), server.port);
        let (left, holding) = (refuse.clone(), hold.clone());
        let task = tokio::spawn(async move {
            // The session's connection, then any cancel request: each relayed alike.
            while let Ok((client, _)) = listener.accept().await {
                let server = TcpStream::connect(upstream.clone()).await.unwrap();
                tokio::spawn(Self::relay(
                    client,
                    server,
                    what,
                    left.clone(),
                    holding.clone(),
                ));
            }
        });
        Self {
            port,
            refuse,
            hold,
            task,
        }
    }

    /// `server` with the relay's address, TLS off.
    fn params(&self, server: &ConnectParams) -> ConnectParams {
        ConnectParams {
            host: "127.0.0.1".into(),
            port: self.port,
            ssl: ssl(SslMode::Disable, None),
            ..server.clone()
        }
    }

    /// The next `n` statements of the relay's kind are refused.
    fn refuse(&self, n: usize) {
        self.refuse.store(n, SeqCst);
    }

    /// Refusals not used yet.
    fn left(&self) -> usize {
        self.refuse.load(SeqCst)
    }

    async fn relay(
        client: TcpStream,
        server: TcpStream,
        what: Refused,
        refuse: Arc<AtomicUsize>,
        hold: Arc<Hold>,
    ) {
        let (mut from_client, to_client) = client.into_split();
        let (mut from_server, mut to_server) = server.into_split();
        let to_client = Arc::new(tokio::sync::Mutex::new(to_client));
        let back = to_client.clone();
        // The server is silent whenever a refusal is written: in this test the read's
        // single-row responses are flushed whole at Sync, so the client sends its next
        // statement only after a complete response, and the relay relies on that (the
        // client library pipelines in general).
        tokio::spawn(async move {
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(n) = from_server.read(&mut buf).await {
                if n == 0 || back.lock().await.write_all(&buf[..n]).await.is_err() {
                    break;
                }
            }
            let _ = back.lock().await.shutdown().await;
        });
        // Startup packet: its length (itself included), then the body; no type byte.
        let Ok(len) = from_client.read_u32().await else {
            return;
        };
        let mut body = vec![0u8; len as usize - 4];
        if from_client.read_exact(&mut body).await.is_err() {
            return;
        }
        let _ = to_server.write_u32(len).await;
        let _ = to_server.write_all(&body).await;
        // Then messages: a type byte, a length (itself included), the body.
        while let Ok(kind) = from_client.read_u8().await {
            let Ok(len) = from_client.read_u32().await else {
                break;
            };
            let mut body = vec![0u8; len as usize - 4];
            if from_client.read_exact(&mut body).await.is_err() {
                break;
            }
            let refused = kind == b'Q'
                && what.matches(&body)
                && refuse
                    .fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                    .is_ok();
            if refused {
                if hold.held.load(SeqCst) {
                    hold.seen.notify_one();
                    hold.release.notified().await;
                }
                let _ = to_client
                    .lock()
                    .await
                    .write_all(&cancelled_reply(what.status(), hold.translated.load(SeqCst)))
                    .await;
                continue;
            }
            let mut msg = vec![kind];
            msg.extend_from_slice(&len.to_be_bytes());
            msg.extend_from_slice(&body);
            if to_server.write_all(&msg).await.is_err() {
                break;
            }
        }
        let _ = to_server.shutdown().await;
    }
}

impl Drop for Refuser {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What the server sends for a statement a query-cancel interrupt reached: `ErrorResponse`
/// 57014, then `ReadyForQuery` with the transaction `status` (`E`: a failed transaction,
/// `I`: none). `translated`: the French wording of a statement timeout (same code).
fn cancelled_reply(status: u8, translated: bool) -> Vec<u8> {
    let message = if translated {
        "annulation de la requête à cause du délai écoulé pour l'exécution de l'instruction"
    } else {
        "canceling statement due to user request"
    };
    let mut fields = Vec::new();
    for (code, value) in [
        (b'S', "ERROR"),
        (b'V', "ERROR"),
        (b'C', "57014"),
        (b'M', message),
    ] {
        fields.push(code);
        fields.extend_from_slice(value.as_bytes());
        fields.push(0);
    }
    fields.push(0);
    let mut reply = vec![b'E'];
    reply.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
    reply.extend_from_slice(&fields);
    reply.extend_from_slice(&[b'Z', 0, 0, 0, 5, status]);
    reply
}

/// A `ROLLBACK` refused as cancelled leaves the transaction open on a link that works:
/// the read sends it again and keeps the session (its backend, its settings), even when
/// late cancel requests refuse several in a row (#676). Only when every attempt is
/// refused does the connection go, so that the transaction never outlives the read.
#[tokio::test]
async fn cancelled_rollbacks_are_sent_again() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        let relay = Refuser::start(&params, Refused::Rollback).await;
        let db = open_on(&relay.params(&params), params, unique_schema()).await;
        run(&db.s, "CREATE TABLE t (id integer PRIMARY KEY)").await;
        let before = db.settings().await;
        // One table more than the read may count: it fails inside its transaction.
        let no_table = GraphLimits {
            tables: 0,
            ..GraphLimits::DEFAULT
        };

        for refused in [1, 2, ROLLBACK_ATTEMPTS - 1] {
            relay.refuse(refused);
            let err = db.graph_within(no_table).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
            assert_eq!(relay.left(), 0, "{refused} refused");
            assert!(!db.s.is_lost(), "{refused} refused");
            assert_eq!(db.state().await, "idle", "{refused} refused");
            assert_eq!(scalar(&db.s, "SELECT pg_backend_pid()").await, db.pid);
            assert_eq!(db.settings().await, before);
            assert_eq!(table_names(&db.graph().await), ["t"]);
        }

        // Every attempt refused: the connection goes, and the server ends the transaction.
        relay.refuse(ROLLBACK_ATTEMPTS + 1);
        let err = db.graph_within(no_table).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
        assert_eq!(relay.left(), 1, "one ROLLBACK per attempt");
        assert!(db.s.is_lost());
        let err = db.s.execute("SELECT 1").await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost, "{}", err.message);
        // Server side: the dropped session's backend is gone, so no transaction outlives
        // the call (polled, the backend exits just after the client closes).
        let mut gone = false;
        for _ in 0..100 {
            let rows = scalar(
                &db.watch,
                &format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {}", db.pid),
            )
            .await;
            if rows == "0" {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(gone, "backend {} still in pg_stat_activity after 5 s", db.pid);
        db.close().await;
    }
}

/// A read refused as cancelled although this side sent no cancel request was not
/// cancelled by anyone here: PostgreSQL reports its own statement timeout so when the
/// timeout fires while a statement is parsed (#686), and a request of an earlier call can
/// land late (#676). The read runs once more, on the same session. A cancel this side
/// asked for is never run again.
#[tokio::test]
async fn a_cancel_nobody_asked_for_runs_the_read_again() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        for what in [Refused::Probe, Refused::Begin] {
            let relay = Refuser::start(&params, what).await;
            let db = open_on(&relay.params(&params), params.clone(), unique_schema()).await;
            run(&db.s, "CREATE TABLE t (id integer PRIMARY KEY)").await;
            let before = db.settings().await;

            relay.refuse(1);
            let graph = db.s.schema_graph(Some(&db.schema)).await.unwrap();
            assert_eq!(table_names(&graph), ["t"]);
            assert_eq!(relay.left(), 0);
            assert!(!db.s.is_lost());
            assert_eq!(db.state().await, "idle");
            assert_eq!(scalar(&db.s, "SELECT pg_backend_pid()").await, db.pid);
            assert_eq!(db.settings().await, before);

            // Run again once, not more.
            relay.refuse(3);
            let err = db.s.schema_graph(Some(&db.schema)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Cancelled, "{}", err.message);
            assert_eq!(relay.left(), 1, "two attempts");
            assert_eq!(db.state().await, "idle");

            // A cancel asked for while the statement runs ends the read, at once.
            relay.refuse(1);
            relay.hold.held.store(true, SeqCst);
            let (s, schema) = (db.s.clone(), db.schema.clone());
            let read = tokio::spawn(async move { s.schema_graph(Some(&schema)).await });
            relay.hold.seen.notified().await;
            // Through the relay to the server, where the backend is idle: discarded there.
            db.s.canceller().cancel().await.unwrap();
            relay.hold.release.notify_one();
            let err = read.await.unwrap().unwrap_err();
            assert_eq!(err.kind, ErrorKind::Cancelled, "{}", err.message);
            assert_eq!(relay.left(), 0);
            relay.hold.held.store(false, SeqCst);
            assert_eq!(db.state().await, "idle");
            assert_eq!(table_names(&db.graph().await), ["t"]);
            db.close().await;
        }
    }
}

/// The session's own `statement_timeout` stops the read's probe or its BEGIN (both run
/// under it, before the read sets its own limit) on a server whose messages are not in
/// English (#717): the read reports a timeout, as with an English server, and is not run
/// again. The decision compares the time taken with the session's limit, never the words.
/// Before that limit, the same reply is a cancel nobody asked for (#686): run once more.
#[tokio::test]
async fn session_timeout_worded_in_another_language_is_a_timeout() {
    for url in pg_urls() {
        let params = params_from_url(&url, DriverKind::Postgres);
        for what in [Refused::Probe, Refused::Begin] {
            let relay = Refuser::start(&params, what).await;
            relay.hold.translated.store(true, SeqCst);
            let db = open_on(&relay.params(&params), params.clone(), unique_schema()).await;
            run(&db.s, "CREATE TABLE t (id integer PRIMARY KEY)").await;
            // Long enough for the read's statements on a loaded machine: they run under it.
            run(&db.s, "SET statement_timeout = '3s'").await;

            // Answered once the session's limit has passed, as the server would.
            relay.refuse(1);
            relay.hold.held.store(true, SeqCst);
            let (s, schema) = (db.s.clone(), db.schema.clone());
            let read = tokio::spawn(async move { s.schema_graph(Some(&schema)).await });
            relay.hold.seen.notified().await;
            tokio::time::sleep(Duration::from_millis(3200)).await;
            relay.hold.release.notify_one();
            let err = read.await.unwrap().unwrap_err();
            assert_eq!(err.kind, ErrorKind::Query, "{}", err.message);
            assert_eq!(err.message, format!("reading schema {} timed out", db.schema));
            assert_eq!(relay.left(), 0);
            relay.hold.held.store(false, SeqCst);
            assert_eq!(db.state().await, "idle");

            // Answered at once: not the session's timeout, the read runs again.
            relay.refuse(1);
            let graph = db.s.schema_graph(Some(&db.schema)).await.unwrap();
            assert_eq!(table_names(&graph), ["t"]);
            assert_eq!(relay.left(), 0);
            assert_eq!(db.state().await, "idle");
            db.close().await;
        }
    }
}

/// The session may be one where the user left a transaction open: the read never joins
/// it (its COMMIT would commit the user's work), and leaves it exactly as it was.
#[tokio::test]
async fn open_transaction_is_refused_and_left_alone() {
    for url in pg_urls() {
        let db = open(&url).await;
        run(&db.s, "CREATE TABLE t (id integer PRIMARY KEY)").await;
        let before = db.settings().await;

        run_all(&db.s, &["BEGIN", "CREATE TABLE made_in_tx (id integer)"]).await;
        let err = db.s.schema_graph(Some(&db.schema)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
        assert!(
            err.message.contains("transaction is open"),
            "{}",
            err.message
        );
        // Still open, not aborted, with what it did; its fate is the user's.
        assert_eq!(db.state().await, "idle in transaction");
        assert_eq!(scalar(&db.s, "SELECT count(*) FROM made_in_tx").await, "0");
        run(&db.s, "ROLLBACK").await;
        assert_eq!(table_names(&db.graph().await), ["t"]);

        // A transaction that did nothing yet is refused all the same.
        run(&db.s, "BEGIN").await;
        let err = db.s.schema_graph(Some(&db.schema)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
        assert_eq!(db.state().await, "idle in transaction");
        run(&db.s, "COMMIT").await;

        // A failed one stays failed: the read reports the server's refusal.
        run(&db.s, "BEGIN").await;
        assert!(db.s.execute("SELECT 1 / 0").await.is_err());
        let err = db.s.schema_graph(Some(&db.schema)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Query, "{}", err.message);
        assert_eq!(db.state().await, "idle in transaction (aborted)");
        run(&db.s, "ROLLBACK").await;

        assert_eq!(db.settings().await, before);
        assert_eq!(table_names(&db.graph().await), ["t"]);
        db.close().await;
    }
}
