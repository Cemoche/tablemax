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
        // The same list (other tests create databases meanwhile: compare what both had).
        let databases = s.list_databases().await.unwrap();
        for want in ["system", "tablemax_test", db.as_str()] {
            assert!(databases.iter().any(|d| d == want), "{want} in {databases:?}");
        }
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

        // Lightweight-deleted rows: never counted, whatever `total_rows` says before a
        // merge.
        run(&c, &format!("DELETE FROM {db}.events WHERE id < 2")).await;
        let total = run(
            &c,
            &format!("SELECT total_rows FROM system.tables WHERE database = '{db}' AND name = 'events'"),
        )
        .await;
        eprintln!("25.8 observation: total_rows after a lightweight DELETE of 2 of 5 rows = {}", total.trim());
        assert_eq!(
            s.count_rows(&obj(&db, "events"), 100).await.unwrap(),
            RowCount::Exact(3)
        );
        drop_db(&c, &db).await;
    }
}

/// A row policy filters what the `reader` reads, never `total_rows`: the count it gets is
/// the rows it sees, and the unfiltered count is not shown to it.
#[tokio::test]
async fn row_policy_count_is_what_the_user_sees() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let t = unique("tmx_ch");
    run(
        &c,
        &format!("CREATE TABLE tablemax_test.{t} (id UInt64) ENGINE = MergeTree ORDER BY id"),
    )
    .await;
    run(&c, &format!("INSERT INTO tablemax_test.{t} SELECT number FROM numbers(5)")).await;
    run(
        &c,
        &format!("CREATE ROW POLICY {t}_p ON tablemax_test.{t} USING id < 2 TO reader"),
    )
    .await;
    let reader = connect(&clickhouse_reader_url()).await;
    let total = run(
        &c,
        &format!("SELECT total_rows FROM system.tables WHERE database = 'tablemax_test' AND name = '{t}'"),
    )
    .await;
    eprintln!("25.8 observation: total_rows under a row policy that lets the reader see 2 of 5 = {}", total.trim());
    let got = reader.count_rows(&obj("tablemax_test", &t), 100).await;
    let owner_got = connect(&url).await.count_rows(&obj("tablemax_test", &t), 100).await;
    run(&c, &format!("DROP ROW POLICY {t}_p ON tablemax_test.{t}")).await;
    run(&c, &format!("DROP TABLE tablemax_test.{t} SYNC")).await;
    assert_eq!(got.unwrap(), RowCount::Exact(2));
    // The owner is not named by the policy: what it reads, never more.
    eprintln!("25.8 observation: owner count under the reader's policy = {owner_got:?}");
    assert!(matches!(owner_got.unwrap(), RowCount::Exact(n) if n <= 5));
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
        s.count_rows(&obj("tablemax_test", &merge), 100).await.unwrap(),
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
        host_keys: Default::default(),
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
            "SELECT sum(sleepEachRow(0.5)) FROM numbers(40) \
             SETTINGS max_block_size = 1 /* {marker} */"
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

/// A table of `tablemax_test` big enough for a slow read by the `reader`, who may send no
/// setting: `sleepEachRow(0.00004)` stays under the server's 3 s of sleep per block (a
/// block is at most 65 409 rows) and the read lasts several seconds over 1 000 000 rows.
async fn slow_table(c: &HttpClient) -> String {
    let t = unique("tmx_ch_slow");
    run(
        c,
        &format!("CREATE TABLE tablemax_test.{t} (n UInt64) ENGINE = MergeTree ORDER BY n"),
    )
    .await;
    run(c, &format!("INSERT INTO tablemax_test.{t} SELECT number FROM numbers(1000000)")).await;
    t
}

fn slow_read(table: &str, marker: &str) -> Statement {
    Statement {
        sql: format!("SELECT sum(sleepEachRow(0.00004)) FROM tablemax_test.{table} /* {marker} */"),
        params: Vec::new(),
    }
}

async fn wait_running(c: &HttpClient, marker: &str) {
    let started = Instant::now();
    while running_with(c, marker).await == 0 {
        assert!(started.elapsed() < Duration::from_secs(10), "never started");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_gone(c: &HttpClient, marker: &str, since: Instant, what: &str) {
    while running_with(c, marker).await > 0 {
        assert!(
            since.elapsed() < Duration::from_secs(2),
            "still running on the server 2 s after the {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A `readonly = 1` user like `reader` that may also read `system.processes`, which
/// `KILL QUERY … WHERE` needs on 25.8 even for the user's own queries. Its URL.
async fn level_one_killer(c: &HttpClient) -> (String, String) {
    let u = unique("tmx_ch_ro");
    for sql in [
        format!("CREATE USER {u} IDENTIFIED WITH plaintext_password BY 'tablemax' SETTINGS readonly = 1"),
        format!("GRANT SELECT ON tablemax_test.* TO {u}"),
        format!("GRANT SELECT(query_id, user, query) ON system.processes TO {u}"),
    ] {
        run(c, &sql).await;
    }
    let url = clickhouse_reader_url().replacen("reader:", &format!("{u}:"), 1);
    (u, url)
}

/// A `readonly = 1` user sends no setting, so the abort alone does not stop its query on
/// the server: only the `KILL QUERY` does (spec §6.8), given the right to read
/// `system.processes`.
#[tokio::test]
async fn level_one_cancel_is_a_kill() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let table = slow_table(&c).await;
    let (user, user_url) = level_one_killer(&c).await;
    let s = Arc::new(connect(&user_url).await);
    assert_eq!(s.server_readonly(), 1);
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let task = {
        let (s, stmt) = (s.clone(), slow_read(&table, &marker));
        tokio::spawn(async move { s.query(&stmt).await })
    };
    wait_running(&c, &marker).await;
    let cancel_at = Instant::now();
    let killed = s.canceller().cancel().await;
    let out = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the query returns within 1 s of the cancel")
        .unwrap();
    assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
    if let Err(e) = &killed {
        eprintln!("25.8 observation: the reader's KILL was refused: {:?} {}", e.kind, e.message);
    }
    killed.expect("a readonly = 1 user with the grant may kill its own query");
    wait_gone(&c, &marker, cancel_at, "cancel").await;
    run(&c, &format!("DROP USER {user}")).await;
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

/// Without the right to read `system.processes` (the test's `reader`), 25.8 refuses the
/// `KILL QUERY` (code 497): the call still returns `Cancelled` at once, the cancel says it
/// failed, and the read goes on on the server (nothing else can stop it over HTTP).
#[tokio::test]
async fn level_one_cancel_without_the_grant_is_reported() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let table = slow_table(&c).await;
    let s = Arc::new(connect(&clickhouse_reader_url()).await);
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let task = {
        let (s, stmt) = (s.clone(), slow_read(&table, &marker));
        tokio::spawn(async move { s.query(&stmt).await })
    };
    wait_running(&c, &marker).await;
    let e = s.canceller().cancel().await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("system.processes"), "{}", e.message);
    let out = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("the query returns within 1 s of the cancel")
        .unwrap();
    assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
    run(
        &c,
        &format!("KILL QUERY WHERE position(query, '{marker}') > 0 AND position(query, 'KILL') = 0 SYNC"),
    )
    .await;
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

/// `close()` of a `readonly = 1` session (with the grant) stops its running read on the server too, and
/// returns quickly.
#[tokio::test]
async fn level_one_close_kills_what_runs() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let table = slow_table(&c).await;
    let (user, user_url) = level_one_killer(&c).await;
    let s = Arc::new(connect(&user_url).await);
    let marker = uuid::Uuid::new_v4().simple().to_string();
    let task = {
        let (s, stmt) = (s.clone(), slow_read(&table, &marker));
        tokio::spawn(async move { s.query(&stmt).await })
    };
    wait_running(&c, &marker).await;
    let closed_at = Instant::now();
    s.close().await.unwrap();
    assert!(closed_at.elapsed() < Duration::from_secs(3), "close is bounded");
    let out = task.await.unwrap();
    assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
    wait_gone(&c, &marker, closed_at, "close").await;
    run(&c, &format!("DROP USER {user}")).await;
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

/// `query_cancellable` stops its own request only: another read of the same session goes
/// on.
#[tokio::test]
async fn query_cancellable_stops_only_its_own_request() {
    use tablemax_lib::driver::cancel::StatementCancel;
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let table = slow_table(&c).await;
    let (user, user_url) = level_one_killer(&c).await;
    let s = Arc::new(connect(&user_url).await);
    let (mine, other) = (
        uuid::Uuid::new_v4().simple().to_string(),
        uuid::Uuid::new_v4().simple().to_string(),
    );
    let cancel = StatementCancel::default();
    let first = {
        let (s, stmt, cancel) = (s.clone(), slow_read(&table, &mine), cancel.clone());
        tokio::spawn(async move { s.query_cancellable(&stmt, &cancel).await })
    };
    let second = {
        let (s, stmt) = (s.clone(), slow_read(&table, &other));
        tokio::spawn(async move { s.query(&stmt).await })
    };
    wait_running(&c, &mine).await;
    wait_running(&c, &other).await;
    let cancel_at = Instant::now();
    cancel.request();
    assert!(cancel.send().await.unwrap(), "armed while it runs");
    let out = tokio::time::timeout(Duration::from_secs(1), first)
        .await
        .expect("returns within 1 s")
        .unwrap();
    assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
    wait_gone(&c, &mine, cancel_at, "cancel").await;
    assert!(running_with(&c, &other).await > 0, "the other read goes on");
    assert!(!second.is_finished());
    s.canceller().cancel().await.unwrap();
    assert_eq!(second.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
    run(&c, &format!("DROP USER {user}")).await;
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

/// TableMax's own reads carry `readonly=2`: the server refuses a write sent through them.
#[tokio::test]
async fn internal_reads_are_guarded_by_the_server() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let s = connect(&url).await;
        assert_eq!(s.server_readonly(), 0);
        let (created, target) = (unique("tmx_ch"), unique("tmx_ch"));
        run(&c, &format!("CREATE TABLE tablemax_test.{target} (a UInt8) ENGINE = Memory")).await;
        for sql in [
            format!("CREATE TABLE tablemax_test.{created} (a UInt8) ENGINE = Memory"),
            format!("INSERT INTO tablemax_test.{target} SELECT 1"),
        ] {
            let e = s
                .query(&Statement {
                    sql: sql.clone(),
                    params: Vec::new(),
                })
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Query, "{sql}: {}", e.message);
            assert!(e.message.contains("readonly"), "{sql}: {}", e.message);
        }
        assert_eq!(run(&c, &format!("EXISTS TABLE tablemax_test.{created}")).await.trim(), "0");
        assert_eq!(
            run(&c, &format!("SELECT count() FROM tablemax_test.{target}")).await.trim(),
            "0"
        );
        run(&c, &format!("DROP TABLE tablemax_test.{target} SYNC")).await;
    }
}

/// The server's exception found in a 200 body never carries the password (the test
/// password `tablemax` is echoed by the query's own message).
#[tokio::test]
async fn mid_stream_exception_redacts_the_password() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        let e = s
            .query(&Statement {
                // Under the row cap, after about 5 MB of rows (past the server's buffer).
                sql: "SELECT number, repeat('x', 1000) FROM numbers(9000) \
                      WHERE throwIf(number = 5000, 'leak tablemax here') = 0 \
                      SETTINGS max_block_size = 1000"
                    .into(),
                params: Vec::new(),
            })
            .await
            .unwrap_err();
        assert!(!e.message.contains("leak tablemax"), "{}", e.message);
        assert!(e.message.contains("leak <redacted> here"), "{}", e.message);
    }
}
