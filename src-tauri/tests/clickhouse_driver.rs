//! The ClickHouse session (`driver::clickhouse::session`, Task 7 of the ClickHouse plan)
//! against the test server: connection probe, databases, objects, catalog, counts, typed
//! parameters, TLS, SSH and cancel. Every test loops over `TABLEMAX_TEST_CLICKHOUSE_URLS`;
//! the TLS port and the reader are those of the first server. Data is created by the test
//! in a database `tmx_ch_<random>` (or a table `tmx_ch_<random>` of `tablemax_test` for the
//! reader) and dropped at the end.
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{clickhouse_reader_url, clickhouse_tls_port, clickhouse_urls, ssl};
use tablemax_lib::driver::clickhouse::http::{ChRequest, Chunk, HttpClient, HttpTarget, abort_pair};
use tablemax_lib::driver::clickhouse::session::ClickHouseSession;
use tablemax_lib::driver::query::{SqlParam, Statement};
use tablemax_lib::driver::tls::{SslMode, TlsState};
use tablemax_lib::driver::{
    ConnectParams, DbObject, DriverKind, ObjectKind, ObjectRef, RowCount, Session, SessionBase,
};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::relay::Route;
use tablemax_lib::value::CellValue;

fn params(url: &str) -> ConnectParams {
    let mut p = common::params_from_url(url, DriverKind::ClickHouse);
    p.ssl = ssl(SslMode::Disable, None);
    p
}

async fn connect(url: &str) -> ClickHouseSession {
    ClickHouseSession::connect(&params(url))
        .await
        .unwrap_or_else(|e| panic!("connect {url}: {:?} {}", e.kind, e.message))
}

/// A plain client of the server of `url`, for the test's own setup and checks.
fn admin(url: &str) -> HttpClient {
    let p = params(url);
    HttpClient::new(HttpTarget {
        route: Route {
            host: p.host.clone(),
            port: p.port,
            traffic: Arc::default(),
            tunnel: None,
        },
        tls: None,
        host: p.host,
        port: p.port,
        user: p.user,
        password: p.password,
    })
    .unwrap()
}

/// Runs `sql` as the test's owner and returns the body (it must succeed).
async fn run(c: &HttpClient, sql: &str) -> String {
    let req = ChRequest {
        sql: sql.into(),
        params: Vec::new(),
        settings: Vec::new(),
        query_id: format!("tablemax-{}", uuid::Uuid::new_v4()),
        database: None,
        session: None,
        retry_safe: false,
    };
    let signal = abort_pair().1;
    let mut resp = c
        .send(&req, &signal)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {:?} {}", e.kind, e.message));
    let mut body = Vec::new();
    loop {
        match resp.next_chunk(&signal).await.unwrap() {
            Chunk::Data(b) => body.extend_from_slice(&b),
            Chunk::End => break,
            Chunk::Broken => panic!("{sql}: broken body"),
        }
    }
    String::from_utf8(body).unwrap()
}

fn unique(prefix: &str) -> String {
    format!("{prefix}_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// A database with a MergeTree table (`events`, 5 rows), a view on it (`v`), a
/// materialized view with an inner table (`mv`), a dictionary (`dict`) and a `Log`
/// table (`logt`, 3 rows).
async fn dataset(c: &HttpClient) -> String {
    let db = unique("tmx_ch");
    for sql in [
        format!("CREATE DATABASE {db}"),
        format!(
            "CREATE TABLE {db}.events (id UInt64, name String, at DateTime) \
             ENGINE = MergeTree ORDER BY id"
        ),
        format!("INSERT INTO {db}.events SELECT number, toString(number), now() FROM numbers(5)"),
        format!("CREATE VIEW {db}.v AS SELECT id, name FROM {db}.events"),
        format!(
            "CREATE MATERIALIZED VIEW {db}.mv ENGINE = MergeTree ORDER BY id \
             AS SELECT id FROM {db}.events"
        ),
        format!(
            "CREATE DICTIONARY {db}.dict (id UInt64, name String) PRIMARY KEY id \
             SOURCE(CLICKHOUSE(DB '{db}' TABLE 'events')) LAYOUT(FLAT()) LIFETIME(0)"
        ),
        format!("CREATE TABLE {db}.logt (n UInt8) ENGINE = Log"),
        format!("INSERT INTO {db}.logt VALUES (1), (2), (3)"),
    ] {
        run(c, &sql).await;
    }
    db
}

async fn drop_db(c: &HttpClient, db: &str) {
    run(c, &format!("DROP DATABASE IF EXISTS {db} SYNC")).await;
}

fn obj(db: &str, name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(db.into()),
        name: name.into(),
    }
}

#[tokio::test]
async fn connects_and_reports_version_and_readonly_level() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        assert!(
            s.server_version().starts_with("ClickHouse 2"),
            "{}",
            s.server_version()
        );
        assert_eq!(s.server_readonly(), 0);
        assert_eq!(s.user(), "tablemax");
        assert_eq!(s.current_database(), "tablemax_test");
        assert_eq!(s.dialect(), tablemax_lib::driver::Dialect::ClickHouse);
        // Clear text, and the session says so.
        assert_eq!(s.tls_state(), TlsState::Off);
        assert!(!s.is_lost());
        s.close().await.unwrap();
        assert!(s.is_lost());
        let e = s.list_schemas().await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }
    let reader = connect(&clickhouse_reader_url()).await;
    assert_eq!(reader.server_readonly(), 1);
    assert_eq!(reader.user(), "reader");
}

#[tokio::test]
async fn lists_databases_tables_and_views() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let schemas = s.list_schemas().await.unwrap();
        for want in ["system", "tablemax_test", db.as_str()] {
            assert!(schemas.iter().any(|d| d == want), "{want} in {schemas:?}");
        }
        assert_eq!(s.list_databases().await.unwrap(), schemas);
        let got = s.list_objects(Some(&db)).await.unwrap();
        let kind = |name: &str, kind| DbObject {
            schema: Some(db.clone()),
            name: name.into(),
            kind,
        };
        assert_eq!(
            got,
            vec![
                kind("dict", ObjectKind::View),
                kind("events", ObjectKind::Table),
                kind("logt", ObjectKind::Table),
                kind("mv", ObjectKind::View),
                kind("v", ObjectKind::View),
            ],
            "the inner table of `mv` is hidden"
        );
        // `None` is the session's database.
        let here = s.list_objects(None).await.unwrap();
        assert!(here.iter().all(|o| o.schema.as_deref() == Some("tablemax_test")));
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn catalog_lists_columns_in_order() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let cat = s.catalog(Some(&db)).await.unwrap();
        assert_eq!(cat.schema.as_deref(), Some(db.as_str()));
        let names: Vec<&str> = cat.tables.iter().map(|t| t.name.as_str()).collect();
        assert!(!names.iter().any(|n| n.starts_with(".inner")), "{names:?}");
        let events = cat.tables.iter().find(|t| t.name == "events").unwrap();
        assert_eq!(events.kind, ObjectKind::Table);
        let cols: Vec<(&str, &str)> = events
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.type_name.as_str()))
            .collect();
        assert_eq!(
            cols,
            [("id", "UInt64"), ("name", "String"), ("at", "DateTime")]
        );
        let v = cat.tables.iter().find(|t| t.name == "v").unwrap();
        assert_eq!(v.kind, ObjectKind::View);
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted, "by name, like list_objects");
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn counts_exact_from_total_rows_and_capped_for_views() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        // The MergeTree keeps its count: exact even above the threshold.
        assert_eq!(
            s.count_rows(&obj(&db, "events"), 2).await.unwrap(),
            RowCount::Exact(5)
        );
        // A view has none: the capped count.
        assert_eq!(
            s.count_rows(&obj(&db, "v"), 2).await.unwrap(),
            RowCount::Estimate(2)
        );
        assert_eq!(
            s.count_rows(&obj(&db, "v"), 100).await.unwrap(),
            RowCount::Exact(5)
        );
        let e = s.count_rows(&obj(&db, "missing"), 100).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        drop_db(&c, &db).await;
    }
}

/// The `readonly = 1` user lists and counts: the server would refuse any setting (code
/// 164), so this passes only when none is sent.
#[tokio::test]
async fn readonly_user_lists_and_counts_without_settings() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let (merge, log) = (unique("tmx_ch"), unique("tmx_ch"));
    run(
        &c,
        &format!("CREATE TABLE tablemax_test.{merge} (id UInt64) ENGINE = MergeTree ORDER BY id"),
    )
    .await;
    run(&c, &format!("INSERT INTO tablemax_test.{merge} SELECT number FROM numbers(4)")).await;
    run(&c, &format!("CREATE TABLE tablemax_test.{log} (n UInt8) ENGINE = Log")).await;
    run(&c, &format!("INSERT INTO tablemax_test.{log} VALUES (1), (2)")).await;

    let s = connect(&clickhouse_reader_url()).await;
    assert_eq!(s.server_readonly(), 1);
    assert!(s.list_schemas().await.unwrap().iter().any(|d| d == "tablemax_test"));
    let objs = s.list_objects(None).await.unwrap();
    for name in [&merge, &log] {
        assert!(objs.iter().any(|o| &o.name == name), "{name} in {objs:?}");
    }
    let cat = s.catalog(None).await.unwrap();
    assert!(cat.tables.iter().any(|t| t.name == merge));
    assert_eq!(
        s.count_rows(&obj("tablemax_test", &merge), 1).await.unwrap(),
        RowCount::Exact(4)
    );
    assert_eq!(
        s.count_rows(&obj("tablemax_test", &log), 100).await.unwrap(),
        RowCount::Exact(2)
    );
    let rs = s
        .query(&Statement {
            sql: "SELECT {p1:String} AS s".into(),
            params: vec![SqlParam::Text("ok".into())],
        })
        .await
        .unwrap();
    assert_eq!(rs.rows, vec![vec![CellValue::Text("ok".into())]]);
    for t in [&merge, &log] {
        run(&c, &format!("DROP TABLE tablemax_test.{t} SYNC")).await;
    }
}

#[tokio::test]
async fn wrong_password_is_auth() {
    for url in clickhouse_urls() {
        let mut p = params(&url);
        p.password = Some("not-the-password".into());
        let e = ClickHouseSession::connect(&p).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(!e.message.contains("not-the-password"), "{}", e.message);
    }
}

#[tokio::test]
async fn query_binds_typed_params() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        let rs = s
            .query(&Statement {
                sql: "SELECT {p1:UInt64} + 1 AS n".into(),
                params: vec![SqlParam::Text("9007199254740993".into())],
            })
            .await
            .unwrap();
        assert_eq!(rs.columns[0].name, "n");
        assert_eq!(
            rs.rows,
            vec![vec![CellValue::BigInt("9007199254740994".into())]]
        );
        assert!(!rs.truncated);
        // The cap: one row more than `MAX_RESULT_ROWS` is truncated.
        let max = tablemax_lib::value::MAX_RESULT_ROWS;
        let rs = s
            .query(&Statement {
                sql: format!("SELECT number FROM numbers({})", max + 5),
                params: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(rs.rows.len(), max);
        assert!(rs.truncated);
        // A server error is a Query error, and the session goes on.
        let e = s
            .query(&Statement {
                sql: "SELECT no_such_function()".into(),
                params: Vec::new(),
            })
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert!(!s.list_schemas().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn tls_verify_full() {
    let url = clickhouse_urls().remove(0);
    let port = clickhouse_tls_port();
    for (mode, host, want) in [
        (SslMode::VerifyFull, "localhost", TlsState::Verified),
        (SslMode::VerifyCa, "127.0.0.1", TlsState::VerifiedCa),
        (SslMode::Require, "127.0.0.1", TlsState::Unverified),
    ] {
        let mut p = params(&url);
        p.host = host.into();
        p.port = port;
        p.ssl = ssl(mode, Some("ca.pem"));
        let s = ClickHouseSession::connect(&p)
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: {:?} {}", e.kind, e.message));
        assert_eq!(s.tls_state(), want, "{mode:?}");
        assert!(!s.list_schemas().await.unwrap().is_empty());
    }
    // The certificate names `localhost`, not the address.
    let mut p = params(&url);
    p.host = "127.0.0.1".into();
    p.port = port;
    p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
    let e = ClickHouseSession::connect(&p).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
}

/// Through the test sshd to `clickhouse25` (HTTP, and HTTPS with `verifyFull` on the
/// server's name): the session reports the TLS it really runs.
#[tokio::test]
async fn through_ssh_tunnel() {
    use common::ssh_addr;
    use tablemax_lib::ssh::known_hosts::KnownHosts;
    use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, open_tunnel};

    let dir = tempfile::tempdir().unwrap();
    let (host, port) = ssh_addr();
    let target = SshTarget {
        host,
        port,
        user: "tunnel".into(),
        auth: SshAuthMaterial::Password("tunnel-pass".into()),
    };
    let policy = |accept| HostKeyPolicy {
        known_hosts: KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
        accept_fingerprint: accept,
    };
    let url = clickhouse_urls().remove(0);
    for (remote_port, mode, want) in [
        (8123, SslMode::Disable, TlsState::Off),
        (8443, SslMode::VerifyFull, TlsState::Verified),
    ] {
        let tunnel = match open_tunnel(&target, "clickhouse25", remote_port, &policy(None)).await {
            Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
                open_tunnel(&target, "clickhouse25", remote_port, &policy(Some(e.message)))
                    .await
                    .unwrap()
            }
            other => other.unwrap(),
        };
        let mut p = params(&url);
        p.host = "clickhouse25".into();
        p.port = remote_port;
        p.ssl = ssl(mode, Some("ca.pem"));
        p.tunnel = Some(tunnel.clone());
        let s = ClickHouseSession::connect(&p)
            .await
            .unwrap_or_else(|e| panic!("{mode:?}: {:?} {}", e.kind, e.message));
        assert_eq!(s.tls_state(), want);
        assert!(s.list_schemas().await.unwrap().iter().any(|d| d == "tablemax_test"));
        assert!(tunnel.traffic().totals().read > 0, "the tunnel carried it");
        s.close().await.unwrap();
        tunnel.close().await;
    }
}

/// The processes of the server whose query holds `marker`.
async fn running_with(c: &HttpClient, marker: &str) -> usize {
    // The marker is built from hex digits only: safe in a literal.
    let body = run(
        c,
        &format!(
            "SELECT count() FROM system.processes \
             WHERE position(query, '{marker}') > 0 AND position(query, 'system.processes') = 0"
        ),
    )
    .await;
    body.trim().parse().unwrap()
}

#[tokio::test]
async fn cancel_aborts_and_kills_a_slow_read() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let s = Arc::new(connect(&url).await);
        let marker = uuid::Uuid::new_v4().simple().to_string();
        // Sends nothing until it ends (20 s): only the abort and the kill stop it.
        let sql = format!(
            "SELECT count() FROM (SELECT sleepEachRow(0.5) FROM numbers(40) \
             SETTINGS max_block_size = 1) /* {marker} */"
        );
        let task = {
            let s = s.clone();
            tokio::spawn(async move {
                s.query(&Statement {
                    sql,
                    params: Vec::new(),
                })
                .await
            })
        };
        let started = Instant::now();
        while running_with(&c, &marker).await == 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "never started");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let cancel_at = Instant::now();
        s.canceller().cancel().await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("the query returns within 1 s of the cancel")
            .unwrap();
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        while running_with(&c, &marker).await > 0 {
            assert!(
                cancel_at.elapsed() < Duration::from_secs(2),
                "still running on the server 2 s after the cancel"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // The session goes on.
        let rs = s
            .query(&Statement {
                sql: "SELECT 1 AS one".into(),
                params: Vec::new(),
            })
            .await
            .unwrap();
        assert_eq!(rs.rows, vec![vec![CellValue::Int(1)]]);
        // A cancel with nothing running is a no-op.
        s.canceller().cancel().await.unwrap();
    }
}
