//! SQL Server table and view DDL (plan Task 12), against the test SQL Server
//! (`TABLEMAX_TEST_MSSQL_URLS`, login `sa`). Each test starts with
//! `let Some(urls) = common::mssql_urls() else { return };` and runs in the SQL Server
//! workflow of the CI. A test creates its own schemas `t_<random>` in `tablemax_test`
//! through a connection of its own ([`raw`]) and drops them at the end.
mod common;

use std::sync::Arc;

use common::{mssql_params, mssql_urls, ssl};
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::sqlserver::{self, SqlServerSession};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{Dialect, DriverKind, ObjectRef, Session};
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

/// Runs a script batch by batch (`GO` lines), as `sqlcmd` would.
async fn run_script(c: &mut Raw, script: &str) {
    let mut batch = String::new();
    for line in script.lines() {
        if line.trim().eq_ignore_ascii_case("GO") {
            if !batch.trim().is_empty() {
                run(c, &batch).await;
            }
            batch.clear();
        } else {
            batch.push_str(line);
            batch.push('\n');
        }
    }
    if !batch.trim().is_empty() {
        run(c, &batch).await;
    }
}

/// The parent table a rich table references, in the schema `q`.
fn parent_sql(q: &str) -> String {
    format!("CREATE TABLE {q}.parent (id int NOT NULL CONSTRAINT pk_parent PRIMARY KEY, code char(3) NOT NULL CONSTRAINT uq_parent_code UNIQUE)")
}

#[tokio::test]
async fn generated_ddl_recreates_the_table() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (a, qa) = schema(&mut c).await;
        let (b, qb) = schema(&mut c).await;
        run(&mut c, &parent_sql(&qa)).await;
        run(&mut c, &parent_sql(&qb)).await;
        run(
            &mut c,
            &format!(
                "CREATE TABLE {qa}.[rich ]]t] (
                   id int IDENTITY(10, 5) NOT NULL,
                   line smallint NOT NULL,
                   parent_id int NULL,
                   parent_code char(3) NULL,
                   label nvarchar(50) COLLATE Latin1_General_100_CS_AS NOT NULL
                     CONSTRAINT df_label DEFAULT N'it''s',
                   qty int NOT NULL CONSTRAINT df_qty DEFAULT ((1)),
                   price decimal(12, 2) NULL,
                   total AS (qty * price) PERSISTED,
                   half AS (qty / 2),
                   at datetime2(3) NOT NULL CONSTRAINT df_at DEFAULT sysdatetime(),
                   g uniqueidentifier ROWGUIDCOL NOT NULL CONSTRAINT df_g DEFAULT newid(),
                   rare int SPARSE NULL,
                   body varbinary(max) NULL,
                   version rowversion,
                   CONSTRAINT pk_rich PRIMARY KEY CLUSTERED (id, line DESC),
                   CONSTRAINT uq_rich_g UNIQUE NONCLUSTERED (g),
                   CONSTRAINT ck_qty CHECK (qty > 0),
                   CONSTRAINT ck_price CHECK (price >= 0),
                   CONSTRAINT fk_parent FOREIGN KEY (parent_id) REFERENCES {qa}.parent (id)
                     ON DELETE CASCADE ON UPDATE NO ACTION,
                   CONSTRAINT fk_code FOREIGN KEY (parent_code) REFERENCES {qa}.parent (code)
                     ON DELETE NO ACTION ON UPDATE CASCADE
                 );
                 CREATE NONCLUSTERED INDEX ix_filtered ON {qa}.[rich ]]t] (qty DESC, line)
                   INCLUDE (label, price) WHERE qty > 10;
                 CREATE UNIQUE INDEX ux_label ON {qa}.[rich ]]t] (label);
                 CREATE INDEX ix_off ON {qa}.[rich ]]t] (price);
                 ALTER INDEX ix_off ON {qa}.[rich ]]t] DISABLE;
                 ALTER TABLE {qa}.[rich ]]t] NOCHECK CONSTRAINT ck_price;"
            ),
        )
        .await;
        let s = session(url).await;
        let ddl_a = s.table_ddl(&obj(&a, "rich ]t")).await.unwrap();
        for part in [
            "[id] int IDENTITY(10, 5) NOT NULL",
            "COLLATE Latin1_General_100_CS_AS NOT NULL CONSTRAINT [df_label] DEFAULT (N'it''s')",
            "[total] AS ([qty]*[price]) PERSISTED",
            "[g] uniqueidentifier ROWGUIDCOL NOT NULL",
            "[rare] int SPARSE NULL",
            "[version] rowversion NOT NULL",
            "CONSTRAINT [pk_rich] PRIMARY KEY CLUSTERED ([id], [line] DESC)",
            "CONSTRAINT [ck_qty] CHECK ([qty]>(0))",
            "ON DELETE NO ACTION ON UPDATE CASCADE",
            "INCLUDE ([label], [price]) WHERE ([qty]>(10))",
            "CREATE UNIQUE NONCLUSTERED INDEX [ux_label]",
            "DISABLE;",
            "NOCHECK CONSTRAINT [ck_price];",
        ] {
            assert!(ddl_a.contains(part), "{part} not in\n{ddl_a}");
        }
        assert!(ddl_a.starts_with("CREATE TABLE "), "nothing to note:\n{ddl_a}");

        // Replayed in the other schema, it makes the same table.
        run_script(&mut c, &ddl_a.replace(&qa, &qb)).await;
        let ddl_b = s.table_ddl(&obj(&b, "rich ]t")).await.unwrap();
        assert_eq!(ddl_b.replace(&qb, &qa), ddl_a);
        let info = |schema: &str, other: &str| {
            let s = s.clone();
            let schema = schema.to_string();
            let other = other.to_string();
            async move {
                let mut info = s.table_info(&obj(&schema, "rich ]t")).await.unwrap();
                info.identity = None;
                serde_json::to_string(&info).unwrap().replace(&schema, &other)
            }
        };
        assert_eq!(info(&b, &a).await, info(&a, &a).await);

        run(
            &mut c,
            &format!(
                "DROP TABLE {qa}.[rich ]]t]; DROP TABLE {qb}.[rich ]]t]; DROP TABLE {qa}.parent; \
                 DROP TABLE {qb}.parent; DROP SCHEMA {qa}; DROP SCHEMA {qb}"
            ),
        )
        .await;
    }
}

#[tokio::test]
async fn view_ddl_is_the_stored_definition() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let mut c = raw(url).await;
        let (name, q) = schema(&mut c).await;
        run(&mut c, &parent_sql(&q)).await;
        let definition = format!(
            "CREATE VIEW {q}.[codes]\nAS\n  -- as typed, comments kept\n  SELECT p.id, p.code FROM {q}.parent AS p WHERE p.id > 0\n"
        );
        run(&mut c, &definition).await;
        run(&mut c, &format!("CREATE VIEW {q}.hidden WITH ENCRYPTION AS SELECT 1 AS x")).await;
        let s = session(url).await;
        assert_eq!(s.table_ddl(&obj(&name, "codes")).await.unwrap(), definition);
        let encrypted = s.table_ddl(&obj(&name, "hidden")).await.unwrap();
        assert!(encrypted.starts_with("-- ") && encrypted.contains("encrypted"), "{encrypted}");
        assert!(!encrypted.contains("SELECT"), "{encrypted}");
        run(
            &mut c,
            &format!("DROP VIEW {q}.codes; DROP VIEW {q}.hidden; DROP TABLE {q}.parent; DROP SCHEMA {q}"),
        )
        .await;
    }
}

#[tokio::test]
async fn missing_object_is_not_found() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = session(url).await;
        let err = s.table_ddl(&obj("dbo", "no_such_table_here")).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        let err = s.table_ddl(&obj("no_such_schema", "t")).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }
}
