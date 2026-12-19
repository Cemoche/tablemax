//! SQL Server table metadata, table and server identity, completion catalog, routines, row
//! counts and the account statements (plan Task 11), against the test SQL Server
//! (`TABLEMAX_TEST_MSSQL_URLS`, login `sa`; `TABLEMAX_TEST_MSSQL_READER_URL`, login
//! `reader`). Each test starts with `let Some(urls) = common::mssql_urls() else { return };`
//! and runs in the SQL Server workflow of the CI. A test that writes creates its own schema
//! `t_<random>` in `tablemax_test` through a connection of its own ([`raw`]) and drops it at
//! the end.
mod common;

use std::sync::Arc;

use common::{mssql_params, mssql_reader_url, mssql_urls, ssl};
use tablemax_lib::driver::accounts;
use tablemax_lib::driver::catalog::RoutineKind;
use tablemax_lib::driver::meta::IndexOwnerKind;
use tablemax_lib::driver::query::SqlParam;
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::sqlserver::{self, SqlServerSession};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{
    Dialect, DriverKind, ObjectKind, ObjectRef, RowCount, Session, SessionBase,
};
use tablemax_lib::error::ErrorKind;
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

type Raw = tiberius::Client<Compat<TcpStream>>;

async fn session(url: &str) -> Arc<SqlServerSession> {
    sqlserver::connect(&mssql_params(url, ssl(SslMode::Require, None)))
        .await
        .unwrap()
}

/// A test connection of its own (setup statements never go through the driver).
async fn raw(url: &str) -> Raw {
    let p = common::params_from_url(url, DriverKind::SqlServer);
    let mut config = tiberius::Config::new();
    config.host(&p.host);
    config.port(p.port);
    config.database("tablemax_test");
    config.authentication(tiberius::AuthMethod::sql_server(
        &p.user,
        p.password.as_deref().unwrap_or_default(),
    ));
    config.encryption(tiberius::EncryptionLevel::Required);
    config.trust_cert();
    let tcp = TcpStream::connect((p.host.as_str(), p.port)).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    tiberius::Client::connect(config, tcp.compat_write())
        .await
        .unwrap()
}

async fn run(c: &mut Raw, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A schema of the test's own, and its quoted name.
async fn schema(c: &mut Raw) -> (String, String) {
    let name = format!("t_{}", uuid::Uuid::new_v4().simple());
    let q = quote_ident(Dialect::SqlServer, &name);
    run(c, &format!("CREATE SCHEMA {q}")).await;
    (name, q)
}

fn obj(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(schema.into()),
        name: name.into(),
    }
}

#[tokio::test]
async fn columns_types_defaults_identity_computed() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(
            &mut c,
            &format!(
                "CREATE TABLE {q}.t (
                   id int IDENTITY(1, 1) NOT NULL PRIMARY KEY,
                   label nvarchar(50) NOT NULL CONSTRAINT df_label DEFAULT N'abc',
                   body nvarchar(max) NULL,
                   amount decimal(12, 2) NOT NULL DEFAULT 0,
                   at datetime2(3) NOT NULL DEFAULT getdate(),
                   doubled AS (amount * 2),
                   version rowversion,
                   bytes varbinary(16) NULL
                 );
                 EXEC sys.sp_addextendedproperty @name = N'MS_Description',
                   @value = N'The label', @level0type = N'SCHEMA', @level0name = N'{name}',
                   @level1type = N'TABLE', @level1name = N't',
                   @level2type = N'COLUMN', @level2name = N'label';"
            ),
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&obj(&name, "t")).await.unwrap();
        let col = |n: &str| info.column(n).unwrap().clone();
        let names: Vec<&str> = info.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "label", "body", "amount", "at", "doubled", "version", "bytes"]);
        assert_eq!(col("id").type_name, "int");
        assert!(col("id").auto_increment && !col("id").nullable);
        assert_eq!(col("label").type_name, "nvarchar(50)");
        assert_eq!(col("label").base_type, "nvarchar");
        assert_eq!(col("label").default.as_deref(), Some("N'abc'"));
        assert_eq!(col("label").comment.as_deref(), Some("The label"));
        assert_eq!(col("body").type_name, "nvarchar(max)");
        assert!(col("body").nullable);
        assert_eq!(col("amount").type_name, "decimal(12,2)");
        assert_eq!(col("amount").default.as_deref(), Some("0"));
        assert_eq!(col("at").type_name, "datetime2(3)");
        assert_eq!(col("at").default.as_deref(), Some("getdate()"));
        assert!(col("doubled").generated);
        assert_eq!(col("version").type_name, "rowversion");
        assert!(col("version").generated && col("version").binary);
        assert_eq!(col("bytes").type_name, "varbinary(16)");
        assert!(col("bytes").binary && !col("bytes").generated);
        assert_eq!(info.primary_key, ["id"]);
        assert!(info.editable());
        assert_eq!(info.object.schema.as_deref(), Some(name.as_str()));
        run(&mut c, &format!("DROP TABLE {q}.t; DROP SCHEMA {q}")).await;
    }
}

#[tokio::test]
async fn alias_type_keeps_its_name_and_base() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        // Two batches: a batch is compiled before its first statement creates the type.
        run(&mut c, &format!("CREATE TYPE {q}.phone FROM varchar(20) NULL")).await;
        run(
            &mut c,
            &format!("CREATE TABLE {q}.t (id int NOT NULL PRIMARY KEY, p {q}.phone, s sysname NULL)"),
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&obj(&name, "t")).await.unwrap();
        let p = info.column("p").unwrap();
        assert_eq!((p.type_name.as_str(), p.base_type.as_str()), ("phone", "varchar"));
        let sn = info.column("s").unwrap();
        assert_eq!((sn.type_name.as_str(), sn.base_type.as_str()), ("sysname", "nvarchar"));
        run(&mut c, &format!("DROP TABLE {q}.t; DROP TYPE {q}.phone; DROP SCHEMA {q}")).await;
    }
}

#[tokio::test]
async fn temporal_period_columns_are_generated() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(
            &mut c,
            &format!(
                "CREATE TABLE {q}.t (
                   id int NOT NULL PRIMARY KEY,
                   valid_from datetime2 GENERATED ALWAYS AS ROW START NOT NULL,
                   valid_to datetime2 GENERATED ALWAYS AS ROW END NOT NULL,
                   PERIOD FOR SYSTEM_TIME (valid_from, valid_to)
                 )"
            ),
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&obj(&name, "t")).await.unwrap();
        assert!(info.column("valid_from").unwrap().generated);
        assert!(info.column("valid_to").unwrap().generated);
        assert!(!info.column("id").unwrap().generated);
        run(&mut c, &format!("DROP TABLE {q}.t; DROP SCHEMA {q}")).await;
    }
}

#[tokio::test]
async fn primary_key_indexes_and_row_key() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(
            &mut c,
            &format!(
                "CREATE TABLE {q}.t (
                   code int NOT NULL, other int NULL, note nvarchar(10) NULL, flag int NOT NULL
                 );
                 CREATE UNIQUE INDEX b_code ON {q}.t (code) INCLUDE (note);
                 CREATE UNIQUE INDEX a_other ON {q}.t (other);
                 CREATE UNIQUE INDEX a_filtered ON {q}.t (flag) WHERE flag > 0;
                 CREATE UNIQUE INDEX a_disabled ON {q}.t (flag, code);
                 ALTER INDEX a_disabled ON {q}.t DISABLE;
                 CREATE TABLE {q}.k (
                   a int NOT NULL, b int NOT NULL,
                   CONSTRAINT pk_k PRIMARY KEY CLUSTERED (a, b DESC)
                 );"
            ),
        )
        .await;
        let s = session(url).await;
        let info = s.table_info(&obj(&name, "t")).await.unwrap();
        assert!(info.primary_key.is_empty());
        // The nullable, filtered and disabled ones are left out.
        assert_eq!(info.row_key, Some(vec!["code".to_string()]));
        let code = info.indexes.iter().find(|i| i.name == "b_code").unwrap();
        assert_eq!(code.columns, ["code"]);
        assert!(code.unique && !code.primary);
        assert_eq!(
            code.definition.as_deref(),
            Some(&*format!(
                "CREATE UNIQUE NONCLUSTERED INDEX [b_code] ON {q}.[t] ([code]) INCLUDE ([note])"
            ))
        );
        let filtered = info.indexes.iter().find(|i| i.name == "a_filtered").unwrap();
        assert!(filtered.definition.as_deref().unwrap().contains(" WHERE ([flag]>(0))"));
        let names: Vec<&str> = info.indexes.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a_disabled", "a_filtered", "a_other", "b_code"]);

        let k = s.table_info(&obj(&name, "k")).await.unwrap();
        assert_eq!(k.primary_key, ["a", "b"]);
        assert_eq!(k.row_key, Some(vec!["a".to_string(), "b".to_string()]));
        let pk = &k.indexes[0];
        assert!(pk.primary);
        assert_eq!(
            pk.definition.as_deref(),
            Some(&*format!(
                "ALTER TABLE {q}.[k] ADD CONSTRAINT [pk_k] PRIMARY KEY CLUSTERED ([a], [b] DESC)"
            ))
        );
        assert_eq!(pk.owner.as_ref().unwrap().kind, IndexOwnerKind::PrimaryKey);
        run(&mut c, &format!("DROP TABLE {q}.t; DROP TABLE {q}.k; DROP SCHEMA {q}")).await;
    }
}

#[tokio::test]
async fn foreign_keys_with_actions() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(
            &mut c,
            &format!(
                "CREATE TABLE {q}.parent (
                   a int NOT NULL, b int NOT NULL, CONSTRAINT pk_parent PRIMARY KEY (a, b)
                 );
                 CREATE TABLE {q}.child (
                   id int NOT NULL PRIMARY KEY, pa int NULL, pb int NULL,
                   CONSTRAINT fk_child FOREIGN KEY (pa, pb) REFERENCES {q}.parent (a, b)
                     ON DELETE CASCADE ON UPDATE SET NULL
                 )"
            ),
        )
        .await;
        let s = session(url).await;
        let child = s.table_info(&obj(&name, "child")).await.unwrap();
        assert_eq!(child.foreign_keys.len(), 1);
        let fk = &child.foreign_keys[0];
        assert_eq!(fk.name, "fk_child");
        assert_eq!(fk.columns, ["pa", "pb"]);
        assert_eq!(fk.ref_schema.as_deref(), Some(name.as_str()));
        assert_eq!(fk.ref_table, "parent");
        assert_eq!(fk.ref_columns, ["a", "b"]);
        assert_eq!(fk.on_delete, "CASCADE");
        assert_eq!(fk.on_update, "SET NULL");
        // The parent's primary index is held by the child's key.
        let parent = s.table_info(&obj(&name, "parent")).await.unwrap();
        assert!(parent.foreign_keys.is_empty());
        let owner = parent.indexes[0].owner.as_ref().unwrap();
        assert_eq!(owner.kind, IndexOwnerKind::ForeignKey);
        assert_eq!(owner.name, "fk_child");
        assert_eq!(owner.table.as_ref().unwrap().name, "child");
        run(
            &mut c,
            &format!("DROP TABLE {q}.child; DROP TABLE {q}.parent; DROP SCHEMA {q}"),
        )
        .await;
    }
}

#[tokio::test]
async fn view_and_heap_are_read_only() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let view = s.table_info(&obj("fixture", "paid_orders")).await.unwrap();
        assert_eq!(view.kind, ObjectKind::View);
        assert!(!view.editable());
        assert_eq!(view.columns.len(), 3);
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(&mut c, &format!("CREATE TABLE {q}.heap (a int NOT NULL, b int NULL)")).await;
        let heap = s.table_info(&obj(&name, "heap")).await.unwrap();
        assert_eq!(heap.row_key, None);
        assert!(!heap.editable());
        assert!(heap.indexes.is_empty());
        run(&mut c, &format!("DROP TABLE {q}.heap; DROP SCHEMA {q}")).await;
    }
}

#[tokio::test]
async fn catalog_lists_tables_views_and_columns() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let cat = s.catalog(Some("fixture")).await.unwrap();
        assert_eq!(cat.schema.as_deref(), Some("fixture"));
        let names: Vec<&str> = cat.tables.iter().map(|t| t.name.as_str()).collect();
        for n in ["customers", "orders", "paid_orders"] {
            assert!(names.contains(&n), "{names:?}");
        }
        let orders = cat.tables.iter().find(|t| t.name == "orders").unwrap();
        assert_eq!(orders.kind, ObjectKind::Table);
        let cols: Vec<(&str, &str)> = orders
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            cols,
            [
                ("id", "int"),
                ("customer_id", "int"),
                ("status", "nvarchar(20)"),
                ("total", "decimal(10,2)")
            ]
        );
        let view = cat.tables.iter().find(|t| t.name == "paid_orders").unwrap();
        assert_eq!(view.kind, ObjectKind::View);
        // A schema that does not exist: nothing.
        assert!(s.catalog(Some("no_such_schema")).await.unwrap().tables.is_empty());
    }
}

#[tokio::test]
async fn routines_procedures_and_functions() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let routines = s.list_routines(Some("fixture")).await.unwrap();
        let p = routines.iter().find(|r| r.name == "p_orders").unwrap();
        assert_eq!(p.kind, RoutineKind::Procedure);
        assert_eq!(p.schema.as_deref(), Some("fixture"));
        let f = routines.iter().find(|r| r.name == "f_total").unwrap();
        assert_eq!(f.kind, RoutineKind::Function);
        assert!(s.list_routines(None).await.unwrap().iter().all(|r| r.schema.as_deref() == Some("dbo")));
    }
}

#[tokio::test]
async fn counts_estimate_above_threshold_exact_below() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let orders = obj("fixture", "orders");
        assert_eq!(s.count_rows(&orders, 1000).await.unwrap(), RowCount::Exact(4));
        assert_eq!(s.count_rows(&orders, 2).await.unwrap(), RowCount::Estimate(4));
        let view = obj("fixture", "paid_orders");
        assert_eq!(s.count_rows(&view, 1000).await.unwrap(), RowCount::Exact(2));
        assert_eq!(s.count_rows(&view, 1).await.unwrap(), RowCount::Estimate(2));
    }
}

#[tokio::test]
async fn missing_table_is_not_found() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let missing = obj("fixture", "nope");
        assert_eq!(s.table_info(&missing).await.unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(s.count_rows(&missing, 10).await.unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(s.table_identity(&missing).await.unwrap_err().kind, ErrorKind::NotFound);
        // A procedure is not a table.
        let proc = obj("fixture", "p_orders");
        assert_eq!(s.table_info(&proc).await.unwrap_err().kind, ErrorKind::NotFound);
        assert!(!s.is_lost());
    }
}

/// #790 / #791: two sessions on the same server read the same server identity; a table
/// dropped and created again under its name, or whose columns changed, has another
/// identity; a new index does not change it.
#[tokio::test]
async fn table_and_server_identity() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let (a, b) = (session(url).await, session(url).await);
        let server = a.server_identity().expect("a server identity").to_string();
        assert_eq!(b.server_identity(), Some(server.as_str()));
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(&mut c, &format!("CREATE TABLE {q}.t (id int NOT NULL PRIMARY KEY)")).await;
        let t = obj(&name, "t");
        let first = a.table_info(&t).await.unwrap().identity.unwrap();
        assert!(first.starts_with(&format!("{server}/")), "{first}");
        assert_eq!(a.table_identity(&t).await.unwrap(), Some(first.clone()));
        assert_eq!(b.table_identity(&t).await.unwrap(), Some(first.clone()));
        // An index leaves it as it was; a column added changes it (review of #944).
        run(&mut c, &format!("CREATE INDEX ix_t ON {q}.t (id DESC)")).await;
        assert_eq!(a.table_identity(&t).await.unwrap(), Some(first.clone()));
        run(&mut c, &format!("ALTER TABLE {q}.t ADD extra int NULL")).await;
        let altered = a.table_identity(&t).await.unwrap();
        assert_ne!(altered, Some(first.clone()));
        assert_eq!(a.table_info(&t).await.unwrap().identity, altered);
        run(
            &mut c,
            &format!("DROP TABLE {q}.t; CREATE TABLE {q}.t (id int NOT NULL PRIMARY KEY)"),
        )
        .await;
        assert_ne!(a.table_identity(&t).await.unwrap(), Some(first));
        run(&mut c, &format!("DROP TABLE {q}.t; DROP SCHEMA {q}")).await;
    }
}

/// The account statements run on the server as written, as `sa` and as `reader`, and
/// answer text only (their mapping is unit-tested; the whole list and detail go through
/// `Session::query_cancellable`, Task 10).
#[tokio::test]
async fn account_statements_read_principals() {
    let Some(urls) = mssql_urls() else { return };
    let Some(reader) = mssql_reader_url() else { return };
    let [list, principal, member_of, _members, privileges] = accounts::sqlserver::ALL_SQL else {
        panic!("five statements");
    };
    for url in urls.iter().chain(std::iter::once(&reader)) {
        let s = session(url).await;
        let names: Vec<String> = s
            .rows(list, &[])
            .await
            .unwrap()
            .rows
            .iter()
            .map(|r| r.get::<&str, _>(0).unwrap().to_string())
            .collect();
        assert!(names.iter().any(|n| n == "reader"), "{names:?}");
        assert!(names.iter().any(|n| n == "db_datareader"), "{names:?}");
        let rows = s
            .rows(principal, &[SqlParam::Text("reader".into())])
            .await
            .unwrap()
            .rows;
        let id = rows[0].get::<&str, _>(0).unwrap().to_string();
        assert_eq!(rows[0].get::<&str, _>(1), Some("reader"));
        let roles: Vec<String> = s
            .rows(member_of, &[SqlParam::Text(id.clone())])
            .await
            .unwrap()
            .rows
            .iter()
            .map(|r| r.get::<&str, _>(0).unwrap().to_string())
            .collect();
        assert_eq!(roles, ["db_datareader"]);
        let grants = s.rows(privileges, &[SqlParam::Text(id)]).await.unwrap().rows;
        assert!(
            grants
                .iter()
                .any(|r| r.get::<&str, _>(2) == Some("CONNECT")),
            "CONNECT on the database"
        );
    }
}
