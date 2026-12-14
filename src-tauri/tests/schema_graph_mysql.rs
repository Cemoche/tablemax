//! Schema graph for ER diagrams on MySQL and MariaDB (`Session::schema_graph`): the tables
//! of one database with their columns, keys and foreign keys, read in four statements.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`. The servers are
//! shared with the tests running beside this one: every database and account made here has
//! a unique name and is dropped at the end, even when an assertion fails.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, unique_schema};
use tablemax_lib::driver::graph::{GraphColumn, GraphLimits, GraphLink, GraphTable, SchemaGraph};
use tablemax_lib::driver::mysql::{GRAPH_STATEMENTS, connect_mysql};
use tablemax_lib::driver::query::{SqlParam, Statement};
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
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
                if let Ok(s) = connect_mysql(&params).await {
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

/// One server under test (MySQL 8.4, then MariaDB 11.4), as root, with a fresh database
/// that is the session's current one.
struct Target {
    label: String,
    session: Arc<dyn Session>,
    params: ConnectParams,
    db: String,
    mariadb: bool,
    _cleanup: Cleanup,
}

impl Target {
    async fn run(&self, sql: &str) {
        run(&self.session, sql).await;
    }

    async fn graph(&self) -> SchemaGraph {
        self.session
            .schema_graph(Some(&self.db))
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", self.label))
    }

    /// The read under `limits` (`Session::schema_graph_limited`, a test-only path).
    async fn graph_within(&self, limits: GraphLimits) -> Result<SchemaGraph, AppError> {
        self.session
            .schema_graph_limited(Some(&self.db), limits)
            .await
            .0
    }

    /// `int` on both servers: MariaDB's display width (`int(11)`) is dropped, as in the
    /// Structure view (`mysql::integer_type`, #52).
    fn int(&self) -> &'static str {
        "int"
    }

    /// The rule a foreign key reads when the statement gave none: `NO ACTION` on both
    /// servers (MariaDB reports `RESTRICT`, the same check: `mysql::fk_action`, #52).
    fn default_rule(&self) -> &'static str {
        "NO ACTION"
    }
}

async fn run(s: &Arc<dyn Session>, sql: &str) {
    s.execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
}

/// Root connect parameters of each server, MySQL first.
fn servers() -> Vec<ConnectParams> {
    mysql_urls()
        .into_iter()
        .enumerate()
        .map(|(i, url)| {
            let kind = if i == 0 {
                DriverKind::MySql
            } else {
                DriverKind::MariaDb
            };
            params_from_url(&url, kind)
        })
        .collect()
}

/// `` `name` `` for a statement of the test.
fn q(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

async fn target_on(params: ConnectParams) -> Target {
    let session = connect_mysql(&params).await.unwrap();
    let db = unique_schema();
    run(&session, &format!("CREATE DATABASE {}", q(&db))).await;
    run(&session, &format!("USE {}", q(&db))).await;
    let version = session.server_version();
    Target {
        label: format!("{version} ({}:{})", params.host, params.port),
        mariadb: version.contains("MariaDB"),
        session,
        _cleanup: Cleanup {
            params: params.clone(),
            sql: vec![format!("DROP DATABASE IF EXISTS {}", q(&db))],
        },
        params,
        db,
    }
}

async fn targets() -> Vec<Target> {
    let mut out = Vec::new();
    for params in servers() {
        out.push(target_on(params).await);
    }
    out
}

fn v(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

fn col(name: &str, type_name: &str, nullable: bool) -> GraphColumn {
    GraphColumn {
        name: name.into(),
        type_name: type_name.into(),
        nullable,
    }
}

fn table<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphTable {
    g.tables
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no table {name:?} in {:?}", table_names(g)))
}

fn table_names(g: &SchemaGraph) -> Vec<&str> {
    g.tables.iter().map(|t| t.name.as_str()).collect()
}

fn link<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphLink {
    let mut hits = g.links.iter().filter(|l| l.name == name);
    match (hits.next(), hits.next()) {
        (Some(l), None) => l,
        _ => panic!("not exactly one link {name:?} in {:?}", link_names(g)),
    }
}

fn link_names(g: &SchemaGraph) -> Vec<(&str, &str)> {
    g.links
        .iter()
        .map(|l| (l.table.as_str(), l.name.as_str()))
        .collect()
}

/// A session status counter of `s` (`SHOW SESSION STATUS`).
async fn status(s: &Arc<dyn Session>, name: &str) -> i64 {
    let out = s
        .execute(&format!("SHOW SESSION STATUS LIKE '{name}'"))
        .await
        .unwrap();
    let rs = out.result.unwrap();
    assert_eq!(rs.rows.len(), 1, "{name}: {:?}", rs.rows);
    match &rs.rows[0][1] {
        CellValue::Text(value) => value.parse().unwrap(),
        CellValue::Int(n) => *n,
        other => panic!("{name}: {other:?}"),
    }
}

/// How much more of counter `name` one schema graph read costs than reading the counter
/// itself does (the driver runs statements of its own around each `SHOW`).
async fn graph_cost(t: &Target, name: &str) -> (i64, SchemaGraph) {
    // The first read warms what the driver caches for a `SHOW`.
    status(&t.session, name).await;
    let a = status(&t.session, name).await;
    let b = status(&t.session, name).await;
    let g = t.graph().await;
    let c = status(&t.session, name).await;
    ((c - b) - (b - a), g)
}

const SHOP: [&str; 7] = [
    "CREATE TABLE customers (id INT NOT NULL AUTO_INCREMENT, email VARCHAR(190) NOT NULL, \
     name VARCHAR(80) NULL, PRIMARY KEY (id), UNIQUE KEY customers_email (email))",
    "CREATE TABLE products (id INT NOT NULL, sku CHAR(12) NOT NULL, \
     price DECIMAL(10,2) NOT NULL, PRIMARY KEY (id), UNIQUE KEY products_sku (sku))",
    "CREATE TABLE orders (id INT NOT NULL, customer_id INT NOT NULL, placed_at DATETIME NULL, \
     PRIMARY KEY (id), CONSTRAINT orders_customer FOREIGN KEY (customer_id) \
     REFERENCES customers (id) ON DELETE CASCADE)",
    "CREATE TABLE order_items (order_id INT NOT NULL, product_id INT NOT NULL, \
     qty INT NOT NULL DEFAULT 1, PRIMARY KEY (order_id, product_id), \
     CONSTRAINT items_order FOREIGN KEY (order_id) REFERENCES orders (id) \
     ON DELETE CASCADE ON UPDATE CASCADE, \
     CONSTRAINT items_product FOREIGN KEY (product_id) REFERENCES products (id))",
    "CREATE TABLE addresses (id INT NOT NULL, customer_id INT NULL, city VARCHAR(60) NULL, \
     PRIMARY KEY (id), UNIQUE KEY addresses_customer (customer_id), \
     CONSTRAINT addresses_customer_fk FOREIGN KEY (customer_id) REFERENCES customers (id) \
     ON DELETE SET NULL)",
    "CREATE TABLE employees (id INT NOT NULL, manager_id INT NULL, PRIMARY KEY (id), \
     CONSTRAINT employees_manager FOREIGN KEY (manager_id) REFERENCES employees (id))",
    "CREATE VIEW paid_orders AS SELECT id FROM orders",
];

#[tokio::test]
async fn reads_tables_columns_keys_and_links() {
    for t in targets().await {
        for sql in SHOP {
            t.run(sql).await;
        }
        // Exactly four statements, each with its time limit (MySQL counts the `SELECT`s
        // that ran with one).
        let (executes, g) = graph_cost(&t, "Com_stmt_execute").await;
        assert_eq!(executes, 4, "{}", t.label);
        if !t.mariadb {
            let (limited, _) = graph_cost(&t, "Max_execution_time_set").await;
            assert_eq!(limited, 4, "{}", t.label);
        }

        assert_eq!(g.schema, t.db);
        assert!(g.notes.is_empty());
        // Tables only: the view is not one.
        assert_eq!(
            table_names(&g),
            [
                "addresses",
                "customers",
                "employees",
                "order_items",
                "orders",
                "products"
            ],
            "{}",
            t.label
        );
        let int = t.int();
        let customers = table(&g, "customers");
        assert_eq!(
            customers.columns,
            [
                col("id", int, false),
                col("email", "varchar(190)", false),
                col("name", "varchar(80)", true),
            ],
            "{}",
            t.label
        );
        assert_eq!(customers.primary_key, v(&["id"]));
        assert_eq!(customers.unique_keys, [v(&["email"])]);
        let products = table(&g, "products");
        assert_eq!(
            products.columns,
            [
                col("id", int, false),
                col("sku", "char(12)", false),
                col("price", "decimal(10,2)", false),
            ]
        );
        assert_eq!(products.unique_keys, [v(&["sku"])]);
        let orders = table(&g, "orders");
        assert_eq!(
            orders.columns,
            [
                col("id", int, false),
                col("customer_id", int, false),
                col("placed_at", "datetime", true),
            ]
        );
        assert!(orders.unique_keys.is_empty());
        let items = table(&g, "order_items");
        assert_eq!(items.primary_key, v(&["order_id", "product_id"]));
        assert!(items.unique_keys.is_empty());
        let addresses = table(&g, "addresses");
        assert_eq!(addresses.primary_key, v(&["id"]));
        assert_eq!(addresses.unique_keys, [v(&["customer_id"])]);
        assert_eq!(addresses.columns[1], col("customer_id", int, true));

        // Sorted by table, then name.
        assert_eq!(
            link_names(&g),
            [
                ("addresses", "addresses_customer_fk"),
                ("employees", "employees_manager"),
                ("order_items", "items_order"),
                ("order_items", "items_product"),
                ("orders", "orders_customer"),
            ],
            "{}",
            t.label
        );
        let rule = t.default_rule();
        assert_eq!(
            *link(&g, "orders_customer"),
            GraphLink {
                name: "orders_customer".into(),
                table: "orders".into(),
                columns: v(&["customer_id"]),
                ref_schema: None,
                ref_table: "customers".into(),
                ref_columns: v(&["id"]),
                on_update: rule.into(),
                on_delete: "CASCADE".into(),
            },
            "{}",
            t.label
        );
        let items_order = link(&g, "items_order");
        assert_eq!(
            (
                items_order.on_update.as_str(),
                items_order.on_delete.as_str()
            ),
            ("CASCADE", "CASCADE")
        );
        assert_eq!(link(&g, "items_product").ref_table, "products");
        assert_eq!(link(&g, "addresses_customer_fk").on_delete, "SET NULL");
        // A table that references itself.
        let manager = link(&g, "employees_manager");
        assert_eq!(
            (manager.table.as_str(), manager.ref_table.as_str()),
            ("employees", "employees")
        );
        assert_eq!(manager.ref_schema, None);
        assert_eq!(
            (manager.columns.clone(), manager.ref_columns.clone()),
            (v(&["manager_id"]), v(&["id"]))
        );

        // The time limits were the statements', not the session's.
        let limit = if t.mariadb {
            "SELECT @@SESSION.max_statement_time = @@GLOBAL.max_statement_time"
        } else {
            "SELECT @@SESSION.max_execution_time = @@GLOBAL.max_execution_time"
        };
        let same = t.session.execute(limit).await.unwrap().result.unwrap();
        assert_eq!(same.rows[0][0], CellValue::Int(1), "{}", t.label);
    }
}

#[tokio::test]
async fn composite_fk_keeps_column_order() {
    for t in targets().await {
        t.run(
            "CREATE TABLE p (x INT NOT NULL, y INT NOT NULL, z INT NOT NULL, \
             PRIMARY KEY (x, y), UNIQUE KEY p_yx (y, x), UNIQUE KEY p_zy (z, y))",
        )
        .await;
        // Neither the table's column order nor the key's: the statement's.
        t.run(
            "CREATE TABLE c (id INT PRIMARY KEY, a INT, b INT, d INT, \
             CONSTRAINT c_ba FOREIGN KEY (b, a) REFERENCES p (y, x), \
             CONSTRAINT c_ab FOREIGN KEY (a, b) REFERENCES p (x, y), \
             CONSTRAINT c_db FOREIGN KEY (d, b) REFERENCES p (z, y))",
        )
        .await;
        let g = t.graph().await;
        let pairs = |name: &str| {
            let l = link(&g, name);
            assert_eq!((l.table.as_str(), l.ref_table.as_str()), ("c", "p"));
            (l.columns.clone(), l.ref_columns.clone())
        };
        assert_eq!(pairs("c_ba"), (v(&["b", "a"]), v(&["y", "x"])), "{}", t.label);
        assert_eq!(pairs("c_ab"), (v(&["a", "b"]), v(&["x", "y"])), "{}", t.label);
        assert_eq!(pairs("c_db"), (v(&["d", "b"]), v(&["z", "y"])), "{}", t.label);
        // Several keys between the same two tables stay apart.
        assert_eq!(g.links.len(), 3);
        // Key columns come in index order, not in table order.
        let p = table(&g, "p");
        assert_eq!(p.primary_key, v(&["x", "y"]));
        assert_eq!(p.unique_keys, [v(&["z", "y"])], "{}", t.label);
    }
}

#[tokio::test]
async fn cross_database_link() {
    for t in targets().await {
        let other = unique_schema();
        let _other = Cleanup {
            params: t.params.clone(),
            sql: vec![format!("DROP DATABASE IF EXISTS {}", q(&other))],
        };
        t.run(&format!("CREATE DATABASE {}", q(&other))).await;
        t.run(&format!(
            "CREATE TABLE {}.far (id INT PRIMARY KEY, back INT)",
            q(&other)
        ))
        .await;
        t.run("CREATE TABLE near (id INT PRIMARY KEY)").await;
        t.run(&format!(
            "CREATE TABLE c (id INT PRIMARY KEY, far_id INT, near_id INT, \
             CONSTRAINT c_far FOREIGN KEY (far_id) REFERENCES {}.far (id), \
             CONSTRAINT c_near FOREIGN KEY (near_id) REFERENCES near (id))",
            q(&other)
        ))
        .await;
        // A key from the other database into this one is not read.
        t.run(&format!(
            "ALTER TABLE {}.far ADD CONSTRAINT far_back FOREIGN KEY (back) REFERENCES {}.near (id)",
            q(&other),
            q(&t.db)
        ))
        .await;
        let g = t.graph().await;
        // The other database's table is named, not read.
        assert_eq!(table_names(&g), ["c", "near"], "{}", t.label);
        assert_eq!(link_names(&g), [("c", "c_far"), ("c", "c_near")]);
        let far = link(&g, "c_far");
        assert_eq!(far.ref_schema.as_deref(), Some(other.as_str()), "{}", t.label);
        assert_eq!(far.ref_table, "far");
        assert_eq!(far.ref_columns, v(&["id"]));
        assert_eq!(link(&g, "c_near").ref_schema, None);
    }
}

#[tokio::test]
async fn functional_unique_index_is_not_a_key_prefix_one_is() {
    for t in targets().await {
        t.run(
            "CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(50) NOT NULL, b VARCHAR(50), \
             c INT, UNIQUE KEY t_prefix (a(10)), KEY t_plain (c))",
        )
        .await;
        if !t.mariadb {
            t.run("CREATE UNIQUE INDEX t_fun ON t ((LOWER(b)), c)").await;
        }
        let g = t.graph().await;
        let tt = table(&g, "t");
        assert_eq!(tt.primary_key, v(&["id"]));
        // The prefix index is a key of `a`; the functional one is a key of no column
        // list, and an index that is not unique is no key at all.
        assert_eq!(tt.unique_keys, [v(&["a"])], "{}", t.label);
    }
}

#[tokio::test]
async fn odd_names() {
    for t in targets().await {
        let weird = "we`ird \"q\" 'x' <&> ;--";
        let long = "n".repeat(64);
        let column = "col\nline";
        t.run(&format!(
            "CREATE TABLE {} ({} INT NOT NULL, {} INT, `__proto__` INT, {} INT, \
             PRIMARY KEY ({}), UNIQUE KEY `uni que` ({}, `__proto__`))",
            q(weird),
            q(column),
            q("Ünï code 日本"),
            q(&long),
            q(column),
            q("Ünï code 日本"),
        ))
        .await;
        t.run(&format!(
            "CREATE TABLE `__proto__` (id INT PRIMARY KEY, r INT, \
             CONSTRAINT `fk\nnew line 'q'` FOREIGN KEY (r) REFERENCES {} ({}))",
            q(weird),
            q(column),
        ))
        .await;
        t.run(&format!("CREATE TABLE {} (id INT PRIMARY KEY)", q(&long)))
            .await;
        t.run("CREATE TABLE `tab\nline` (`constructor` INT PRIMARY KEY)")
            .await;
        let g = t.graph().await;
        // Byte order, each name exactly as written.
        assert_eq!(
            table_names(&g),
            ["__proto__", long.as_str(), "tab\nline", weird],
            "{}",
            t.label
        );
        let w = table(&g, weird);
        let names: Vec<&str> = w.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            [column, "Ünï code 日本", "__proto__", long.as_str()],
            "{}",
            t.label
        );
        assert_eq!(w.primary_key, v(&[column]));
        assert_eq!(w.unique_keys, [v(&["Ünï code 日本", "__proto__"])]);
        assert_eq!(
            g.links,
            [GraphLink {
                name: "fk\nnew line 'q'".into(),
                table: "__proto__".into(),
                columns: v(&["r"]),
                ref_schema: None,
                ref_table: weird.into(),
                ref_columns: v(&[column]),
                on_update: t.default_rule().into(),
                on_delete: t.default_rule().into(),
            }],
            "{}",
            t.label
        );
        assert_eq!(table(&g, "tab\nline").primary_key, v(&["constructor"]));
    }
}

/// Where the server tells names apart by case (`lower_case_table_names` 0, the test
/// servers), so does the graph: tables and databases that differ only by case are
/// different, and each key keeps the target it was written with.
#[tokio::test]
async fn names_differing_only_by_case_stay_apart() {
    for t in targets().await {
        let mode = t
            .session
            .execute("SELECT @@lower_case_table_names")
            .await
            .unwrap()
            .result
            .unwrap();
        if mode.rows[0][0] != CellValue::Int(0) {
            eprintln!("skipped on {}: the server folds the case of names", t.label);
            continue;
        }
        let upper = t.db.to_uppercase();
        assert_ne!(upper, t.db);
        let _upper = Cleanup {
            params: t.params.clone(),
            sql: vec![format!("DROP DATABASE IF EXISTS {}", q(&upper))],
        };
        t.run(&format!("CREATE DATABASE {}", q(&upper))).await;
        t.run(&format!(
            "CREATE TABLE {}.elsewhere (id INT PRIMARY KEY, Extra INT)",
            q(&upper)
        ))
        .await;
        t.run(&format!(
            "CREATE TABLE {}.Orders (id INT PRIMARY KEY, elsewhere INT)",
            q(&upper)
        ))
        .await;
        t.run("CREATE TABLE Orders (id INT PRIMARY KEY, big INT)")
            .await;
        t.run("CREATE TABLE orders (id INT PRIMARY KEY, small VARCHAR(5), UNIQUE KEY u (small))")
            .await;
        t.run(&format!(
            "CREATE TABLE c (id INT PRIMARY KEY, o1 INT, o2 INT, o3 INT, \
             CONSTRAINT c_big FOREIGN KEY (o1) REFERENCES Orders (id), \
             CONSTRAINT c_small FOREIGN KEY (o2) REFERENCES orders (ID), \
             CONSTRAINT c_upper FOREIGN KEY (o3) REFERENCES {}.Orders (id))",
            q(&upper)
        ))
        .await;
        // A key to a table that does not exist, while one named almost so, in another
        // case, does: with its checks off the server takes the key as written.
        t.run("SET foreign_key_checks = 0").await;
        t.run(
            "CREATE TABLE d (id INT PRIMARY KEY, o INT, \
             CONSTRAINT d_dangling FOREIGN KEY (o) REFERENCES orderz (id))",
        )
        .await;
        t.run("CREATE TABLE Orderz (id INT PRIMARY KEY)").await;
        t.run("SET foreign_key_checks = 1").await;

        let g = t.graph().await;
        assert_eq!(
            table_names(&g),
            ["Orders", "Orderz", "c", "d", "orders"],
            "{}",
            t.label
        );
        // It stays a key to a table that is not there: never drawn to `Orderz`.
        let dangling = link(&g, "d_dangling");
        assert_eq!(
            (dangling.ref_schema.as_deref(), dangling.ref_table.as_str()),
            (None, "orderz"),
            "{}",
            t.label
        );
        assert_eq!(dangling.ref_columns, v(&["id"]));
        let columns = |name: &str| -> Vec<String> {
            table(&g, name)
                .columns
                .iter()
                .map(|c| c.name.clone())
                .collect()
        };
        // Neither table got the other's columns or keys.
        assert_eq!(columns("Orders"), v(&["id", "big"]), "{}", t.label);
        assert_eq!(columns("orders"), v(&["id", "small"]), "{}", t.label);
        assert!(table(&g, "Orders").unique_keys.is_empty());
        assert_eq!(table(&g, "orders").unique_keys, [v(&["small"])]);
        assert_eq!(link(&g, "c_big").ref_table, "Orders");
        assert_eq!(link(&g, "c_small").ref_table, "orders");
        // A column name is spelled as its table spells it.
        assert_eq!(link(&g, "c_small").ref_columns, v(&["id"]));
        let far = link(&g, "c_upper");
        assert_eq!(far.ref_schema.as_deref(), Some(upper.as_str()), "{}", t.label);
        assert_eq!(far.ref_table, "Orders");

        // The database named in the other case is another database.
        let g = t.session.schema_graph(Some(&upper)).await.unwrap();
        assert_eq!(g.schema, upper);
        assert_eq!(table_names(&g), ["Orders", "elsewhere"], "{}", t.label);
        assert!(g.links.is_empty());
        // And a case no database has is not found, whatever the collation of the catalog.
        let mixed = format!("T{}", &t.db[1..]);
        assert_ne!(mixed, t.db);
        let err = t.session.schema_graph(Some(&mixed)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}: {err:?}", t.label);
    }
}

#[tokio::test]
async fn unknown_database_is_not_found() {
    for t in targets().await {
        let missing = unique_schema();
        let err = t.session.schema_graph(Some(&missing)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}", t.label);
        assert_eq!(err.message, format!("schema {missing} not found"));
        // A name is a value, never SQL: nothing of it runs and no wildcard matches.
        for name in [
            "%",
            "t\\_%",
            "x' OR '1'='1",
            "`; DROP DATABASE mysql; --",
            "",
        ] {
            let err = t.session.schema_graph(Some(name)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{}: {name:?}", t.label);
        }
        // An empty database is a graph without tables.
        let g = t.graph().await;
        assert_eq!(g.schema, t.db);
        assert!(g.tables.is_empty() && g.links.is_empty() && g.notes.is_empty());
    }
}

#[tokio::test]
async fn default_is_the_current_database() {
    for t in targets().await {
        t.run("CREATE TABLE only_here (id INT PRIMARY KEY)").await;
        let g = t.session.schema_graph(None).await.unwrap();
        assert_eq!(g.schema, t.db, "{}", t.label);
        assert_eq!(table_names(&g), ["only_here"]);

        // Without a current database there is no default.
        let mut params = t.params.clone();
        params.database = None;
        let s = connect_mysql(&params).await.unwrap();
        let err = s.schema_graph(None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}: {err:?}", t.label);
        assert_eq!(
            err.message, "no default schema on this session",
            "{}",
            t.label
        );
        // A named database needs none.
        let g = s.schema_graph(Some(&t.db)).await.unwrap();
        assert_eq!(table_names(&g), ["only_here"]);
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn cap_is_checked_before_reading_columns() {
    for t in targets().await {
        for i in 0..4 {
            t.run(&format!("CREATE TABLE t{i} (id INT PRIMARY KEY, x INT)"))
                .await;
        }
        t.run("CREATE VIEW not_counted AS SELECT id FROM t0").await;
        // Columns read first would be refused for their own cap.
        let err = t
            .graph_within(GraphLimits {
                tables: 3,
                columns: 1,
                ..GraphLimits::DEFAULT
            })
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", t.label);
        assert_eq!(
            err.message,
            format!(
                "schema {} has more than 3 tables; diagrams show up to 3",
                t.db
            ),
            "{}",
            t.label
        );
        // Exactly the cap is read; the view does not count.
        let four = GraphLimits {
            tables: 4,
            ..GraphLimits::DEFAULT
        };
        assert_eq!(
            t.graph_within(four).await.unwrap().tables.len(),
            4,
            "{}",
            t.label
        );
    }
}

/// The three grouped reads stop at their own caps, and a schema past one is refused
/// whole, not cut.
#[tokio::test]
async fn row_caps_refuse_a_schema_too_large() {
    for t in targets().await {
        t.run("CREATE TABLE p (a INT NOT NULL, b INT NOT NULL, PRIMARY KEY (a, b))")
            .await;
        t.run(
            "CREATE TABLE c (id INT PRIMARY KEY, a INT, b INT, \
             CONSTRAINT c_p FOREIGN KEY (a, b) REFERENCES p (a, b))",
        )
        .await;
        t.run("CREATE VIEW w AS SELECT id, a FROM c").await;
        // 5 columns (the view's 2 are read, not counted); 3 key columns (both primary
        // keys); 1 foreign key of 2 columns.
        let exact = GraphLimits {
            columns: 5,
            key_columns: 3,
            links: 1,
            link_columns: 2,
            ..GraphLimits::DEFAULT
        };
        let refused = |limits: GraphLimits| {
            let t = &t;
            async move {
                let err = t.graph_within(limits).await.unwrap_err();
                assert_eq!(err.kind, ErrorKind::Invalid, "{}: {err:?}", t.label);
                err.message
            }
        };
        let says = |n: usize, what: &str| {
            format!(
                "schema {} has more than {n} {what}; diagrams show up to {n}",
                t.db
            )
        };
        for (limits, message) in [
            (
                GraphLimits {
                    columns: 4,
                    ..exact
                },
                says(4, "columns"),
            ),
            (
                GraphLimits {
                    key_columns: 2,
                    ..exact
                },
                says(2, "key columns"),
            ),
            (GraphLimits { links: 0, ..exact }, says(0, "foreign keys")),
            (
                GraphLimits {
                    link_columns: 1,
                    ..exact
                },
                says(1, "foreign key columns"),
            ),
            // The statement that reads the columns sends one row per table and one per
            // column, the view's too: past columns + tables rows the database has more
            // columns than a graph reads (here 9 rows for 5 + 2).
            (GraphLimits { tables: 2, ..exact }, says(5, "columns")),
        ] {
            assert_eq!(refused(limits).await, message, "{}", t.label);
        }
        // At the caps exactly, everything is there.
        let g = t.graph_within(exact).await.unwrap();
        assert_eq!(table_names(&g), ["c", "p"], "{}", t.label);
        assert_eq!(table(&g, "c").columns.len(), 3, "{}", t.label);
        assert_eq!(table(&g, "p").primary_key, v(&["a", "b"]), "{}", t.label);
        assert_eq!(link(&g, "c_p").ref_columns, v(&["a", "b"]), "{}", t.label);
    }
}

#[tokio::test]
async fn reads_three_hundred_tables() {
    for t in targets().await {
        t.run("CREATE TABLE t000 (id INT PRIMARY KEY, prev_id INT)")
            .await;
        for i in 1..300 {
            t.run(&format!(
                "CREATE TABLE t{i:03} (id INT PRIMARY KEY, prev_id INT, \
                 CONSTRAINT fk{i:03} FOREIGN KEY (prev_id) REFERENCES t{:03} (id))",
                i - 1
            ))
            .await;
        }
        let start = Instant::now();
        let g = t.graph().await;
        let took = start.elapsed();
        assert!(took < Duration::from_secs(10), "{}: {took:?}", t.label);
        assert_eq!(g.tables.len(), 300, "{}", t.label);
        assert_eq!(g.links.len(), 299, "{}", t.label);
        assert!(
            g.tables
                .iter()
                .all(|t| t.columns.len() == 2 && t.primary_key == ["id"])
        );
        let last = link(&g, "fk299");
        assert_eq!(
            (last.table.as_str(), last.ref_table.as_str()),
            ("t299", "t298")
        );
        // No statement per table: still four.
        let (executes, _) = graph_cost(&t, "Com_stmt_execute").await;
        assert_eq!(executes, 4, "{}", t.label);
    }
}

/// The server's own time limit stops the read: the error is the shared timeout one, the
/// session's limit is left as it was, and a full read works once the limit is lifted.
#[tokio::test]
async fn server_side_time_limit_stops_the_read() {
    const ROUNDS: usize = 15;
    for t in targets().await {
        for i in 0..150 {
            let columns: Vec<String> = (1..40).map(|c| format!("c{c} VARCHAR(40) NULL")).collect();
            t.run(&format!(
                "CREATE TABLE t{i:03} (id INT PRIMARY KEY, {})",
                columns.join(", ")
            ))
            .await;
        }
        let (variable, limit, off) = if t.mariadb {
            ("max_statement_time", "0.001", "0")
        } else {
            ("max_execution_time", "1", "0")
        };
        // The session variable as the server prints it.
        let value = |t: &Target| {
            let sql = format!("SELECT CAST(@@session.{variable} AS CHAR)");
            let session = t.session.clone();
            async move {
                let rs = session.execute(&sql).await.unwrap().result.unwrap();
                match &rs.rows[0][0] {
                    CellValue::Text(s) => s.clone(),
                    other => format!("{other:?}"),
                }
            }
        };
        t.run(&format!("SET SESSION {variable}={limit}")).await;
        let set = value(&t).await;
        let mut timed_out = 0;
        for round in 0..ROUNDS {
            match t.graph_within(GraphLimits::DEFAULT).await {
                Ok(_) => {}
                Err(e) => {
                    assert_eq!(e.kind, ErrorKind::Query, "{}: {e:?}", t.label);
                    assert_eq!(
                        e.message,
                        format!("reading schema {} timed out", t.db),
                        "{}: round {round}",
                        t.label
                    );
                    timed_out += 1;
                }
            }
            assert_eq!(
                value(&t).await,
                set,
                "{}: the session limit changed in round {round}",
                t.label
            );
        }
        eprintln!("{}: {timed_out}/{ROUNDS} reads timed out", t.label);
        assert!(timed_out >= 1, "{}: no read timed out", t.label);
        t.run(&format!("SET SESSION {variable}={off}")).await;
        let g = t.graph().await;
        assert_eq!(g.tables.len(), 150, "{}", t.label);
        assert!(g.tables.iter().all(|t| t.columns.len() == 40));
    }
}

/// A type longer than the diagram shows is cut on the server, and says so.
#[tokio::test]
async fn long_type_is_cut() {
    for t in targets().await {
        let values: Vec<String> = (0..100).map(|i| format!("'value_{i:03}'")).collect();
        t.run(&format!(
            "CREATE TABLE t (id INT PRIMARY KEY, e ENUM({}) NULL, s SET('é','b') NOT NULL)",
            values.join(",")
        ))
        .await;
        let g = t.graph().await;
        let cols = &table(&g, "t").columns;
        let whole = format!("enum({})", values.join(","));
        let cut: String = whole.chars().take(255).collect();
        assert_eq!(cols[1], col("e", &format!("{cut}…"), true), "{}", t.label);
        assert_eq!(cols[2], col("s", "set('é','b')", false), "{}", t.label);
    }
}

/// MariaDB's tables with history are tables; its sequences are not.
#[tokio::test]
async fn system_versioned_tables_are_tables() {
    for t in targets().await {
        if !t.mariadb {
            continue;
        }
        t.run("CREATE TABLE ver (id INT PRIMARY KEY, x INT) WITH SYSTEM VERSIONING")
            .await;
        t.run(
            "CREATE TABLE c (id INT PRIMARY KEY, ver_id INT, \
             CONSTRAINT c_ver FOREIGN KEY (ver_id) REFERENCES ver (id))",
        )
        .await;
        t.run("CREATE SEQUENCE seq").await;
        let g = t
            .graph_within(GraphLimits {
                tables: 2,
                ..GraphLimits::DEFAULT
            })
            .await
            .unwrap();
        assert_eq!(table_names(&g), ["c", "ver"], "{}", t.label);
        assert_eq!(table(&g, "ver").primary_key, v(&["id"]));
        assert_eq!(link(&g, "c_ver").ref_table, "ver");
    }
}

/// MariaDB fills an `information_schema` table from the constants it finds for that table;
/// without one it opens every table of every database of the server (a constant in the ON
/// clause of an outer join is not one). Its plan says which: no statement of the read may
/// scan every database, however many the server holds.
#[tokio::test]
async fn no_statement_reads_every_database() {
    for t in targets().await {
        t.run("CREATE TABLE p (id INT PRIMARY KEY)").await;
        t.run(
            "CREATE TABLE c (id INT PRIMARY KEY, p_id INT, \
             CONSTRAINT c_p FOREIGN KEY (p_id) REFERENCES p (id))",
        )
        .await;
        for (i, sql) in GRAPH_STATEMENTS.into_iter().enumerate() {
            // The statement as the read sends it, its row limits written out.
            let sql = format!("EXPLAIN {}", sql.replace("LIMIT ?", "LIMIT 10"));
            let names = sql.matches('?').count();
            assert!(names >= 2, "{sql}");
            let plan = t
                .session
                .query(&Statement {
                    sql,
                    params: vec![SqlParam::Text(t.db.clone()); names],
                })
                .await
                .unwrap_or_else(|e| panic!("{} statement {}: {e:?}", t.label, i + 1));
            assert!(!plan.rows.is_empty(), "{} statement {}", t.label, i + 1);
            if !t.mariadb {
                // MySQL 8 reads its data dictionary through indexes: nothing to tell.
                continue;
            }
            let notes: Vec<String> = plan
                .rows
                .iter()
                .filter_map(|row| match row.last() {
                    Some(CellValue::Text(extra)) => Some(extra.clone()),
                    _ => None,
                })
                .collect();
            assert!(
                notes.iter().all(|n| !n.contains("Scanned all databases")),
                "{} statement {}: {notes:?}",
                t.label,
                i + 1
            );
            // The same plan does say how far it looks, so the check above is not empty.
            assert!(
                notes.iter().any(|n| n.contains("Scanned 1 database")),
                "{} statement {}: {notes:?}",
                t.label,
                i + 1
            );
        }
    }
}

/// An ordinary account gets what the server shows it, and no error for the rest: the
/// tables it has a right on, the keys of those (MariaDB shows a table's foreign keys only
/// to an account with more than `SELECT` on it), and nothing of a database it cannot see.
#[tokio::test]
async fn low_privilege_account_sees_only_its_tables() {
    for t in targets().await {
        let other = unique_schema();
        let user = format!("u_{}", &unique_schema()[2..26]);
        let password = format!("pw-{}", unique_schema());
        let _cleanup = Cleanup {
            params: t.params.clone(),
            sql: vec![
                format!("DROP USER IF EXISTS '{user}'@'%'"),
                format!("DROP DATABASE IF EXISTS {}", q(&other)),
            ],
        };
        let db = q(&t.db);
        t.run(&format!("CREATE DATABASE {}", q(&other))).await;
        t.run(&format!("CREATE TABLE {}.far (id INT PRIMARY KEY)", q(&other)))
            .await;
        t.run("CREATE TABLE hidden (id INT PRIMARY KEY, secret_column INT)")
            .await;
        t.run(&format!(
            "CREATE TABLE readable (id INT PRIMARY KEY, hidden_id INT, far_id INT, \
             CONSTRAINT readable_hidden FOREIGN KEY (hidden_id) REFERENCES hidden (id), \
             CONSTRAINT readable_far FOREIGN KEY (far_id) REFERENCES {}.far (id))",
            q(&other)
        ))
        .await;
        t.run(
            "CREATE TABLE writable (id INT PRIMARY KEY, hidden_id INT, readable_id INT, \
             UNIQUE KEY writable_hidden_u (hidden_id), \
             CONSTRAINT writable_hidden FOREIGN KEY (hidden_id) REFERENCES hidden (id), \
             CONSTRAINT writable_readable FOREIGN KEY (readable_id) REFERENCES readable (id))",
        )
        .await;
        t.run("CREATE TABLE partly (id INT PRIMARY KEY, shown INT, not_shown INT)")
            .await;
        t.run(&format!("CREATE USER '{user}'@'%' IDENTIFIED BY '{password}'"))
            .await;
        t.run(&format!("GRANT SELECT ON {db}.readable TO '{user}'@'%'"))
            .await;
        t.run(&format!(
            "GRANT SELECT, INSERT ON {db}.writable TO '{user}'@'%'"
        ))
        .await;
        t.run(&format!(
            "GRANT SELECT (id, shown) ON {db}.partly TO '{user}'@'%'"
        ))
        .await;

        let mut params = t.params.clone();
        params.user = user.clone();
        params.password = Some(password);
        params.database = None;
        let s = connect_mysql(&params).await.unwrap();
        let g = s
            .schema_graph(Some(&t.db))
            .await
            .unwrap_or_else(|e| panic!("{}: {e:?}", t.label));
        assert_eq!(
            table_names(&g),
            ["partly", "readable", "writable"],
            "{}",
            t.label
        );
        assert!(g.notes.is_empty());
        // Only the columns it was granted.
        let partly: Vec<&str> = table(&g, "partly")
            .columns
            .iter()
            .map(|c| c.name.as_str())
            .collect();
        assert_eq!(partly, ["id", "shown"], "{}", t.label);
        assert_eq!(table(&g, "readable").columns.len(), 3);
        assert_eq!(table(&g, "writable").unique_keys, [v(&["hidden_id"])]);

        // A key to a table the account cannot see comes as the server reports it: the
        // target is named and absent from the graph, and nothing of it is read.
        let hidden = link(&g, "writable_hidden");
        assert_eq!(
            (hidden.ref_schema.as_deref(), hidden.ref_table.as_str()),
            (None, "hidden"),
            "{}",
            t.label
        );
        assert_eq!(link(&g, "writable_readable").ref_table, "readable");
        let of_readable: Vec<&str> = g
            .links
            .iter()
            .filter(|l| l.table == "readable")
            .map(|l| l.name.as_str())
            .collect();
        if t.mariadb {
            assert!(of_readable.is_empty(), "{}: {of_readable:?}", t.label);
        } else {
            assert_eq!(of_readable, ["readable_far", "readable_hidden"], "{}", t.label);
            let far = link(&g, "readable_far");
            assert_eq!(far.ref_schema.as_deref(), Some(other.as_str()));
        }
        assert_eq!(g.links.len(), 2 + of_readable.len(), "{}", t.label);

        // A database it has no right on does not exist for it, and neither does one
        // that does not exist: the same answer.
        let err = s.schema_graph(Some(&other)).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound, "{}: {err:?}", t.label);
        assert_eq!(err.message, format!("schema {other} not found"));
        s.close().await.unwrap();
    }
}

/// A TCP proxy in front of a test server whose first connection (the session's) stops
/// receiving the server's bytes while `hold` is set; `held` tells that some are waiting.
/// Later connections (the canceller's) pass through, unless `stall` is set: they then
/// reach the server only once it is cleared, and `stalled` tells that one is waiting.
struct Gate {
    addr: std::net::SocketAddr,
    hold: Arc<AtomicBool>,
    held: Arc<AtomicBool>,
    stall: Arc<AtomicBool>,
    stalled: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

/// Waits until `flag` is set (by the proxy), at most 20 s.
async fn wait_for(flag: &AtomicBool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !flag.load(Ordering::SeqCst) {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_gate(upstream: String) -> Gate {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hold = Arc::new(AtomicBool::new(false));
    let held = Arc::new(AtomicBool::new(false));
    let stall = Arc::new(AtomicBool::new(false));
    let stalled = Arc::new(AtomicBool::new(false));
    let (hold2, held2) = (hold.clone(), held.clone());
    let (stall2, stalled2) = (stall.clone(), stalled.clone());
    let task = tokio::spawn(async move {
        let mut first = true;
        while let Ok((client, _)) = listener.accept().await {
            let gated = std::mem::take(&mut first);
            let (hold, held) = (hold2.clone(), held2.clone());
            let (stall, stalled) = (stall2.clone(), stalled2.clone());
            let upstream = upstream.clone();
            tokio::spawn(async move {
                while !gated && stall.load(Ordering::SeqCst) {
                    stalled.store(true, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                let Ok(server) = tokio::net::TcpStream::connect(&upstream).await else {
                    return;
                };
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                let up = async move {
                    let mut buf = vec![0u8; 64 * 1024];
                    while let Ok(n @ 1..) = cr.read(&mut buf).await {
                        if sw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                };
                let down = async move {
                    let mut buf = vec![0u8; 64 * 1024];
                    while let Ok(n @ 1..) = sr.read(&mut buf).await {
                        if gated {
                            while hold.load(Ordering::SeqCst) {
                                held.store(true, Ordering::SeqCst);
                                tokio::time::sleep(Duration::from_millis(5)).await;
                            }
                        }
                        if cw.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                };
                tokio::select! {
                    _ = up => {}
                    _ = down => {}
                }
            });
        }
    });
    Gate {
        addr,
        hold,
        held,
        stall,
        stalled,
        task,
    }
}

/// A session on `t`'s server through a new [`Gate`].
async fn gated_session(t: &Target) -> (Gate, Arc<dyn Session>) {
    let gate = start_gate(format!("{}:{}", t.params.host, t.params.port)).await;
    let mut params = t.params.clone();
    params.host = gate.addr.ip().to_string();
    params.port = gate.addr.port();
    // Cleartext: the same bytes either way, and no TLS name to match the proxy.
    params.ssl = SslConfig {
        mode: SslMode::Disable,
        ..Default::default()
    };
    let session = connect_mysql(&params).await.unwrap();
    (gate, session)
}

/// A cancel sent while a statement of the read is running (`KILL QUERY`, through the
/// session's canceller) ends the read as `Cancelled`, and the session is whole afterwards:
/// nothing waits behind a lock and the next read gives the full graph. The proxy keeps the
/// server's answer back, so the statement is certainly still running for the driver when
/// the cancel is sent, without any timing.
#[tokio::test]
async fn cancel_during_the_read_reports_cancelled_and_the_session_survives() {
    for t in targets().await {
        for sql in SHOP {
            t.run(sql).await;
        }
        let expected = t.graph().await;

        let (gate, s) = gated_session(&t).await;
        // Through the proxy, the read is the same.
        assert_eq!(s.schema_graph(Some(&t.db)).await.unwrap(), expected);

        gate.hold.store(true, Ordering::SeqCst);
        let (s2, db) = (s.clone(), t.db.clone());
        let read = tokio::spawn(async move { s2.schema_graph(Some(&db)).await });
        wait_for(&gate.held, "the read never reached the server").await;
        // The first statement's answer is kept back: for the driver it is still running.
        assert!(!read.is_finished(), "{}", t.label);
        s.canceller().cancel().await.unwrap();
        gate.hold.store(false, Ordering::SeqCst);
        let err = tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .expect("the cancelled read never returned")
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled, "{}: {err:?}", t.label);

        // The session goes on: a statement, then the whole graph again.
        let one = s.execute("SELECT 1").await.unwrap().result.unwrap();
        assert_eq!(one.rows[0][0], CellValue::Int(1), "{}", t.label);
        assert_eq!(
            s.schema_graph(Some(&t.db)).await.unwrap(),
            expected,
            "{}",
            t.label
        );
        // A cancel with nothing running sends nothing and breaks nothing.
        s.canceller().cancel().await.unwrap();
        assert_eq!(s.schema_graph(Some(&t.db)).await.unwrap(), expected);
        s.close().await.unwrap();
    }
}

/// A cancel asked for while a statement of the read runs, whose `KILL QUERY` is never sent
/// because the statement returned first (the cancel connection opens too late), still
/// stops the read there: the next statement does not start (here the first statement, the
/// session's time limit, is the one kept back: no catalog statement runs). The proxy keeps the first
/// statement's answer back until the cancel is asked for, and the cancel connection back
/// until that statement has returned.
#[tokio::test]
async fn cancel_requested_between_statements_stops_the_read() {
    for t in targets().await {
        for sql in SHOP {
            t.run(sql).await;
        }
        let expected = t.graph().await;
        let (gate, s) = gated_session(&t).await;
        assert_eq!(s.schema_graph(Some(&t.db)).await.unwrap(), expected);
        // What one read of the counter costs by itself (see `graph_cost`).
        let name = "Com_stmt_execute";
        status(&s, name).await;
        let a = status(&s, name).await;
        let b = status(&s, name).await;

        gate.hold.store(true, Ordering::SeqCst);
        gate.stall.store(true, Ordering::SeqCst);
        let (s2, db) = (s.clone(), t.db.clone());
        let read = tokio::spawn(async move { s2.schema_graph(Some(&db)).await });
        wait_for(&gate.held, "the read never reached the server").await;
        let canceller = s.canceller();
        let cancel = tokio::spawn(async move { canceller.cancel().await });
        // The cancel is recorded before its connection is opened.
        wait_for(&gate.stalled, "the cancel never opened its connection").await;
        gate.hold.store(false, Ordering::SeqCst);
        let err = tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .expect("the cancelled read never returned")
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled, "{}: {err:?}", t.label);
        // Too late for its statement: it sends nothing.
        gate.stall.store(false, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(20), cancel)
            .await
            .expect("the cancel never returned")
            .unwrap()
            .unwrap();

        // None of the four catalog statements ran: the statement kept back was the first
        // of the read, which asks the session for its own time limit (a plain query).
        let c = status(&s, name).await;
        assert_eq!((c - b) - (b - a), 0, "{}", t.label);
        // And the session goes on.
        assert_eq!(
            s.schema_graph(Some(&t.db)).await.unwrap(),
            expected,
            "{}",
            t.label
        );
        s.close().await.unwrap();
    }
}
