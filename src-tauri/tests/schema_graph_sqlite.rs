//! `Session::schema_graph` on SQLite (ER diagrams): temp-file databases, no server.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use tablemax_lib::driver::graph::{
    GraphLink, GraphTable, MAX_GRAPH_TABLES, SchemaGraph, set_max_graph_tables_for_this_thread,
};
use tablemax_lib::driver::sqlite::connect_sqlite;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{DriverKind, Session};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::config::SshConfigFile;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};

struct Db {
    dir: tempfile::TempDir,
    path: PathBuf,
    session: Arc<dyn Session>,
}

impl Db {
    async fn graph(&self) -> SchemaGraph {
        self.session.schema_graph(None).await.unwrap()
    }
}

/// A database file holding `setup`, written with rusqlite directly, then opened by the
/// driver.
async fn db(setup: &str) -> Db {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("graph.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(setup)
        .unwrap();
    let session = connect_sqlite(&path).await.unwrap();
    Db { dir, path, session }
}

fn table<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphTable {
    g.tables
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no table {name} in {:?}", names(g)))
}

fn names(g: &SchemaGraph) -> Vec<&str> {
    g.tables.iter().map(|t| t.name.as_str()).collect()
}

/// (name, type, nullable) in definition order.
fn cols(t: &GraphTable) -> Vec<(&str, &str, bool)> {
    t.columns
        .iter()
        .map(|c| (c.name.as_str(), c.type_name.as_str(), c.nullable))
        .collect()
}

fn link<'a>(g: &'a SchemaGraph, name: &str) -> &'a GraphLink {
    let mut hits = g.links.iter().filter(|l| l.name == name);
    let found = hits.next().unwrap_or_else(|| {
        let all: Vec<&str> = g.links.iter().map(|l| l.name.as_str()).collect();
        panic!("no link {name} in {all:?}")
    });
    assert!(hits.next().is_none(), "two links named {name}");
    found
}

fn v(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

/// The table cap of this thread for the length of a test.
struct Cap;

impl Cap {
    fn set(n: usize) -> Self {
        set_max_graph_tables_for_this_thread(Some(n));
        Cap
    }
}

impl Drop for Cap {
    fn drop(&mut self) {
        set_max_graph_tables_for_this_thread(None);
    }
}

const SHOP: &str = "
    CREATE TABLE customers (id INTEGER PRIMARY KEY, email TEXT NOT NULL UNIQUE, name TEXT);
    CREATE TABLE products (id INTEGER PRIMARY KEY, sku VARCHAR(40) NOT NULL, label TEXT,
                           UNIQUE (sku));
    CREATE TABLE orders (id INTEGER PRIMARY KEY,
                         customer_id INTEGER NOT NULL REFERENCES customers (id) ON DELETE CASCADE,
                         total NUMERIC(10,2), placed_at);
    CREATE TABLE order_items (
        order_id INTEGER NOT NULL REFERENCES orders (id) ON DELETE CASCADE,
        product_id INTEGER NOT NULL REFERENCES products (id) ON UPDATE RESTRICT,
        qty INT NOT NULL DEFAULT 1,
        PRIMARY KEY (order_id, product_id));
    CREATE TABLE addresses (id INTEGER PRIMARY KEY,
                            customer_id INTEGER UNIQUE REFERENCES customers (id) ON DELETE SET NULL,
                            line TEXT);
    CREATE TABLE employees (id INTEGER PRIMARY KEY,
                            manager_id INTEGER REFERENCES employees (id),
                            name TEXT NOT NULL);
    CREATE VIEW paid_orders AS SELECT * FROM orders WHERE total > 0;";

#[tokio::test]
async fn reads_tables_columns_keys_and_links() {
    let db = db(SHOP).await;
    let g = db.graph().await;
    assert_eq!(g.schema, "main");
    assert!(g.notes.is_empty(), "{:?}", g.notes);
    // Tables only, by name: the view is not in the graph.
    assert_eq!(
        names(&g),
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
        cols(customers),
        [
            ("id", "INTEGER", false),
            ("email", "TEXT", false),
            ("name", "TEXT", true)
        ]
    );
    assert_eq!(customers.primary_key, v(&["id"]));
    assert_eq!(customers.unique_keys, [v(&["email"])]);

    let orders = table(&g, "orders");
    assert_eq!(
        cols(orders),
        [
            ("id", "INTEGER", false),
            ("customer_id", "INTEGER", false),
            ("total", "NUMERIC(10,2)", true),
            // No declared type.
            ("placed_at", "", true)
        ]
    );
    assert!(orders.unique_keys.is_empty());

    let items = table(&g, "order_items");
    assert_eq!(
        cols(items),
        [
            ("order_id", "INTEGER", false),
            ("product_id", "INTEGER", false),
            ("qty", "INT", false)
        ]
    );
    assert_eq!(items.primary_key, v(&["order_id", "product_id"]));
    // The primary key's own index is not a second key.
    assert!(items.unique_keys.is_empty());

    let addresses = table(&g, "addresses");
    assert_eq!(addresses.unique_keys, [v(&["customer_id"])]);
    assert_eq!(cols(addresses)[1], ("customer_id", "INTEGER", true));
    assert_eq!(table(&g, "products").unique_keys, [v(&["sku"])]);

    // Sorted by table, then name; SQLite keeps no constraint name.
    let link_names: Vec<&str> = g.links.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        link_names,
        [
            "addresses_customer_id_fkey",
            "employees_manager_id_fkey",
            "order_items_order_id_fkey",
            "order_items_product_id_fkey",
            "orders_customer_id_fkey"
        ]
    );
    assert_eq!(
        *link(&g, "orders_customer_id_fkey"),
        GraphLink {
            name: "orders_customer_id_fkey".into(),
            table: "orders".into(),
            columns: v(&["customer_id"]),
            ref_schema: None,
            ref_table: "customers".into(),
            ref_columns: v(&["id"]),
            on_update: "NO ACTION".into(),
            on_delete: "CASCADE".into(),
        }
    );
    let l = link(&g, "addresses_customer_id_fkey");
    assert_eq!(
        (l.on_update.as_str(), l.on_delete.as_str()),
        ("NO ACTION", "SET NULL")
    );
    let l = link(&g, "order_items_product_id_fkey");
    assert_eq!(
        (l.ref_table.as_str(), l.on_update.as_str()),
        ("products", "RESTRICT")
    );
    // A self-reference.
    let l = link(&g, "employees_manager_id_fkey");
    assert_eq!(
        (l.table.as_str(), l.ref_table.as_str()),
        ("employees", "employees")
    );
    assert_eq!(
        (&l.columns, &l.ref_columns),
        (&v(&["manager_id"]), &v(&["id"]))
    );
}

#[tokio::test]
async fn implicit_target_uses_parent_primary_key() {
    let db = db("
        CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE pairs (a INT, b INT, PRIMARY KEY (b, a));
        CREATE TABLE orders (id INTEGER PRIMARY KEY,
                             customer_id INT REFERENCES customers,
                             x INT, y INT,
                             FOREIGN KEY (x, y) REFERENCES pairs);")
    .await;
    let g = db.graph().await;
    let l = link(&g, "orders_customer_id_fkey");
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("customers", &v(&["id"]))
    );
    // The parent's key in the order of the key, not of its columns.
    let l = link(&g, "orders_x_y_fkey");
    assert_eq!(
        (&l.columns, &l.ref_columns),
        (&v(&["x", "y"]), &v(&["b", "a"]))
    );
}

#[tokio::test]
async fn reference_in_another_case_resolves() {
    let db = db("
        CREATE TABLE customers (Id INTEGER PRIMARY KEY, name TEXT);
        CREATE TABLE orders (id INTEGER PRIMARY KEY,
                             customer_id INT REFERENCES Customers (ID),
                             CUSTOMER2 INT,
                             FOREIGN KEY (customer2) REFERENCES CUSTOMERS);")
    .await;
    // SQLite compares identifiers without ASCII case: no second table or column may
    // differ from another by case only, so a reference in another case has one target.
    let direct = rusqlite::Connection::open(&db.path).unwrap();
    assert!(direct.execute_batch("CREATE TABLE CUSTOMERS (x)").is_err());
    assert!(direct.execute_batch("CREATE TABLE twice (a, A)").is_err());
    drop(direct);
    let g = db.graph().await;
    assert_eq!(names(&g), ["customers", "orders"]);
    // Tables and columns are spelled as their table spells them.
    let l = link(&g, "orders_customer_id_fkey");
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("customers", &v(&["Id"]))
    );
    let l = link(&g, "orders_CUSTOMER2_fkey");
    assert_eq!(l.columns, v(&["CUSTOMER2"]));
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("customers", &v(&["Id"]))
    );
    assert!(g.links.iter().all(|l| l.ref_schema.is_none()));
}

#[tokio::test]
async fn missing_parent_is_a_link_to_an_absent_table() {
    let db = db("
        CREATE VIEW a_view AS SELECT 1 AS id;
        CREATE TABLE child (id INTEGER PRIMARY KEY,
                            p INT REFERENCES nowhere (id) ON DELETE CASCADE,
                            q INT REFERENCES gone,
                            w INT REFERENCES a_view (id));")
    .await;
    let g = db.graph().await;
    assert_eq!(names(&g), ["child"]);
    // SQLite accepts a foreign key whose parent does not exist: the link is kept and
    // names a table the graph does not hold.
    let l = link(&g, "child_p_fkey");
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("nowhere", &v(&["id"]))
    );
    assert_eq!(
        (l.ref_schema.as_deref(), l.on_delete.as_str()),
        (None, "CASCADE")
    );
    // Written without columns: the parent's key is unknown.
    let l = link(&g, "child_q_fkey");
    assert_eq!((l.ref_table.as_str(), l.ref_columns.len()), ("gone", 0));
    assert_eq!(l.columns, v(&["q"]));
    // A view is not in the graph either.
    let l = link(&g, "child_w_fkey");
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("a_view", &v(&["id"]))
    );
    assert_eq!(g.links.len(), 3);
}

#[tokio::test]
async fn attached_schema_is_read() {
    let db = db("
        CREATE TABLE parent (main_only INTEGER PRIMARY KEY);
        CREATE TABLE in_main (id INTEGER PRIMARY KEY, p INT REFERENCES parent (main_only));")
    .await;
    let other = db.dir.path().join("other.db");
    rusqlite::Connection::open(&other)
        .unwrap()
        .execute_batch(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY, label TEXT);
             CREATE TABLE child (id INTEGER PRIMARY KEY, parent_id INT REFERENCES parent);",
        )
        .unwrap();
    let path = other.to_string_lossy().replace('\'', "''");
    db.session
        .execute(&format!("ATTACH DATABASE '{path}' AS other"))
        .await
        .unwrap();
    db.session
        .execute("CREATE TEMP TABLE scratch (a INT, b INT REFERENCES scratch (a))")
        .await
        .unwrap();

    let g = db.session.schema_graph(Some("other")).await.unwrap();
    assert_eq!(g.schema, "other");
    assert_eq!(names(&g), ["child", "parent"]);
    // The parent of the same database file, not the table of that name in `main`.
    assert_eq!(cols(table(&g, "parent"))[1], ("label", "TEXT", true));
    let l = link(&g, "child_parent_id_fkey");
    assert_eq!(
        (
            l.ref_schema.as_deref(),
            l.ref_table.as_str(),
            &l.ref_columns
        ),
        (None, "parent", &v(&["id"]))
    );
    assert_eq!(g.links.len(), 1);

    // The default schema is `main`, and only it.
    let main = db.graph().await;
    assert_eq!(main, db.session.schema_graph(Some("main")).await.unwrap());
    assert_eq!(names(&main), ["in_main", "parent"]);
    assert_eq!(table(&main, "parent").primary_key, v(&["main_only"]));
    assert_eq!(main.links.len(), 1);

    let temp = db.session.schema_graph(Some("temp")).await.unwrap();
    assert_eq!(names(&temp), ["scratch"]);
    assert_eq!(temp.links.len(), 1);

    let e = db.session.schema_graph(Some("nope")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    assert_eq!(e.message, "schema nope not found");
    // A name is a value, never SQL.
    let odd = "main'; DROP TABLE parent; --";
    let e = db.session.schema_graph(Some(odd)).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    assert_eq!(names(&db.graph().await), ["in_main", "parent"]);
}

#[tokio::test]
async fn without_rowid_and_rowid_alias_keys() {
    let db = db("
        CREATE TABLE alias (id INTEGER PRIMARY KEY, v TEXT);
        CREATE TABLE textkey (code TEXT PRIMARY KEY, v TEXT);
        CREATE TABLE intkey (n INT PRIMARY KEY, v TEXT);
        CREATE TABLE wr (a TEXT, b INT, v TEXT, PRIMARY KEY (b, a)) WITHOUT ROWID;
        CREATE TABLE nokey (v TEXT);")
    .await;
    let g = db.graph().await;
    // `INTEGER PRIMARY KEY` is the rowid: never NULL.
    let t = table(&g, "alias");
    assert_eq!(cols(t), [("id", "INTEGER", false), ("v", "TEXT", true)]);
    assert_eq!(t.primary_key, v(&["id"]));
    // Any other primary key of a rowid table accepts NULL in SQLite unless NOT NULL is
    // written; its index is the primary key's, not one more unique key.
    for (name, column, ty) in [("textkey", "code", "TEXT"), ("intkey", "n", "INT")] {
        let t = table(&g, name);
        assert_eq!(cols(t)[0], (column, ty, true), "{name}");
        assert_eq!(t.primary_key, v(&[column]), "{name}");
        assert!(t.unique_keys.is_empty(), "{name}: {:?}", t.unique_keys);
    }
    // WITHOUT ROWID: key in key order, its columns never NULL.
    let t = table(&g, "wr");
    assert_eq!(
        cols(t),
        [
            ("a", "TEXT", false),
            ("b", "INT", false),
            ("v", "TEXT", true)
        ]
    );
    assert_eq!(t.primary_key, v(&["b", "a"]));
    assert!(t.unique_keys.is_empty());
    let t = table(&g, "nokey");
    assert!(t.primary_key.is_empty() && t.unique_keys.is_empty());
}

#[tokio::test]
async fn views_and_internal_tables_are_left_out() {
    let db = db("
        CREATE TABLE seq (id INTEGER PRIMARY KEY AUTOINCREMENT, v TEXT);
        INSERT INTO seq (v) VALUES ('a');
        CREATE INDEX seq_v ON seq (v);
        CREATE VIEW seq_view AS SELECT * FROM seq;
        CREATE TRIGGER seq_touch AFTER INSERT ON seq BEGIN SELECT 1; END;
        ANALYZE;")
    .await;
    // `sqlite_sequence` and `sqlite_stat1` exist.
    let internal: i64 = rusqlite::Connection::open(&db.path)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('sqlite_sequence', 'sqlite_stat1')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(internal, 2);
    let g = db.graph().await;
    assert_eq!(names(&g), ["seq"]);
    assert!(g.links.is_empty() && g.notes.is_empty());
}

#[tokio::test]
async fn empty_database_gives_an_empty_graph() {
    let db = db("").await;
    let g = db.graph().await;
    assert_eq!(g.schema, "main");
    assert!(g.tables.is_empty() && g.links.is_empty() && g.notes.is_empty());
}

#[tokio::test]
async fn composite_fk_keeps_column_order() {
    let db = db("
        CREATE TABLE p (x INT, y INT, z INT, PRIMARY KEY (y, x), UNIQUE (z, x));
        CREATE TABLE c (a INT, b INT, d INT,
                        FOREIGN KEY (b, a) REFERENCES p (y, x),
                        FOREIGN KEY (a, d) REFERENCES p (x, z) ON UPDATE CASCADE,
                        FOREIGN KEY (d) REFERENCES p (z) ON DELETE SET DEFAULT);")
    .await;
    let g = db.graph().await;
    assert_eq!(table(&g, "p").primary_key, v(&["y", "x"]));
    assert_eq!(table(&g, "p").unique_keys, [v(&["z", "x"])]);
    // Three foreign keys between the same two tables, each with its columns in the
    // order they were written, on both sides.
    assert_eq!(g.links.len(), 3);
    let l = link(&g, "c_b_a_fkey");
    assert_eq!(
        (&l.columns, &l.ref_columns),
        (&v(&["b", "a"]), &v(&["y", "x"]))
    );
    let l = link(&g, "c_a_d_fkey");
    assert_eq!(
        (&l.columns, &l.ref_columns),
        (&v(&["a", "d"]), &v(&["x", "z"]))
    );
    assert_eq!(l.on_update, "CASCADE");
    let l = link(&g, "c_d_fkey");
    assert_eq!((&l.columns, &l.ref_columns), (&v(&["d"]), &v(&["z"])));
    assert_eq!(l.on_delete, "SET DEFAULT");
}

#[tokio::test]
async fn unique_index_counts_but_partial_and_expression_do_not() {
    let db = db("
        CREATE TABLE t (id INTEGER PRIMARY KEY, a INT, b INT, c TEXT, d INT);
        CREATE UNIQUE INDEX t_ba ON t (b, a);
        CREATE UNIQUE INDEX t_partial ON t (c) WHERE c IS NOT NULL;
        CREATE UNIQUE INDEX t_expression ON t (lower(c));
        CREATE UNIQUE INDEX t_mixed ON t (a, lower(c));
        CREATE INDEX t_plain ON t (c, d);
        CREATE UNIQUE INDEX t_desc ON t (d DESC);")
    .await;
    let g = db.graph().await;
    let mut keys = table(&g, "t").unique_keys.clone();
    keys.sort();
    assert_eq!(keys, [v(&["b", "a"]), v(&["d"])]);
    assert_eq!(table(&g, "t").primary_key, v(&["id"]));
}

#[tokio::test]
async fn generated_columns_are_read_and_hidden_ones_are_not() {
    let db = db("
        CREATE TABLE prices (id INTEGER PRIMARY KEY, price REAL NOT NULL,
                             vat REAL GENERATED ALWAYS AS (price * 0.2) VIRTUAL,
                             total REAL NOT NULL AS (price * 1.2) STORED);
        CREATE VIRTUAL TABLE docs USING fts5(title, body);")
    .await;
    let g = db.graph().await;
    assert!(g.notes.is_empty(), "{:?}", g.notes);
    assert_eq!(
        cols(table(&g, "prices")),
        [
            ("id", "INTEGER", false),
            ("price", "REAL", false),
            ("vat", "REAL", true),
            ("total", "REAL", false)
        ]
    );
    // A virtual table is a table of the graph, with the columns a `SELECT *` gives (the
    // hidden ones, `docs` and `rank` here, are left out as in the grid), and so are the
    // tables its module stores its data in, as in the sidebar.
    assert_eq!(
        names(&g),
        [
            "docs",
            "docs_config",
            "docs_content",
            "docs_data",
            "docs_docsize",
            "docs_idx",
            "prices"
        ]
    );
    let docs: Vec<&str> = table(&g, "docs")
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(docs, ["title", "body"]);
    assert!(table(&g, "docs").primary_key.is_empty());
    assert!(!table(&g, "docs_config").columns.is_empty());
}

#[tokio::test]
async fn unreadable_table_is_listed_with_a_note() {
    let module = "m".repeat(5000);
    let db = db(&format!(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, vt_id INT REFERENCES vt (id));
         CREATE VIRTUAL TABLE docs USING fts5(title);
         PRAGMA writable_schema = ON;
         INSERT INTO sqlite_schema (type, name, tbl_name, rootpage, sql) VALUES
           ('table', 'vt', 'vt', 0, 'CREATE VIRTUAL TABLE vt USING nosuchmodule()'),
           ('table', 'vt_long', 'vt_long', 0, 'CREATE VIRTUAL TABLE vt_long USING {module}()');
         PRAGMA writable_schema = OFF;"
    ))
    .await;
    let g = db.graph().await;
    // The table whose module is not loaded is there, without columns, and says why; the
    // others are read whole.
    assert!(table(&g, "vt").columns.is_empty());
    assert!(table(&g, "vt_long").columns.is_empty());
    assert_eq!(cols(table(&g, "a")).len(), 2);
    assert_eq!(cols(table(&g, "docs")), [("title", "", true)]);
    assert_eq!(link(&g, "a_vt_id_fkey").ref_table, "vt");
    // As the frontend receives them.
    let notes = serde_json::to_value(&g.notes).unwrap();
    let notes = notes.as_array().unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    for note in notes {
        assert_eq!(note["kind"], "columnsUnreadable");
        let message = note["message"].as_str().unwrap();
        match note["table"].as_str().unwrap() {
            "vt" => assert_eq!(message, "no such module: nosuchmodule"),
            // SQLite's message quotes the file: it is cut.
            "vt_long" => {
                assert!(message.starts_with("no such module: mmm"), "{message}");
                assert_eq!(message.chars().count(), 200);
            }
            other => panic!("note on {other}"),
        }
    }
}

#[tokio::test]
async fn cap_is_checked_before_reading_columns() {
    // Four tables (one of them cannot even be read) and a view.
    let db = db("
        CREATE TABLE a (id INTEGER PRIMARY KEY);
        CREATE TABLE b (id INTEGER PRIMARY KEY);
        CREATE TABLE c (id INTEGER PRIMARY KEY);
        CREATE VIEW d AS SELECT * FROM a;
        PRAGMA writable_schema = ON;
        INSERT INTO sqlite_schema (type, name, tbl_name, rootpage, sql) VALUES
          ('table', 'vt', 'vt', 0, 'CREATE VIRTUAL TABLE vt USING nosuchmodule()');
        PRAGMA writable_schema = OFF;")
    .await;
    {
        let _cap = Cap::set(3);
        let e = db.session.schema_graph(None).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert_eq!(e.message, "schema main has 4 tables; diagrams show up to 3");
    }
    {
        let _cap = Cap::set(4);
        assert_eq!(names(&db.graph().await), ["a", "b", "c", "vt"]);
    }
}

/// The real cap: exactly [`MAX_GRAPH_TABLES`] tables are read (in a fixed number of
/// statements: nothing here could afford one round of pragmas per table and per test
/// run otherwise), one more is refused with the true count.
#[tokio::test]
async fn two_thousand_tables_are_read_and_one_more_is_refused() {
    let mut setup = String::from("BEGIN; CREATE TABLE t0 (id INTEGER PRIMARY KEY, u INT UNIQUE);");
    for i in 1..MAX_GRAPH_TABLES {
        setup.push_str(&format!(
            "CREATE TABLE t{i} (id INTEGER PRIMARY KEY, prev INT NOT NULL REFERENCES t{} (id), \
             u INT UNIQUE);",
            i - 1
        ));
    }
    setup.push_str("COMMIT;");
    let db = db(&setup).await;
    let g = db.graph().await;
    assert_eq!(g.tables.len(), MAX_GRAPH_TABLES);
    assert_eq!(g.links.len(), MAX_GRAPH_TABLES - 1);
    assert!(g.tables.iter().all(|t| t.primary_key == v(&["id"])));
    assert!(g.tables.iter().all(|t| t.unique_keys == [v(&["u"])]));
    let l = link(&g, "t1999_prev_fkey");
    assert_eq!(
        (l.ref_table.as_str(), &l.ref_columns),
        ("t1998", &v(&["id"]))
    );

    db.session
        .execute("CREATE TABLE one_more (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    let e = db.session.schema_graph(None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    assert_eq!(
        e.message,
        "schema main has 2001 tables; diagrams show up to 2000"
    );
}

/// 101 tables of 2,000 columns: more column rows than one read keeps. Refused, not cut.
#[tokio::test]
async fn too_many_columns_are_refused_not_truncated() {
    let columns: Vec<String> = (0..2000).map(|i| format!("c{i} INT")).collect();
    let columns = columns.join(", ");
    let mut setup = String::from("BEGIN;");
    for i in 0..101 {
        setup.push_str(&format!("CREATE TABLE wide{i} ({columns});"));
    }
    setup.push_str("COMMIT;");
    let db = db(&setup).await;
    let e = db.session.schema_graph(None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    assert_eq!(
        e.message,
        "schema main has more than 200000 columns; diagrams cannot show it"
    );
    // One table less fits (200,000 columns exactly): nothing is missing.
    db.session.execute("DROP TABLE wide100").await.unwrap();
    let g = db.graph().await;
    assert_eq!(g.tables.len(), 100);
    assert!(g.tables.iter().all(|t| t.columns.len() == 2000));
    assert_eq!(table(&g, "wide7").columns[1999].name, "c1999");
}

#[tokio::test]
async fn odd_names() {
    // As long as a name can be: 1 MiB (SQLite's own limit is the statement's length).
    let long_table = "T".repeat(1 << 20);
    let long_column = "c".repeat(1 << 20);
    let quoted = |s: &str| format!("\"{}\"", s.replace('"', "\"\""));
    let tables = [
        "we\"ird",
        "new\nline",
        "Ünï code <&>",
        "__proto__",
        "constructor",
        "semi;colon -- comment",
        "'single' `back` [bracket]",
        " leading space",
        long_table.as_str(),
    ];
    let columns = [
        "col \"q\"",
        "__proto__",
        "tab\tcol",
        "Ünï",
        "'); DROP TABLE x; --",
    ];
    let mut setup = String::new();
    for t in tables {
        let cols: Vec<String> = columns
            .iter()
            .map(|c| format!("{} INT", quoted(c)))
            .collect();
        setup.push_str(&format!(
            "CREATE TABLE {} ({}, UNIQUE ({}, {}));",
            quoted(t),
            cols.join(", "),
            quoted(columns[4]),
            quoted(columns[0]),
        ));
    }
    setup.push_str(&format!(
        "CREATE TABLE \"child\nof\" ({lc} INT, \"__proto__\" INT, other INT,
            FOREIGN KEY ({lc}) REFERENCES {lt} ({proto}),
            FOREIGN KEY (\"__proto__\", other) REFERENCES {weird} ({q}, {proto}));",
        lc = quoted(&long_column),
        lt = quoted(&long_table),
        proto = quoted("__proto__"),
        weird = quoted("we\"ird"),
        q = quoted("col \"q\""),
    ));
    let db = db(&setup).await;
    let g = db.graph().await;
    assert!(g.notes.is_empty());
    let mut expected: Vec<&str> = tables.to_vec();
    expected.push("child\nof");
    expected.sort();
    assert_eq!(names(&g), expected);
    for t in tables {
        let t = table(&g, t);
        let got: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(got, columns);
        assert_eq!(t.unique_keys, [v(&[columns[4], columns[0]])]);
    }
    let child = table(&g, "child\nof");
    assert_eq!(child.columns[0].name, long_column);
    assert_eq!(g.links.len(), 2);
    let to_long = g.links.iter().find(|l| l.ref_table == long_table).unwrap();
    assert_eq!(to_long.columns, std::slice::from_ref(&long_column));
    assert_eq!(to_long.ref_columns, v(&["__proto__"]));
    assert_eq!(to_long.name, format!("child\nof_{long_column}_fkey"));
    let to_weird = g.links.iter().find(|l| l.ref_table == "we\"ird").unwrap();
    assert_eq!(to_weird.columns, v(&["__proto__", "other"]));
    assert_eq!(to_weird.ref_columns, v(&["col \"q\"", "__proto__"]));
    // The names cross the IPC boundary as JSON and come back the same.
    let json = serde_json::to_string(&g).unwrap();
    assert_eq!(serde_json::from_str::<SchemaGraph>(&json).unwrap(), g);
    // Reading them changed nothing in the file.
    assert_eq!(db.session.list_objects(None).await.unwrap().len(), 10);
}

/// What a crafted file can repeat: each foreign key copies its table's name into the
/// graph (the link's table, and its name), so 100 kB of schema asks for 131 MB. Every
/// copy counts against the 32 MiB of names a read holds: refused, not built.
#[tokio::test]
async fn a_long_name_repeated_by_many_links_is_refused() {
    let schema = |name_len: usize| {
        let columns: Vec<String> = (0..1000)
            .map(|i| format!("c{i} INT REFERENCES p (id)"))
            .collect();
        format!(
            "CREATE TABLE p (id INTEGER PRIMARY KEY);
             CREATE TABLE \"{}\" ({});",
            "n".repeat(name_len),
            columns.join(", ")
        )
    };
    let db = db(&schema(64 << 10)).await;
    let size = std::fs::metadata(&db.path).unwrap().len();
    assert!(size < 400_000, "{size}");
    let e = db.session.schema_graph(None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    assert_eq!(
        e.message,
        "schema main has more than 33554432 bytes of names; diagrams cannot show it"
    );
    // The same thousand links on a name of 1 KiB fit, and are all there.
    let db = self::db(&schema(1 << 10)).await;
    let g = db.graph().await;
    assert_eq!(g.links.len(), 1000);
    assert!(g.links.iter().all(|l| l.table.len() == 1 << 10));
}

/// The CREATE statements are the one unbounded text of `sqlite_schema`: the graph is read
/// from the pragmas, so a statement of 1 MiB is neither parsed here nor returned.
#[tokio::test]
async fn a_huge_create_statement_is_not_returned() {
    let padding = "x".repeat(1 << 20);
    let db = db(&format!(
        "CREATE TABLE big (id INTEGER PRIMARY KEY /* {padding} */, v TEXT);
         CREATE TABLE small (id INTEGER PRIMARY KEY, big_id INT REFERENCES big (id));"
    ))
    .await;
    let stored: i64 = rusqlite::Connection::open(&db.path)
        .unwrap()
        .query_row(
            "SELECT length(sql) FROM sqlite_schema WHERE name = 'big'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(stored > 1 << 20, "{stored}");
    let g = db.graph().await;
    assert_eq!(
        cols(table(&g, "big")),
        [("id", "INTEGER", false), ("v", "TEXT", true)]
    );
    assert_eq!(g.links.len(), 1);
    let json = serde_json::to_string(&g).unwrap();
    assert!(json.len() < 2000, "{}", json.len());
}

/// A schema that another program corrupts under an open session: an error, with a short
/// message, and the session still closes.
#[tokio::test]
async fn a_corrupt_schema_is_an_error() {
    let db = db("
        CREATE TABLE good (id INTEGER PRIMARY KEY);
        CREATE TABLE bad (id INTEGER PRIMARY KEY, v TEXT);")
    .await;
    assert_eq!(names(&db.graph().await), ["bad", "good"]);
    {
        let other = rusqlite::Connection::open(&db.path).unwrap();
        let version: i64 = other
            .query_row("PRAGMA schema_version", [], |r| r.get(0))
            .unwrap();
        // A statement of more than 1 MiB that does not end.
        let broken = format!(
            "CREATE TABLE bad (id INTEGER /* {} */, ",
            "y".repeat(1 << 20)
        );
        other.execute_batch("PRAGMA writable_schema = ON").unwrap();
        other
            .execute(
                "UPDATE sqlite_schema SET sql = ?1 WHERE name = 'bad'",
                [&broken],
            )
            .unwrap();
        // The open session reads the schema again when its version changes.
        other
            .execute_batch(&format!("PRAGMA schema_version = {}", version + 1))
            .unwrap();
    }
    let e = db.session.schema_graph(None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("malformed"), "{}", e.message);
    assert!(e.message.len() < 300, "{}", e.message.len());
    db.session.close().await.unwrap();
    let e = db.session.schema_graph(None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
}

/// SQLite has no accounts: the nearest to "no privilege" is a file the user may only
/// read. The graph is read all the same.
#[tokio::test]
async fn read_only_file_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ro.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(SHOP)
        .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms.clone()).unwrap();
    let session = connect_sqlite(&path).await.unwrap();
    let g = session.schema_graph(None).await.unwrap();
    assert_eq!(g.tables.len(), 6);
    assert_eq!(g.links.len(), 5);
    session.close().await.unwrap();
    // So that the temporary directory can be removed everywhere.
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();
}

/// The driver's canceller (what `sql_cancel` sends) ends the read as `Cancelled`, and the
/// connection keeps neither a transaction nor a lock on the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_is_cancelled_and_leaves_no_lock() {
    let mut setup = String::from("BEGIN; CREATE TABLE t0 (id INTEGER PRIMARY KEY);");
    for i in 1..500 {
        setup.push_str(&format!(
            "CREATE TABLE t{i} (id INTEGER PRIMARY KEY, a INT, b INT, c INT, d INT, e INT, \
             prev INT REFERENCES t{} (id), UNIQUE (a, b));",
            i - 1
        ));
    }
    setup.push_str("COMMIT;");
    let db = db(&setup).await;
    assert_eq!(db.graph().await.tables.len(), 500);

    // Interrupts sent without pause, as a cancel is re-sent while a statement runs.
    let stop = Arc::new(AtomicBool::new(false));
    let spinner = {
        let (stop, canceller) = (stop.clone(), db.session.canceller());
        tokio::spawn(async move {
            while !stop.load(SeqCst) {
                canceller.cancel().await.unwrap();
                tokio::task::yield_now().await;
            }
        })
    };
    // An interrupt that falls between two statements has no effect (SQLite's rule), so
    // a read may get through: one of a few hundred is certain to be hit.
    let mut cancelled = false;
    for _ in 0..500 {
        match db.session.schema_graph(None).await {
            Ok(g) => assert_eq!(g.tables.len(), 500),
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
                cancelled = true;
                break;
            }
        }
    }
    stop.store(true, SeqCst);
    spinner.await.unwrap();
    assert!(cancelled, "no read was interrupted");

    // Nothing is held on the file: another connection writes at once.
    let other = rusqlite::Connection::open(&db.path).unwrap();
    other.busy_timeout(Duration::ZERO).unwrap();
    other
        .execute_batch("CREATE TABLE after_cancel (id INTEGER PRIMARY KEY)")
        .unwrap();
    // And the session reads again, whole.
    let g = db.graph().await;
    assert_eq!(g.tables.len(), 501);
    assert_eq!(g.links.len(), 499);
}

// ---- through the SessionManager ----

fn sqlite_cfg(path: &std::path::Path) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: "graph".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: DriverKind::Sqlite,
        host: "localhost".into(),
        port: 0,
        user: String::new(),
        database: None,
        sqlite_path: Some(path.to_string_lossy().into_owned()),
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

/// The whole walk the diagram tab does: a workspace, a SQL session of its own, the read,
/// the close.
#[tokio::test]
async fn through_the_manager_on_a_dedicated_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(SHOP)
        .unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        known_hosts,
    )
    .with_ssh_config(SshConfigFile::default())
    .with_queries_dir(dir.path().join("queries"));

    let saved = mgr
        .save_connection(sqlite_cfg(&path), None, None)
        .await
        .unwrap();
    let ws = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap();
    let sid = mgr.open_sql_session(&ws.workspace_id).await.unwrap();

    let g = mgr.schema_graph(&sid, None).await.unwrap();
    assert_eq!(g.schema, "main");
    assert_eq!(g.tables.len(), 6);
    assert_eq!(g.links.len(), 5);
    // The same graph as the driver gives, whichever way the schema is named.
    assert_eq!(mgr.schema_graph(&sid, Some("main")).await.unwrap(), g);
    let e = mgr.schema_graph(&sid, Some("nope")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    // Nothing runs: a cancel has nothing to stop, and the session reads again after it.
    mgr.cancel(&sid).await.unwrap();
    assert_eq!(mgr.schema_graph(&sid, None).await.unwrap(), g);
    // The read is not a query of the user's: no history entry.
    assert!(
        mgr.history_list(&saved.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    mgr.close_sql_session(&sid).await.unwrap();
    let e = mgr.schema_graph(&sid, None).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    mgr.close_workspace(&ws.workspace_id).await.unwrap();
}
