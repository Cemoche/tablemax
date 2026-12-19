//! SQL Server driver: connection, TLS, SSH, databases, schemas and objects (plan Task 8).
//!
//! Two kinds of tests:
//!
//! - Against the test SQL Server 2022 (`TABLEMAX_TEST_MSSQL_URLS`, login `sa`;
//!   `TABLEMAX_TEST_MSSQL_READER_URL`, login `reader`): each starts with
//!   `let Some(urls) = common::mssql_urls() else { return };` and runs in the SQL Server
//!   workflow of the CI (or locally with `TABLEMAX_TEST_SQLSERVER=1 pnpm test:rust`). The
//!   test sshd reaches that server as `mssql:1433`. Setup statements go through a
//!   connection of the test's own ([`raw`]), not through the driver.
//! - Against fake servers on 127.0.0.1 (another protocol, a server without encryption, one
//!   that sends too much, closes mid-login or never answers): no database, they run
//!   everywhere.
mod common;

use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use common::{mssql_params, mssql_reader_url, mssql_urls, ssl};
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::sqlserver::connect::{CA_ONE_CERTIFICATE, CONNECT_TIMEOUT};
use tablemax_lib::driver::sqlserver::errors;
use tablemax_lib::driver::sqlserver::{self, SqlServerSession};
use tablemax_lib::driver::tls::{self, SslMode, TlsState};
use tablemax_lib::driver::{
    self, ConnectParams, Dialect, DriverKind, ObjectKind, Session, SessionBase,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const DB: &str = "tablemax_test";
/// The password of the logins the tests create (fake, documented with the others).
const TEST_PASSWORD: &str = "Tablemax-test-1";

/// The catalog of the test server is shared by the tests of this file, which run at the
/// same time: `catalog_reads_do_not_wait_forever_on_a_lock` holds an uncommitted
/// `CREATE TABLE` (its catalog rows locked), and a browse of another test would then end
/// in its lock timeout (error 1222). That test takes this lock for writing, every test
/// that browses and expects rows takes it for reading.
static CATALOG: LazyLock<tokio::sync::RwLock<()>> = LazyLock::new(Default::default);

async fn connect(p: &ConnectParams) -> AppResult<Arc<SqlServerSession>> {
    sqlserver::connect(p).await
}

fn q(name: &str) -> String {
    quote_ident(Dialect::SqlServer, name)
}

/// A unique name suffix.
fn unique() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// `p` aimed at `localhost`, the name the test certificate holds (the URLs say 127.0.0.1).
fn localhost(mut p: ConnectParams) -> ConnectParams {
    p.host = "localhost".into();
    p
}

/// The first column of the first row of `sql`, as text.
async fn text(s: &SqlServerSession, sql: &str) -> Option<String> {
    let rows = s.rows(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {}", e.message));
    rows.rows
        .first()
        .and_then(|r| r.try_get::<&str, _>(0).unwrap().map(String::from))
}

/// The first column of the first row of `sql`, as an `int`.
async fn int(s: &SqlServerSession, sql: &str) -> Option<i32> {
    let rows = s.rows(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {}", e.message));
    rows.rows
        .first()
        .and_then(|r| r.try_get::<i32, _>(0).unwrap())
}

type Raw = tiberius::Client<Compat<TcpStream>>;

/// A connection of the test itself on `database` (setup, a second session that holds a
/// lock): `url`'s login over TLS without verification, dialed here, not by the driver.
async fn raw(url: &str, database: &str) -> Raw {
    let p = common::params_from_url(url, DriverKind::SqlServer);
    let mut config = tiberius::Config::new();
    config.host(&p.host);
    config.port(p.port);
    config.database(database);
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

/// Runs a batch on a test connection.
async fn run(c: &mut Raw, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// Drops a database the tests created, its sessions first.
async fn drop_database(admin: &mut Raw, name: &str) {
    let n = q(name);
    run(
        admin,
        &format!(
            "IF DB_ID({lit}) IS NOT NULL BEGIN \
             ALTER DATABASE {n} SET SINGLE_USER WITH ROLLBACK IMMEDIATE; DROP DATABASE {n}; END",
            lit = literal(name)
        ),
    )
    .await;
}

/// `N'…'` with `'` doubled.
fn literal(text: &str) -> String {
    format!("N'{}'", text.replace('\'', "''"))
}

// --- Against the test server -----------------------------------------------------------

#[tokio::test]
async fn connects_and_reports_version() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&mssql_params(url, ssl(SslMode::Require, None)))
            .await
            .unwrap();
        let version = s.server_version();
        let major: u32 = version.split('.').next().unwrap().parse().unwrap();
        assert!(major >= 11, "{version}");
        assert_eq!(s.server().major, major);
        assert!(
            (1..=4).contains(&s.server().engine_edition),
            "{:?}",
            s.server()
        );
        assert_eq!(s.dialect(), Dialect::SqlServer);
        assert_eq!(text(&s, "SELECT APP_NAME()").await.as_deref(), Some("TableMax"));
        assert_eq!(text(&s, "SELECT DB_NAME()").await.as_deref(), Some(DB));
        assert!(!s.is_lost());
        s.close().await.unwrap();
        assert!(s.is_lost());
        // Through the driver's entry point, with the experimental flag.
        let flags = tablemax_lib::flags::AppFlags {
            sqlserver: true,
            ..Default::default()
        };
        let any = driver::connect_with(&mssql_params(url, ssl(SslMode::Require, None)), flags)
            .await
            .unwrap();
        let sql = any.sql().unwrap();
        assert_eq!(sql.dialect(), Dialect::SqlServer);
        sql.close().await.unwrap();
    }
}

#[tokio::test]
async fn lists_databases_schemas_and_objects() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    for url in &urls {
        let s = connect(&mssql_params(url, ssl(SslMode::Require, None)))
            .await
            .unwrap();
        let databases = s.list_databases().await.unwrap();
        for db in [DB, "tablemax_other", "master"] {
            assert!(databases.contains(&db.to_string()), "{databases:?}");
        }
        let mut sorted = databases.clone();
        sorted.sort();
        assert_eq!(databases, sorted);

        let schemas = s.list_schemas().await.unwrap();
        for schema in ["dbo", "fixture"] {
            assert!(schemas.contains(&schema.to_string()), "{schemas:?}");
        }
        for hidden in ["sys", "INFORMATION_SCHEMA", "db_owner", "db_datareader"] {
            assert!(!schemas.contains(&hidden.to_string()), "{schemas:?}");
        }

        let objects = s.list_objects(Some("fixture")).await.unwrap();
        let seen: Vec<(&str, ObjectKind)> = objects
            .iter()
            .map(|o| (o.name.as_str(), o.kind))
            .collect();
        assert_eq!(
            seen,
            [
                ("customers", ObjectKind::Table),
                ("orders", ObjectKind::Table),
                ("paid_orders", ObjectKind::View),
            ]
        );
        assert!(objects.iter().all(|o| o.schema.as_deref() == Some("fixture")));
        // The default schema (`dbo` for `sa`): nothing from `sys`.
        for o in s.list_objects(None).await.unwrap() {
            assert_eq!(o.schema.as_deref(), Some("dbo"), "{o:?}");
        }
        assert!(s.list_objects(Some("sys")).await.unwrap().is_empty());
        assert!(
            s.list_objects(Some("no such schema"))
                .await
                .unwrap()
                .is_empty()
        );
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn restricted_login_lists_accessible_databases() {
    let Some(_) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let Some(reader) = mssql_reader_url() else { return };
    let s = connect(&mssql_params(&reader, ssl(SslMode::Require, None)))
        .await
        .unwrap();
    let databases = s.list_databases().await.unwrap();
    assert!(databases.contains(&DB.to_string()), "{databases:?}");
    assert!(
        !databases.contains(&"tablemax_other".to_string()),
        "{databases:?}"
    );
    assert!(s.list_schemas().await.unwrap().contains(&"fixture".to_string()));
    s.close().await.unwrap();
    // Opening the database it cannot open: NotFound, naming it.
    let mut p = mssql_params(&reader, ssl(SslMode::Require, None));
    p.database = Some("tablemax_other".into());
    let e = connect(&p).await.expect_err("no access");
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    assert!(e.message.contains("\"tablemax_other\""), "{}", e.message);
}

/// Without `VIEW ANY DATABASE` the list is partial, not an error.
#[tokio::test]
async fn login_without_view_any_database_gets_a_partial_list() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let login = format!("t_{}", unique());
    let mut admin = raw(&urls[0], "master").await;
    run(
        &mut admin,
        &format!(
            "CREATE LOGIN {} WITH PASSWORD = {}, CHECK_POLICY = OFF; \
             DENY VIEW ANY DATABASE TO {};",
            q(&login),
            literal(TEST_PASSWORD),
            q(&login)
        ),
    )
    .await;
    let mut p = mssql_params(&urls[0], ssl(SslMode::Require, None));
    p.user = login.clone();
    p.password = Some(TEST_PASSWORD.into());
    p.database = None;
    let s = connect(&p).await.unwrap();
    let databases = s.list_databases().await.unwrap();
    assert!(databases.contains(&"master".to_string()), "{databases:?}");
    assert!(!databases.contains(&DB.to_string()), "{databases:?}");
    s.close().await.unwrap();
    // The server may still hold the session a moment after it was closed.
    for attempt in 0.. {
        let dropped = match admin.simple_query(format!("DROP LOGIN {}", q(&login))).await {
            Ok(stream) => stream.into_results().await.is_ok(),
            Err(_) => false,
        };
        if dropped {
            break;
        }
        assert!(attempt < 20, "the test login could not be dropped");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test]
async fn tls_modes() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    for url in &urls {
        for (mode, ca) in [
            (SslMode::Disable, None),
            (SslMode::Prefer, None),
            (SslMode::Require, None),
            (SslMode::VerifyFull, Some("ca.pem")),
        ] {
            let p = localhost(mssql_params(url, ssl(mode, ca)));
            let s = connect(&p)
                .await
                .unwrap_or_else(|e| panic!("{mode:?}: {}", e.message));
            assert!(s.list_schemas().await.unwrap().contains(&"dbo".to_string()));
            s.close().await.unwrap();
        }
        // Verified against the system's roots: not trusted, the prompt of every TLS engine
        // (#588) with its fixed text.
        let e = connect(&localhost(mssql_params(url, ssl(SslMode::VerifyFull, None))))
            .await
            .expect_err("the test CA is not a system root");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, tls::CERT_UNTRUSTED);
        // The right CA, a name the certificate does not hold.
        let e = connect(&mssql_params(url, ssl(SslMode::VerifyFull, Some("ca.pem"))))
            .await
            .expect_err("127.0.0.1 is not in the certificate");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, tls::CERT_WRONG_HOST);
        // Another CA: nothing of the file's path in the message.
        let e = connect(&localhost(mssql_params(
            url,
            ssl(SslMode::VerifyFull, Some("foreign-ca.pem")),
        )))
        .await
        .expect_err("signed by another CA");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, tls::CERT_UNTRUSTED);
    }
}

/// `disable` encrypts the login only; every other mode encrypts the session.
#[tokio::test]
async fn disable_connects_with_clear_data() {
    let Some(urls) = mssql_urls() else { return };
    let encrypted = "SELECT encrypt_option FROM sys.dm_exec_connections WHERE session_id = @@SPID";
    for url in &urls {
        for (mode, ca, expected) in [
            (SslMode::Disable, None, "FALSE"),
            (SslMode::Prefer, None, "TRUE"),
            (SslMode::Require, None, "TRUE"),
            (SslMode::VerifyFull, Some("ca.pem"), "TRUE"),
        ] {
            let s = connect(&localhost(mssql_params(url, ssl(mode, ca))))
                .await
                .unwrap();
            assert_eq!(text(&s, encrypted).await.as_deref(), Some(expected), "{mode:?}");
            // What the session reports (#612).
            let state = match mode {
                SslMode::Disable => TlsState::Off,
                SslMode::VerifyFull => TlsState::Verified,
                _ => TlsState::Unverified,
            };
            assert_eq!(s.tls_state(), state, "{mode:?}");
            s.close().await.unwrap();
        }
    }
}

/// The CA file is checked before dialing: two certificates are refused with the plan's
/// text; a DER file of one certificate is read as DER.
#[tokio::test]
async fn ca_file_with_two_certificates_is_explained() {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let Some(urls) = mssql_urls() else { return };
    let dir = tempfile::tempdir().unwrap();
    let ca = std::fs::read(common::tls_file("ca.pem")).unwrap();
    let foreign = std::fs::read(common::tls_file("foreign-ca.pem")).unwrap();
    let der = CertificateDer::pem_slice_iter(&ca)
        .next()
        .unwrap()
        .unwrap()
        .to_vec();
    let foreign_der = CertificateDer::pem_slice_iter(&foreign)
        .next()
        .unwrap()
        .unwrap()
        .to_vec();
    let file = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    };
    let two_pem = file("two.pem", &[ca.clone(), foreign].concat());
    let two_der = file("two.der", &[der.clone(), foreign_der].concat());
    let one_der = file("ca.der", &der);
    let der_as_crt = file("ca.crt", &der);
    for url in &urls {
        let with_ca = |path: &str| {
            let mut p = localhost(mssql_params(url, ssl(SslMode::VerifyFull, None)));
            p.ssl.ca_file = Some(path.to_string());
            p
        };
        for path in [&two_pem, &two_der] {
            let e = connect(&with_ca(path)).await.expect_err("two certificates");
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.starts_with(CA_ONE_CERTIFICATE), "{}", e.message);
        }
        let e = connect(&with_ca(&der_as_crt)).await.expect_err("DER in a .crt");
        assert!(e.message.contains(".der"), "{}", e.message);
        let s = connect(&with_ca(&one_der)).await.unwrap();
        s.close().await.unwrap();
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn through_ssh_tunnel() {
    let Some(_) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["ssh_tunnel_child", "--exact", "--ignored", "--nocapture"]);
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "ssh_tunnel_child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Through an SSH tunnel: connections are channels of the tunnel, this process listens on
/// no port, and TLS verifies the host the user typed (`mssql`, as the SSH server reaches
/// it). Alone in a child process: the fake servers of this file listen.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run by through_ssh_tunnel in a child process of its own"]
async fn ssh_tunnel_child() {
    use common::listening_ports;
    use tablemax_lib::ssh::known_hosts::KnownHosts;
    use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, open_tunnel};
    let Some(urls) = mssql_urls() else { return };
    assert_eq!(listening_ports(), [0u16; 0]);
    let (host, port) = common::ssh_addr();
    let target = SshTarget {
        host,
        port,
        user: "tunnel".into(),
        auth: SshAuthMaterial::Password("tunnel-pass".into()),
        host_keys: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let policy = |accept| HostKeyPolicy {
        known_hosts: KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
        accept_fingerprint: accept,
    };
    let tunnel = match open_tunnel(&target, "mssql", 1433, &policy(None)).await {
        Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
            open_tunnel(&target, "mssql", 1433, &policy(Some(e.message)))
                .await
                .unwrap()
        }
        other => other.unwrap(),
    };
    let via = |mode, ca: Option<&str>, host: &str| {
        let mut p = mssql_params(&urls[0], ssl(mode, ca));
        p.host = host.into();
        p.port = 1433;
        p.tunnel = Some(tunnel.clone());
        p
    };
    for (mode, ca) in [
        (SslMode::Prefer, None),
        (SslMode::Require, None),
        (SslMode::VerifyFull, Some("ca.pem")),
    ] {
        let s = connect(&via(mode, ca, "mssql"))
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: {}", e.message));
        assert!(s.list_databases().await.unwrap().contains(&DB.to_string()));
        assert_eq!(listening_ports(), [0u16; 0], "{mode:?}");
        s.close().await.unwrap();
    }
    // The name checked is the host the user typed, not where the tunnel leads.
    let e = connect(&via(SslMode::VerifyFull, Some("ca.pem"), "127.0.0.1"))
        .await
        .expect_err("127.0.0.1 is not in the certificate");
    assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
    assert_eq!(e.message, tls::CERT_WRONG_HOST);
    tunnel.close().await;
    assert_eq!(listening_ports(), [0u16; 0]);
}

#[tokio::test]
async fn wrong_password_is_auth_error() {
    let Some(urls) = mssql_urls() else { return };
    let wrong = format!("Wrong-{}", unique());
    for url in &urls {
        let mut p = mssql_params(url, ssl(SslMode::Require, None));
        p.password = Some(wrong.clone());
        let e = connect(&p).await.expect_err("wrong password");
        assert_eq!(e.kind, ErrorKind::Auth);
        assert_eq!(e.message, errors::AUTH_FAILED);
        assert!(!format!("{e:?}").contains(&wrong));
        // `disable` too: the login is encrypted, the answer the same.
        p.ssl = ssl(SslMode::Disable, None);
        let e = connect(&p).await.expect_err("wrong password");
        assert_eq!(e.kind, ErrorKind::Auth);
    }
}

#[tokio::test]
async fn unknown_database_is_not_found() {
    let Some(urls) = mssql_urls() else { return };
    let name = format!("t_missing_{}", unique());
    for url in &urls {
        let mut p = mssql_params(url, ssl(SslMode::Require, None));
        p.database = Some(name.clone());
        let e = connect(&p).await.expect_err("no such database");
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
        assert!(e.message.contains(&name), "{}", e.message);
    }
}

#[tokio::test]
async fn session_options_match_odbc_defaults() {
    let Some(urls) = mssql_urls() else { return };
    for url in &urls {
        let s = connect(&mssql_params(url, ssl(SslMode::Require, None)))
            .await
            .unwrap();
        for (option, on) in [
            ("ANSI_WARNINGS", 1),
            ("ANSI_NULLS", 1),
            ("ANSI_PADDING", 1),
            ("QUOTED_IDENTIFIER", 1),
            ("CONCAT_NULL_YIELDS_NULL", 1),
            ("ARITHABORT", 1),
            ("NUMERIC_ROUNDABORT", 0),
        ] {
            let sql = format!("SELECT CAST(SESSIONPROPERTY('{option}') AS int)");
            assert_eq!(int(&s, &sql).await, Some(on), "{option}");
        }
        // Left at the server's defaults: XACT_ABORT off (bit 16384 of @@OPTIONS),
        // IMPLICIT_TRANSACTIONS off (bit 2), no lock timeout.
        assert_eq!(int(&s, "SELECT @@OPTIONS & 16384").await, Some(0));
        assert_eq!(int(&s, "SELECT @@OPTIONS & 2").await, Some(0));
        assert_eq!(int(&s, "SELECT @@LOCK_TIMEOUT").await, Some(-1));
        s.close().await.unwrap();
    }
}

/// A `SET` inside a statement of `rows` (sp_executesql) ends with it: the catalog reads'
/// `LOCK_TIMEOUT` never stays on the session.
#[tokio::test]
async fn catalog_lock_timeout_stays_in_the_statement() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let s = connect(&mssql_params(&urls[0], ssl(SslMode::Require, None)))
        .await
        .unwrap();
    assert_eq!(
        int(&s, "SET LOCK_TIMEOUT 1234; SELECT @@LOCK_TIMEOUT").await,
        Some(1234)
    );
    assert_eq!(int(&s, "SELECT @@LOCK_TIMEOUT").await, Some(-1));
    s.list_databases().await.unwrap();
    s.list_schemas().await.unwrap();
    s.list_objects(Some("fixture")).await.unwrap();
    assert_eq!(int(&s, "SELECT @@LOCK_TIMEOUT").await, Some(-1));
    s.close().await.unwrap();
}

/// Another session's uncommitted `CREATE TABLE` does not make the browse wait forever: the
/// read ends within the lock timeout (rows or a lock error), and the session stays usable.
#[tokio::test]
async fn catalog_reads_do_not_wait_forever_on_a_lock() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.write().await;
    let schema = format!("t_{}", unique());
    let mut admin = raw(&urls[0], DB).await;
    run(&mut admin, &format!("CREATE SCHEMA {}", q(&schema))).await;
    let mut holder = raw(&urls[0], DB).await;
    run(
        &mut holder,
        &format!(
            "BEGIN TRANSACTION; CREATE TABLE {}.[held] (id int); CREATE TABLE dbo.{} (id int);",
            q(&schema),
            q(&format!("{schema}_held"))
        ),
    )
    .await;
    let s = connect(&mssql_params(&urls[0], ssl(SslMode::Require, None)))
        .await
        .unwrap();
    for read in ["objects", "schemas", "databases"] {
        let started = Instant::now();
        let outcome = match read {
            "objects" => s.list_objects(Some(&schema)).await.map(drop),
            "schemas" => s.list_schemas().await.map(drop),
            _ => s.list_databases().await.map(drop),
        };
        assert!(started.elapsed() < Duration::from_secs(10), "{read}");
        if let Err(e) = outcome {
            assert_eq!(e.kind, ErrorKind::Query, "{read}: {}", e.message);
            assert!(e.message.contains("(error 1222"), "{read}: {}", e.message);
        }
        assert!(!s.is_lost());
    }
    run(&mut holder, "ROLLBACK TRANSACTION").await;
    assert!(s.list_objects(Some(&schema)).await.unwrap().is_empty());
    s.close().await.unwrap();
    run(&mut admin, &format!("DROP SCHEMA {}", q(&schema))).await;
}

/// Names are data: schemas, tables and databases named with `]`, `'`, `"`, a newline, a
/// keyword, at the length limit, are listed as they are and opened by name.
#[tokio::test]
async fn odd_names_are_data() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let r = unique();
    let odd_schema = format!("t_{r}]x'y\"z\nw");
    let long_schema = format!("t_{r}{}", "s".repeat(128 - 2 - 32));
    let tables = [
        "a]b".to_string(),
        "it's".to_string(),
        "\"q\"".to_string(),
        "select".to_string(),
        "t".repeat(128),
    ];
    let mut admin = raw(&urls[0], DB).await;
    for schema in [&odd_schema, &long_schema] {
        run(&mut admin, &format!("CREATE SCHEMA {}", q(schema))).await;
        for table in &tables {
            run(
                &mut admin,
                &format!("CREATE TABLE {}.{} (id int)", q(schema), q(table)),
            )
            .await;
        }
        run(
            &mut admin,
            &format!("CREATE VIEW {}.{} AS SELECT 1 AS one", q(schema), q("v]1")),
        )
        .await;
    }
    // Databases: odd characters, a keyword, the longest name SQL Server takes without a
    // log file name of its own (123).
    let databases = [
        format!("t_{r}]a'b\"c\nd"),
        "select".to_string(),
        format!("t_{r}_{}", "x".repeat(123 - 3 - 32)),
    ];
    let mut master = raw(&urls[0], "master").await;
    for db in &databases {
        drop_database(&mut master, db).await;
        run(&mut master, &format!("CREATE DATABASE {}", q(db))).await;
    }

    let s = connect(&mssql_params(&urls[0], ssl(SslMode::Require, None)))
        .await
        .unwrap();
    let schemas = s.list_schemas().await.unwrap();
    for schema in [&odd_schema, &long_schema] {
        assert!(schemas.contains(schema), "{schema:?} in {schemas:?}");
        let objects = s.list_objects(Some(schema)).await.unwrap();
        let mut expected: Vec<(String, ObjectKind)> = tables
            .iter()
            .map(|t| (t.clone(), ObjectKind::Table))
            .chain([("v]1".to_string(), ObjectKind::View)])
            .collect();
        expected.sort_by(|a, b| a.0.cmp(&b.0));
        let got: Vec<(String, ObjectKind)> =
            objects.iter().map(|o| (o.name.clone(), o.kind)).collect();
        assert_eq!(got, expected);
        assert!(objects.iter().all(|o| o.schema.as_deref() == Some(schema.as_str())));
    }
    let listed = s.list_databases().await.unwrap();
    s.close().await.unwrap();
    for db in &databases {
        assert!(listed.contains(db), "{db:?} in {listed:?}");
        let mut p = mssql_params(&urls[0], ssl(SslMode::Require, None));
        p.database = Some(db.clone());
        let on = connect(&p).await.unwrap_or_else(|e| panic!("{db:?}: {}", e.message));
        assert_eq!(text(&on, "SELECT DB_NAME()").await.as_ref(), Some(db));
        on.close().await.unwrap();
    }

    for db in &databases {
        drop_database(&mut master, db).await;
    }
    for schema in [&odd_schema, &long_schema] {
        run(&mut admin, &format!("DROP VIEW {}.{}", q(schema), q("v]1"))).await;
        for table in &tables {
            run(&mut admin, &format!("DROP TABLE {}.{}", q(schema), q(table))).await;
        }
        run(&mut admin, &format!("DROP SCHEMA {}", q(schema))).await;
    }
}

/// Offline and single-user databases are left out of the list without being waited for.
#[tokio::test]
async fn offline_and_single_user_databases_do_not_hang_the_list() {
    let Some(urls) = mssql_urls() else { return };
    let _catalog = CATALOG.read().await;
    let r = unique();
    let offline = format!("t_off_{r}");
    let single = format!("t_single_{r}");
    let mut master = raw(&urls[0], "master").await;
    run(&mut master, &format!("CREATE DATABASE {}", q(&offline))).await;
    run(&mut master, &format!("CREATE DATABASE {}", q(&single))).await;
    run(
        &mut master,
        &format!("ALTER DATABASE {} SET OFFLINE WITH ROLLBACK IMMEDIATE", q(&offline)),
    )
    .await;
    // Another session is the single user.
    let mut holder = raw(&urls[0], &single).await;
    run(
        &mut holder,
        &format!("ALTER DATABASE {} SET SINGLE_USER WITH ROLLBACK IMMEDIATE", q(&single)),
    )
    .await;

    let s = connect(&mssql_params(&urls[0], ssl(SslMode::Require, None)))
        .await
        .unwrap();
    let started = Instant::now();
    let listed = s.list_databases().await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(!listed.contains(&offline), "{listed:?}");
    assert!(!listed.contains(&single), "{listed:?}");
    assert!(listed.contains(&DB.to_string()));
    s.close().await.unwrap();

    run(
        &mut holder,
        &format!("ALTER DATABASE {} SET MULTI_USER; USE master;", q(&single)),
    )
    .await;
    drop(holder);
    run(&mut master, &format!("ALTER DATABASE {} SET ONLINE", q(&offline))).await;
    drop_database(&mut master, &offline).await;
    drop_database(&mut master, &single).await;
}

// --- Against fake servers --------------------------------------------------------------

/// The password of the fake servers' tests: never in an error.
const FAKE_PASSWORD: &str = "Fake-S3cret-pw";

/// Params for a fake server on 127.0.0.1:`port`.
fn fake_params(port: u16, mode: SslMode) -> ConnectParams {
    let mut p = common::params_from_url(
        &format!("sqlserver://sa:{FAKE_PASSWORD}@127.0.0.1:{port}/master"),
        DriverKind::SqlServer,
    );
    p.ssl.mode = mode;
    p
}

/// A server on 127.0.0.1 that runs `serve` on its first connection.
async fn fake_server<F, Fut, T>(serve: F) -> (u16, tokio::task::JoinHandle<T>)
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve(stream).await
    });
    (port, task)
}

/// One client message, all its packets: its packet type (None at the end of the stream).
async fn read_message(s: &mut TcpStream) -> Option<u8> {
    loop {
        let mut header = [0u8; 8];
        s.read_exact(&mut header).await.ok()?;
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        let mut body = vec![0u8; length.saturating_sub(8)];
        s.read_exact(&mut body).await.ok()?;
        if header[1] & 0x01 != 0 {
            return Some(header[0]);
        }
    }
}

const PRELOGIN: u8 = 0x12;
const LOGIN7: u8 = 0x10;

/// A pre-login answer with `encryption` as its flag (0 off, 1 on, 2 not supported).
fn prelogin_answer(encryption: u8) -> Vec<u8> {
    let mut payload = vec![0x00, 0, 11, 0, 6, 0x01, 0, 17, 0, 1, 0xFF];
    payload.extend_from_slice(&[16, 0, 0x10, 0x00, 0, 0, encryption]);
    let mut out = vec![0x04, 0x01];
    out.extend_from_slice(&((payload.len() + 8) as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 1, 0]);
    out.extend(payload);
    out
}

fn no_password(message: &str) {
    assert!(!message.contains(FAKE_PASSWORD), "{message}");
}

#[tokio::test]
async fn other_protocols_are_not_sql_server() {
    let ssh: &[u8] = b"SSH-2.0-OpenSSH_9.6\r\n";
    let http: &[u8] = b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n";
    let postgres: &[u8] = b"E\0\0\0\x1fSFATAL\0Minvalid length\0\0";
    for (name, banner, first) in [
        ("ssh", ssh, true),
        ("http", http, false),
        ("postgres", postgres, false),
    ] {
        let (port, server) = fake_server(move |mut s| async move {
            if first {
                let _ = s.write_all(banner).await;
            }
            let mut buf = [0u8; 64];
            let _ = s.read(&mut buf).await;
            let _ = s.write_all(banner).await;
            let mut rest = Vec::new();
            let _ = s.read_to_end(&mut rest).await;
        })
        .await;
        let started = Instant::now();
        let e = connect(&fake_params(port, SslMode::Require))
            .await
            .expect_err(name);
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        assert_eq!(e.kind, ErrorKind::Connection, "{name}");
        assert!(
            e.message.contains("did not answer as SQL Server"),
            "{name}: {}",
            e.message
        );
        no_password(&e.message);
        server.await.unwrap();
    }
    // A server that reads and closes without a word (PostgreSQL does on a startup packet
    // it cannot read).
    let (port, server) = fake_server(|mut s| async move {
        let mut buf = [0u8; 64];
        let _ = s.read(&mut buf).await;
    })
    .await;
    let e = connect(&fake_params(port, SslMode::Require))
        .await
        .expect_err("closed");
    assert_eq!(e.message, errors::CLOSED_WITHOUT_ANSWER);
    server.await.unwrap();
}

/// A server without encryption gets the pre-login and nothing else, whatever the mode:
/// the login, with the password, is never sent.
#[tokio::test]
async fn no_login_to_a_server_without_encryption() {
    for mode in [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyFull,
    ] {
        let (port, server) = fake_server(|mut s| async move {
            let first = read_message(&mut s).await;
            s.write_all(&prelogin_answer(2)).await.unwrap();
            (first, read_message(&mut s).await)
        })
        .await;
        let e = connect(&fake_params(port, mode))
            .await
            .expect_err("no encryption");
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_eq!(e.message, errors::NO_ENCRYPTION, "{mode:?}");
        let (first, next) = server.await.unwrap();
        assert_eq!(first, Some(PRELOGIN));
        assert_eq!(next, None, "{mode:?}: nothing after the pre-login");
    }
}

/// `prefer` against a server that would encrypt the login only: refused with what to do,
/// never downgraded; no login sent.
#[tokio::test]
async fn prefer_never_falls_back_to_login_only_encryption() {
    let (port, server) = fake_server(|mut s| async move {
        read_message(&mut s).await;
        s.write_all(&prelogin_answer(0)).await.unwrap();
        read_message(&mut s).await
    })
    .await;
    let e = connect(&fake_params(port, SslMode::Prefer))
        .await
        .expect_err("login-only server");
    assert_eq!(e.message, errors::LOGIN_ONLY_ENCRYPTION);
    assert_ne!(server.await.unwrap(), Some(LOGIN7));
}

/// The first bytes of the next client message after the pre-login: its packet type and the
/// start of its body.
async fn read_message_start(s: &mut TcpStream) -> Option<(u8, u8)> {
    let mut header = [0u8; 8];
    s.read_exact(&mut header).await.ok()?;
    let mut first = [0u8; 1];
    s.read_exact(&mut first).await.ok()?;
    Some((header[0], first[0]))
}

/// TLS record type of a handshake message (ClientHello).
const TLS_HANDSHAKE: u8 = 0x16;

/// `require` and `verify-full` against a server that answers the pre-login with
/// `ENCRYPT_OFF`: the client goes on with a TLS handshake inside a pre-login packet, never a
/// login in clear text (pins tiberius-ng's negotiation, whose catch-all turns that answer
/// into full encryption).
#[tokio::test]
async fn encrypt_off_answer_gets_tls_never_a_clear_login() {
    for mode in [SslMode::Require, SslMode::VerifyFull] {
        let (port, server) = fake_server(|mut s| async move {
            read_message(&mut s).await;
            s.write_all(&prelogin_answer(0)).await.unwrap();
            read_message_start(&mut s).await
        })
        .await;
        let e = connect(&fake_params(port, mode))
            .await
            .expect_err("the fake server ends there");
        no_password(&e.message);
        let next = server.await.unwrap();
        assert_eq!(next, Some((PRELOGIN, TLS_HANDSHAKE)), "{mode:?}");
        assert_ne!(next.map(|(kind, _)| kind), Some(LOGIN7), "{mode:?}");
    }
}

#[tokio::test]
async fn a_huge_prelogin_answer_is_bounded() {
    let (port, server) = fake_server(|mut s| async move {
        read_message(&mut s).await;
        // Packets of 64 KiB that never end the message.
        let mut packet = vec![0x04, 0x00, 0xFF, 0xFF, 0, 0, 1, 0];
        packet.resize(65_535, 0);
        let mut sent = 0usize;
        while s.write_all(&packet).await.is_ok() {
            sent += packet.len();
            if sent > 64 * 1024 * 1024 {
                break;
            }
        }
        sent
    })
    .await;
    let started = Instant::now();
    let e = connect(&fake_params(port, SslMode::Require))
        .await
        .expect_err("too much");
    assert_eq!(e.message, errors::TOO_MUCH_AT_LOGIN);
    assert!(started.elapsed() < Duration::from_secs(10));
    let sent = server.await.unwrap();
    assert!(sent < 32 * 1024 * 1024, "the client stopped reading: {sent}");
}

#[tokio::test]
async fn a_server_closing_mid_login_is_explained() {
    let (port, server) = fake_server(|mut s| async move {
        read_message(&mut s).await;
        s.write_all(&prelogin_answer(1)).await.unwrap();
        // The TLS client hello, in a pre-login packet; then the server goes away.
        read_message(&mut s).await
    })
    .await;
    let e = connect(&fake_params(port, SslMode::Require))
        .await
        .expect_err("closed");
    assert_eq!(e.message, errors::CLOSED_DURING_LOGIN);
    assert_eq!(server.await.unwrap(), Some(PRELOGIN));
}

/// A server that accepts and never answers: the attempt ends after `CONNECT_TIMEOUT`.
#[tokio::test]
async fn a_silent_server_times_out() {
    let (port, server) = fake_server(|mut s| async move {
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest).await;
    })
    .await;
    let started = Instant::now();
    let e = connect(&fake_params(port, SslMode::Require))
        .await
        .expect_err("timed out");
    let took = started.elapsed();
    assert_eq!(e.message, errors::NO_ANSWER);
    assert!(took >= CONNECT_TIMEOUT && took < CONNECT_TIMEOUT + Duration::from_secs(5));
    // The connection was closed when the attempt ended.
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("closed")
        .unwrap();
}

/// Dropping a connection attempt closes its connection at once.
#[tokio::test]
async fn a_dropped_attempt_closes_its_connection() {
    let (port, server) = fake_server(|mut s| async move {
        read_message(&mut s).await;
        let mut rest = Vec::new();
        let _ = s.read_to_end(&mut rest).await;
    })
    .await;
    let p = fake_params(port, SslMode::Require);
    assert!(
        tokio::time::timeout(Duration::from_millis(500), connect(&p))
            .await
            .is_err()
    );
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .expect("the server saw the connection close")
        .unwrap();
}
