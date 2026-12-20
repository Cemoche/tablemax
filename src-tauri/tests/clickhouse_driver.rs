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

// ---- Task 8: structure, DDL, grid pages and filters ----

use tablemax_lib::driver::meta::TableInfo;
use tablemax_lib::driver::query::{
    Filter, FilterCombine, FilterOp, build_filtered_count, build_page, read_count,
};
use tablemax_lib::driver::{Dialect, PageRequest, ResultSet, SortDir};

async fn info(s: &ClickHouseSession, db: &str, name: &str) -> TableInfo {
    s.table_info(&obj(db, name))
        .await
        .unwrap_or_else(|e| panic!("table_info {db}.{name}: {:?} {}", e.kind, e.message))
}

fn filter(column: Option<&str>, op: FilterOp, values: &[&str]) -> Filter {
    Filter {
        column: column.map(str::to_string),
        op,
        values: values.iter().map(|v| v.to_string()).collect(),
    }
}

/// One page of `info` as the grid reads it (`build_page` sent by `query`).
async fn page(
    s: &ClickHouseSession,
    info: &TableInfo,
    filters: Vec<Filter>,
    sort: Option<(&str, SortDir)>,
) -> ResultSet {
    let req = PageRequest {
        object: info.object.clone(),
        limit: 100,
        offset: 0,
        sort: sort.map(|(c, d)| (c.to_string(), d)),
        filters,
        combine: FilterCombine::And,
    };
    let stmt = build_page(Dialect::ClickHouse, info, &req).unwrap();
    s.query(&stmt)
        .await
        .unwrap_or_else(|e| panic!("{}: {:?} {}", stmt.sql, e.kind, e.message))
}

/// The cells of column `col` of `rs`, in order.
fn column(rs: &ResultSet, col: &str) -> Vec<CellValue> {
    let i = rs
        .columns
        .iter()
        .position(|c| c.name == col)
        .unwrap_or_else(|| panic!("no column {col}"));
    rs.rows.iter().map(|r| r[i].clone()).collect()
}

fn ints(v: &[i64]) -> Vec<CellValue> {
    v.iter().map(|n| CellValue::Int(*n)).collect()
}

/// `events2`: keys, defaults, generated columns, a comment and two skip indexes.
async fn structure_table(c: &HttpClient, db: &str) {
    run(
        c,
        &format!(
            "CREATE TABLE {db}.events2 (\
             event_date Date, user_id UInt64, ts DateTime, \
             name LowCardinality(Nullable(String)) COMMENT 'who', \
             d UInt8 DEFAULT 42, m UInt16 MATERIALIZED d * 2, a String ALIAS toString(d), \
             e UInt8 EPHEMERAL, \
             INDEX bf name TYPE bloom_filter(0.01) GRANULARITY 4, \
             INDEX mm d TYPE minmax GRANULARITY 1) \
             ENGINE = MergeTree ORDER BY (event_date, user_id, toStartOfHour(ts))"
        ),
    )
    .await;
}

#[tokio::test]
async fn table_info_columns_keys_and_indexes() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        structure_table(&c, &db).await;
        let s = connect(&url).await;
        let i = info(&s, &db, "events2").await;
        assert_eq!(i.object, obj(&db, "events2"));
        assert_eq!(i.kind, ObjectKind::Table);
        let names: Vec<&str> = i.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["event_date", "user_id", "ts", "name", "d", "m", "a"]);
        let name = i.column("name").unwrap();
        assert_eq!(name.type_name, "LowCardinality(Nullable(String))");
        assert_eq!(name.base_type, "String");
        assert!(name.nullable);
        assert_eq!(name.comment.as_deref(), Some("who"));
        let d = i.column("d").unwrap();
        assert_eq!(d.default.as_deref(), Some("42"));
        assert!(!d.generated && !d.nullable);
        assert!(i.column("m").unwrap().generated);
        assert!(i.column("a").unwrap().generated);
        assert!(i.primary_key.is_empty());
        assert_eq!(i.row_key, None);
        assert!(!i.has_rowid && !i.editable());
        assert!(i.foreign_keys.is_empty());
        assert_eq!(i.order_key, ["event_date", "user_id"]);
        let ix: Vec<&str> = i.indexes.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(ix, ["primary key", "bf", "mm"]);
        let pk = &i.indexes[0];
        assert!(pk.primary && !pk.unique);
        assert_eq!(pk.columns, ["event_date", "user_id", "toStartOfHour(ts)"]);
        assert_eq!(
            pk.definition.as_deref(),
            Some("PRIMARY KEY (event_date, user_id, toStartOfHour(ts))")
        );
        assert_eq!(
            i.indexes[1].definition.as_deref(),
            Some("INDEX bf name TYPE bloom_filter(0.01) GRANULARITY 4")
        );
        assert_eq!(
            i.indexes[2].definition.as_deref(),
            Some("INDEX mm d TYPE minmax GRANULARITY 1")
        );
        assert!(i.indexes.iter().all(|x| !x.unique));
        // Views and tables without keys: no primary index, no order key.
        let v = info(&s, &db, "v").await;
        assert_eq!(v.kind, ObjectKind::View);
        assert!(v.indexes.is_empty() && v.order_key.is_empty());
        let l = info(&s, &db, "logt").await;
        assert!(l.indexes.is_empty() && l.order_key.is_empty());
        assert_eq!(info(&s, &db, "dict").await.kind, ObjectKind::View);
        // Absent: NotFound, for the structure, the DDL and the identity.
        let missing = obj(&db, "missing");
        assert_eq!(s.table_info(&missing).await.unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(s.table_ddl(&missing).await.unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(
            s.table_identity(&missing).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
        drop_db(&c, &db).await;
    }
}

/// The identity: the same as `table_info`'s, unchanged by an index or a comment, changed by
/// a column change and by a table created again under the same name.
#[tokio::test]
async fn identity_follows_columns_and_recreation() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let o = obj(&db, "events");
        let first = s.table_identity(&o).await.unwrap().expect("an identity");
        assert_eq!(info(&s, &db, "events").await.identity.as_deref(), Some(first.as_str()));
        run(&c, &format!("ALTER TABLE {db}.events ADD INDEX ix name TYPE set(10) GRANULARITY 1")).await;
        run(&c, &format!("ALTER TABLE {db}.events COMMENT COLUMN name 'n'")).await;
        assert_eq!(s.table_identity(&o).await.unwrap().as_deref(), Some(first.as_str()));
        run(&c, &format!("ALTER TABLE {db}.events ADD COLUMN extra UInt8")).await;
        let added = s.table_identity(&o).await.unwrap().unwrap();
        assert_ne!(added, first);
        run(&c, &format!("ALTER TABLE {db}.events DROP COLUMN extra")).await;
        // Same columns again, same table: the same identity.
        assert_eq!(s.table_identity(&o).await.unwrap().as_deref(), Some(first.as_str()));
        // The dictionary reads `events`: dropped first, or the server refuses the drop.
        run(&c, &format!("DROP DICTIONARY {db}.dict")).await;
        run(&c, &format!("DROP TABLE {db}.events SYNC")).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {db}.events (id UInt64, name String, at DateTime) \
                 ENGINE = MergeTree ORDER BY id"
            ),
        )
        .await;
        let again = s.table_identity(&o).await.unwrap().unwrap();
        assert_ne!(again, first, "a table created again has another UUID");
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn ddl_of_table_view_materialized_view_and_dictionary() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let ddl = |name: &'static str| {
            let (s, db) = (&s, db.clone());
            async move { s.table_ddl(&obj(&db, name)).await.unwrap() }
        };
        let t = ddl("events").await;
        assert!(t.starts_with(&format!("CREATE TABLE {db}.events")), "{t}");
        assert!(t.contains("ENGINE = MergeTree"), "{t}");
        let v = ddl("v").await;
        assert!(v.starts_with(&format!("CREATE VIEW {db}.v")), "{v}");
        let mv = ddl("mv").await;
        assert!(mv.starts_with(&format!("CREATE MATERIALIZED VIEW {db}.mv")), "{mv}");
        let d = ddl("dict").await;
        assert!(d.starts_with(&format!("CREATE DICTIONARY {db}.dict")), "{d}");
        assert!(d.contains("LAYOUT(FLAT())"), "{d}");
        // A multi-line statement comes back whole, newlines unescaped.
        assert!(t.contains('\n'), "{t}");
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn page_orders_by_sorting_key_then_user_sort() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = unique("tmx_ch");
        run(&c, &format!("CREATE DATABASE {db}")).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {db}.p (g UInt8, n UInt8, x String) ENGINE = MergeTree ORDER BY (g, n)"
            ),
        )
        .await;
        // Two inserts: two parts, read in parallel without an ORDER BY.
        run(&c, &format!("INSERT INTO {db}.p VALUES (2, 1, 'c'), (1, 2, 'b')")).await;
        run(&c, &format!("INSERT INTO {db}.p VALUES (1, 1, 'a'), (2, 2, 'd')")).await;
        let s = connect(&url).await;
        let i = info(&s, &db, "p").await;
        assert_eq!(i.order_key, ["g", "n"]);
        let rs = page(&s, &i, Vec::new(), None).await;
        let x = |rs: &ResultSet| column(rs, "x");
        let texts = |v: &[&str]| v.iter().map(|t| CellValue::Text(t.to_string())).collect::<Vec<_>>();
        assert_eq!(x(&rs), texts(&["a", "b", "c", "d"]));
        // The user's sort first, then the sorting key as tiebreaker.
        let rs = page(&s, &i, Vec::new(), Some(("n", SortDir::Desc))).await;
        assert_eq!(x(&rs), texts(&["b", "d", "a", "c"]));
        let rs = page(&s, &i, Vec::new(), Some(("g", SortDir::Desc))).await;
        assert_eq!(x(&rs), texts(&["c", "d", "a", "b"]));
        // Paging: LIMIT / OFFSET over that order.
        let req = PageRequest {
            object: i.object.clone(),
            limit: 2,
            offset: 1,
            sort: None,
            filters: Vec::new(),
            combine: FilterCombine::And,
        };
        let rs = s.query(&build_page(Dialect::ClickHouse, &i, &req).unwrap()).await.unwrap();
        assert_eq!(x(&rs), texts(&["b", "c"]));
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn every_type_through_a_page() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = unique("tmx_ch");
        run(&c, &format!("CREATE DATABASE {db}")).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {db}.types_zoo (\
                 u64 UInt64, i128 Int128, u256 UInt256, i32 Int32, safe UInt64, \
                 dec Decimal(38, 10), fnan Float64, finf Float32, f Float64, b Bool, \
                 fs FixedString(4), raw String, s String, d32 Date32, dt64 DateTime64(9), \
                 dtz DateTime('Asia/Tokyo'), uid UUID, ip4 IPv4, ip6 IPv6, \
                 en Enum8('a' = 1, 'b\\'' = 2), arr Array(Nullable(String)), \
                 mp Map(String, UInt8), tp Tuple(a Int32, b String), \
                 lcn LowCardinality(Nullable(String)), nd Nullable(Decimal(18, 4)), \
                 sagg SimpleAggregateFunction(sum, UInt64), \
                 agg AggregateFunction(uniq, UInt64)) ENGINE = MergeTree ORDER BY tuple()"
            ),
        )
        .await;
        run(
            &c,
            &format!(
                "INSERT INTO {db}.types_zoo SELECT \
                 18446744073709551615, toInt128('-170141183460469231731687303715884105728'), \
                 toUInt256('115792089237316195423570985008687907853269984665640564039457584007913129639935'), \
                 -42, 9007199254740991, \
                 toDecimal128('1234567890123456789012345678.0123456789', 10), nan, inf, 0.1, true, \
                 'ab', unhex('FF00'), 'naïve 🦀', '1900-01-01', '2026-12-08 10:30:00.123456789', \
                 '2026-12-08 19:30:00', '61f0c404-5cb3-11e7-907b-a6006ad3dba0', '127.0.0.1', \
                 '2001:db8::1', 'b\\'', [NULL, 'a'], map('a', 1), (1, 'x'), NULL, NULL, \
                 9007199254740993, uniqState(toUInt64(1))"
            ),
        )
        .await;
        let s = connect(&url).await;
        let i = info(&s, &db, "types_zoo").await;
        assert!(i.column("agg").unwrap().binary);
        assert!(!i.column("sagg").unwrap().binary);
        let rs = page(&s, &i, Vec::new(), None).await;
        assert_eq!(rs.rows.len(), 1);
        let big = |v: &str| CellValue::BigInt(v.into());
        let text = |v: &str| CellValue::Text(v.into());
        let want: Vec<(&str, CellValue)> = vec![
            ("u64", big("18446744073709551615")),
            ("i128", big("-170141183460469231731687303715884105728")),
            (
                "u256",
                big("115792089237316195423570985008687907853269984665640564039457584007913129639935"),
            ),
            ("i32", CellValue::Int(-42)),
            ("safe", CellValue::Int(9_007_199_254_740_991)),
            (
                "dec",
                CellValue::Decimal("1234567890123456789012345678.0123456789".into()),
            ),
            ("fnan", text("NaN")),
            ("finf", text("Infinity")),
            ("f", CellValue::Float(0.1)),
            ("b", CellValue::Bool(true)),
            ("fs", text("ab")),
            (
                "raw",
                CellValue::Bytes {
                    len: 2,
                    hex_preview: "ff00".into(),
                },
            ),
            ("s", text("naïve 🦀")),
            ("d32", CellValue::Temporal("1900-01-01".into())),
            ("dt64", CellValue::Temporal("2026-12-08 10:30:00.123456789".into())),
            ("dtz", CellValue::Temporal("2026-12-08 19:30:00".into())),
            ("uid", text("61f0c404-5cb3-11e7-907b-a6006ad3dba0")),
            ("ip4", text("127.0.0.1")),
            ("ip6", text("2001:db8::1")),
            ("en", text("b'")),
            ("arr", text("[NULL,'a']")),
            ("mp", text("{'a':1}")),
            ("tp", text("(1,'x')")),
            ("lcn", CellValue::Null),
            ("nd", CellValue::Null),
            ("sagg", big("9007199254740993")),
        ];
        for (col, cell) in want {
            assert_eq!(column(&rs, col), vec![cell], "{col}");
        }
        assert!(
            matches!(column(&rs, "agg")[0], CellValue::Bytes { .. }),
            "{:?}",
            column(&rs, "agg")
        );
        drop_db(&c, &db).await;
    }
}

/// `f`: rows 1..=4 with typed values; a filter's `id`s, sorted.
async fn ids(s: &ClickHouseSession, i: &TableInfo, filters: Vec<Filter>) -> Vec<CellValue> {
    let rs = page(s, i, filters, Some(("id", SortDir::Asc))).await;
    column(&rs, "id")
}

#[tokio::test]
async fn filters_bind_typed_parameters() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = unique("tmx_ch");
        run(&c, &format!("CREATE DATABASE {db}")).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {db}.f (id UInt8, big UInt64, at DateTime64(3), \
                 lc LowCardinality(Nullable(String)), en Enum8('x' = 1, 'y' = 2), \
                 dec Decimal(18, 4)) ENGINE = MergeTree ORDER BY id"
            ),
        )
        .await;
        run(
            &c,
            &format!(
                "INSERT INTO {db}.f VALUES \
                 (1, 9007199254740993, '2026-01-01 00:00:00.001', 'Alpha', 'x', 1.5), \
                 (2, 9007199254740994, '2026-01-01 00:00:00.002', NULL, 'y', 2.25), \
                 (3, 9007199254740995, '2026-01-01 00:00:00.003', 'beta', 'x', 3.0001), \
                 (4, 18446744073709551615, '2026-06-01 12:00:00.000', 'gamma', 'y', -4)"
            ),
        )
        .await;
        let s = connect(&url).await;
        let i = info(&s, &db, "f").await;
        use FilterOp::*;
        let cases: Vec<(Filter, Vec<i64>)> = vec![
            (filter(Some("big"), Eq, &["9007199254740994"]), vec![2]),
            (filter(Some("big"), Neq, &["9007199254740994"]), vec![1, 3, 4]),
            (filter(Some("big"), Gt, &["9007199254740994"]), vec![3, 4]),
            (filter(Some("big"), Gte, &["9007199254740994"]), vec![2, 3, 4]),
            (filter(Some("big"), Lt, &["9007199254740994"]), vec![1]),
            (filter(Some("big"), Lte, &["9007199254740994"]), vec![1, 2]),
            (filter(Some("big"), In, &["9007199254740993", "18446744073709551615"]), vec![1, 4]),
            (filter(Some("big"), NotIn, &["9007199254740993", "18446744073709551615"]), vec![2, 3]),
            (filter(Some("big"), Between, &["9007199254740994", "9007199254740995"]), vec![2, 3]),
            (filter(Some("big"), NotBetween, &["9007199254740994", "9007199254740995"]), vec![1, 4]),
            (filter(Some("at"), Eq, &["2026-01-01 00:00:00.002"]), vec![2]),
            (
                filter(Some("at"), Between, &["2026-01-01 00:00:00.002", "2026-01-01 00:00:00.003"]),
                vec![2, 3],
            ),
            (filter(Some("at"), Gt, &["2026-01-01 00:00:00.003"]), vec![4]),
            (filter(Some("lc"), Eq, &["beta"]), vec![3]),
            (filter(Some("lc"), IsNull, &[]), vec![2]),
            (filter(Some("lc"), IsNotNull, &[]), vec![1, 3, 4]),
            (filter(Some("lc"), Like, &["%a"]), vec![1, 3, 4]),
            (filter(Some("lc"), NotLike, &["%a"]), vec![]),
            (filter(Some("lc"), Ilike, &["alp%"]), vec![1]),
            (filter(Some("lc"), Contains, &["et"]), vec![3]),
            (filter(Some("lc"), NotContains, &["et"]), vec![1, 4]),
            (filter(Some("en"), Eq, &["y"]), vec![2, 4]),
            (filter(Some("en"), In, &["x"]), vec![1, 3]),
            (filter(Some("dec"), Eq, &["2.25"]), vec![2]),
            (filter(Some("dec"), Gt, &["3"]), vec![3]),
            (filter(Some("dec"), Lt, &["0"]), vec![4]),
        ];
        for (f, want) in cases {
            let got = ids(&s, &i, vec![f.clone()]).await;
            assert_eq!(got, ints(&want), "{f:?}");
        }
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn contains_escapes_like_metacharacters() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = unique("tmx_ch");
        run(&c, &format!("CREATE DATABASE {db}")).await;
        run(&c, &format!("CREATE TABLE {db}.l (id UInt8, t String) ENGINE = MergeTree ORDER BY id")).await;
        run(
            &c,
            &format!(
                "INSERT INTO {db}.l VALUES (1, 'sale 50% off'), (2, 'sale 500 off'), \
                 (3, 'a_b'), (4, 'axb'), (5, 'c\\\\d'), (6, 'cd')"
            ),
        )
        .await;
        let s = connect(&url).await;
        let i = info(&s, &db, "l").await;
        for (needle, want) in [("50%", vec![1]), ("a_b", vec![3]), ("c\\d", vec![5])] {
            let got = ids(&s, &i, vec![filter(Some("t"), FilterOp::Contains, &[needle])]).await;
            assert_eq!(got, ints(&want), "column {needle}");
            let got = ids(&s, &i, vec![filter(None, FilterOp::Contains, &[needle])]).await;
            assert_eq!(got, ints(&want), "any column {needle}");
        }
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn any_column_contains_skips_aggregate_states() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = unique("tmx_ch");
        run(&c, &format!("CREATE DATABASE {db}")).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {db}.a (id UInt8, n UInt64, t Nullable(String), \
                 s AggregateFunction(uniq, UInt64)) ENGINE = AggregatingMergeTree ORDER BY id"
            ),
        )
        .await;
        run(
            &c,
            &format!(
                "INSERT INTO {db}.a SELECT number + 1, number * 11, \
                 if(number = 1, NULL, concat('row', toString(number))), uniqState(number) \
                 FROM numbers(3) GROUP BY number"
            ),
        )
        .await;
        let s = connect(&url).await;
        let i = info(&s, &db, "a").await;
        assert!(i.column("s").unwrap().binary);
        // A number matched as text, a string, and NULLs let through by "does not contain".
        let got = ids(&s, &i, vec![filter(None, FilterOp::Contains, &["22"])]).await;
        assert_eq!(got, ints(&[3]));
        let got = ids(&s, &i, vec![filter(None, FilterOp::Contains, &["row0"])]).await;
        assert_eq!(got, ints(&[1]));
        let got = ids(&s, &i, vec![filter(None, FilterOp::NotContains, &["row"])]).await;
        assert_eq!(got, ints(&[2]));
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn odd_identifiers_round_trip() {
    let odd = "we`ird\\ 'q\" 🦀";
    let quoted = |s: &str| format!("`{}`", s.replace('\\', "\\\\").replace('`', "\\`"));
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = format!("{} {odd}", unique("tmx_ch"));
        let table = format!("t {odd}");
        let col = format!("c {odd}");
        run(&c, &format!("CREATE DATABASE {}", quoted(&db))).await;
        run(
            &c,
            &format!(
                "CREATE TABLE {}.{} (id UInt8, {} String, \
                 INDEX {} {} TYPE set(10) GRANULARITY 1) ENGINE = MergeTree ORDER BY (id, {})",
                quoted(&db),
                quoted(&table),
                quoted(&col),
                quoted(&format!("ix {odd}")),
                quoted(&col),
                quoted(&col)
            ),
        )
        .await;
        run(
            &c,
            &format!(
                "INSERT INTO {}.{} VALUES (2, 'b'), (1, 'a'), (3, 'c')",
                quoted(&db),
                quoted(&table)
            ),
        )
        .await;
        let s = connect(&url).await;
        let i = info(&s, &db, &table).await;
        let names: Vec<&str> = i.columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", col.as_str()]);
        assert_eq!(i.order_key, ["id".to_string(), col.clone()]);
        assert_eq!(i.indexes[0].columns, ["id".to_string(), col.clone()]);
        assert_eq!(i.indexes[1].name, format!("ix {odd}"));
        let rs = page(&s, &i, Vec::new(), None).await;
        assert_eq!(column(&rs, "id"), ints(&[1, 2, 3]));
        let rs = page(&s, &i, Vec::new(), Some((col.as_str(), SortDir::Desc))).await;
        assert_eq!(column(&rs, "id"), ints(&[3, 2, 1]));
        assert_eq!(ids(&s, &i, vec![filter(Some(&col), FilterOp::Eq, &["b"])]).await, ints(&[2]));
        let ddl = s.table_ddl(&obj(&db, &table)).await.unwrap();
        assert!(ddl.starts_with("CREATE TABLE "), "{ddl}");
        assert!(ddl.contains("🦀"), "{ddl}");
        assert!(s.table_identity(&obj(&db, &table)).await.unwrap().is_some());
        drop_db(&c, &quoted(&db)).await;
    }
}

#[tokio::test]
async fn filtered_count_capped() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let i = info(&s, &db, "events").await;
        let f = vec![filter(Some("id"), FilterOp::Gte, &["1"])];
        for (cap, want) in [(10, RowCount::Exact(4)), (4, RowCount::Estimate(3)), (3, RowCount::Estimate(2))] {
            let stmt =
                build_filtered_count(Dialect::ClickHouse, &i, &f, FilterCombine::And, cap).unwrap();
            let rs = s.query(&stmt).await.unwrap();
            assert_eq!(read_count(&rs, cap).unwrap(), want, "cap {cap}");
        }
        drop_db(&c, &db).await;
    }
}

/// The `readonly = 1` reader reads structure, DDL and pages (no setting sent).
#[tokio::test]
async fn readonly_user_reads_structure_and_pages() {
    let url = clickhouse_urls().into_iter().next().unwrap();
    let c = admin(&url);
    let table = unique("tmx_ch");
    run(
        &c,
        &format!(
            "CREATE TABLE tablemax_test.{table} (id UInt64, t String, \
             INDEX ix t TYPE set(10) GRANULARITY 1) ENGINE = MergeTree ORDER BY id"
        ),
    )
    .await;
    run(&c, &format!("INSERT INTO tablemax_test.{table} VALUES (2, 'b'), (1, 'a')")).await;
    let s = connect(&clickhouse_reader_url()).await;
    assert_eq!(s.server_readonly(), 1);
    let i = info(&s, "tablemax_test", &table).await;
    assert_eq!(i.order_key, ["id"]);
    // `system.data_skipping_indices` needs a grant the reader does not have: the primary
    // index only.
    let ix: Vec<&str> = i.indexes.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(ix, ["primary key"]);
    assert!(i.identity.is_some());
    let rs = page(&s, &i, vec![filter(Some("id"), FilterOp::Gte, &["1"])], None).await;
    assert_eq!(column(&rs, "id"), ints(&[1, 2]));
    let ddl = s.table_ddl(&obj("tablemax_test", &table)).await.unwrap();
    assert!(ddl.starts_with("CREATE TABLE"), "{ddl}");
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

// ---- Task 9: the SQL tab (execute, server session, read guard, cap, cancel) ----

use tablemax_lib::driver::StatementOutcome;
use tablemax_lib::driver::clickhouse::session::{RequestKind, TEXT_RESULT_COLUMN};
use tablemax_lib::error::AppError;

async fn exec(s: &ClickHouseSession, sql: &str) -> StatementOutcome {
    s.execute(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {:?} {}", e.kind, e.message))
}

async fn exec_err(s: &ClickHouseSession, sql: &str) -> AppError {
    match s.execute(sql).await {
        Ok(out) => panic!("{sql}: succeeded: {out:?}"),
        Err(e) => e,
    }
}

fn names_and_types(rs: &ResultSet) -> Vec<(String, String)> {
    rs.columns
        .iter()
        .map(|c| (c.name.clone(), c.type_name.clone()))
        .collect()
}

fn texts(rs: &ResultSet) -> Vec<CellValue> {
    rs.rows.iter().map(|r| r[0].clone()).collect()
}

async fn count_of(c: &HttpClient, table: &str) -> u64 {
    run(c, &format!("SELECT count() FROM {table}")).await.trim().parse().unwrap()
}

/// Names, types and rows; also that the error codes the session's retries rely on are
/// the server's.
#[tokio::test]
async fn execute_select_names_types_rows() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        let out = exec(&s, "SELECT number AS n, toString(number) AS s FROM numbers(3)").await;
        let rs = out.result.expect("a result");
        assert_eq!(
            names_and_types(&rs),
            [("n".into(), "UInt64".into()), ("s".into(), "String".into())]
        );
        assert_eq!(column(&rs, "n"), ints(&[0, 1, 2]));
        assert!(!rs.truncated);
        assert_eq!(out.rows_affected, None);
        // A statement ending with a comma (25.8 runs it) gets no clause of ours, but the
        // `default_format` of the request: still names and types.
        let rs = exec(&s, "SELECT 1,").await.result.unwrap();
        assert_eq!(names_and_types(&rs), [("1".into(), "UInt8".into())]);
        let rs = exec(
            &s,
            "SELECT errorCodeToName(372) AS a, errorCodeToName(373) AS b, \
             errorCodeToName(374) AS c",
        )
        .await
        .result
        .unwrap();
        assert_eq!(
            rs.rows,
            vec![vec![
                CellValue::Text("SESSION_NOT_FOUND".into()),
                CellValue::Text("SESSION_IS_LOCKED".into()),
                CellValue::Text("INVALID_SESSION_TIMEOUT".into()),
            ]]
        );
        // A server error is a Query error; the tab goes on.
        let e = exec_err(&s, "SELECT no_such_function()").await;
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert!(exec(&s, "SELECT 1").await.result.is_some());
    }
}

#[tokio::test]
async fn execute_insert_reports_written_rows() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        exec(&s, &format!("CREATE TABLE {db}.w (n UInt64) ENGINE = MergeTree ORDER BY n")).await;
        let out = exec(&s, &format!("INSERT INTO {db}.w SELECT number FROM numbers(7)")).await;
        assert_eq!(out.rows_affected, Some(7));
        assert!(out.result.is_none(), "{out:?}");
        let out = exec(&s, &format!("INSERT INTO {db}.w VALUES (100), (101)")).await;
        assert_eq!(out.rows_affected, Some(2));
        assert_eq!(count_of(&c, &format!("{db}.w")).await, 9);
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn server_session_keeps_use_set_and_temporary_tables() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        exec(&s, &format!("USE {db}")).await;
        let rs = exec(&s, "SELECT currentDatabase() AS d").await.result.unwrap();
        assert_eq!(texts(&rs), [CellValue::Text(db.clone())]);
        // The unqualified name is the session's database's.
        let rs = exec(&s, "SELECT count() AS n FROM events").await.result.unwrap();
        assert_eq!(texts(&rs), ints(&[5]));
        exec(&s, "SET max_threads = 3").await;
        let rs = exec(&s, "SELECT toString(getSetting('max_threads')) AS v").await.result.unwrap();
        assert_eq!(texts(&rs), [CellValue::Text("3".into())]);
        exec(&s, "CREATE TEMPORARY TABLE tmp (a UInt8)").await;
        exec(&s, "INSERT INTO tmp VALUES (1), (2)").await;
        let rs = exec(&s, "SELECT count() AS n FROM tmp").await.result.unwrap();
        assert_eq!(texts(&rs), ints(&[2]));
        // TableMax's own reads are not in the tab's session.
        assert_eq!(s.current_database(), "tablemax_test");
        // Another tab has its own session.
        let other = connect(&url).await;
        let rs = exec(&other, "SELECT currentDatabase() AS d").await.result.unwrap();
        assert_eq!(texts(&rs), [CellValue::Text("tablemax_test".into())]);
        assert!(exec_err(&other, "SELECT count() FROM tmp").await.message.contains("tmp"));
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn own_format_clause_is_shown_as_text() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        let rs = exec(&s, "SELECT number FROM numbers(3) FORMAT JSONEachRow").await.result.unwrap();
        assert_eq!(
            names_and_types(&rs),
            [(TEXT_RESULT_COLUMN.into(), "String".into())]
        );
        assert_eq!(
            texts(&rs),
            ["{\"number\":0}", "{\"number\":1}", "{\"number\":2}"]
                .map(|t| CellValue::Text(t.into()))
        );
        let rs = exec(&s, "SELECT 1 AS a FORMAT TabSeparatedWithNamesAndTypes").await.result.unwrap();
        assert_eq!(names_and_types(&rs), [("a".into(), "UInt8".into())]);
    }
}

#[tokio::test]
async fn rows_capped_and_query_stopped() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let s = connect(&url).await;
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let started = Instant::now();
        let rs = exec(&s, &format!("SELECT number FROM numbers(1000000000) /* {marker} */"))
            .await
            .result
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        assert_eq!(rs.rows.len(), tablemax_lib::value::MAX_RESULT_ROWS);
        assert!(rs.truncated);
        wait_gone(&c, &marker, Instant::now(), "row cap").await;
        // The same in a text format.
        let rs = exec(
            &s,
            &format!("SELECT number FROM numbers(1000000000) FORMAT CSV /* {marker} */"),
        )
        .await
        .result
        .unwrap();
        assert_eq!(rs.rows.len(), tablemax_lib::value::MAX_RESULT_ROWS);
        assert!(rs.truncated);
        wait_gone(&c, &marker, Instant::now(), "row cap").await;
        // The session is free again.
        assert!(exec(&s, "SELECT 1").await.result.is_some());
    }
}

#[tokio::test]
async fn mid_stream_exception_is_an_error() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        for format in ["", " FORMAT CSV"] {
            let e = exec_err(
                &s,
                &format!(
                    "SELECT number, repeat('x', 1000) AS pad, throwIf(number = 5000, 'boom') \
                     FROM numbers(10000) SETTINGS max_block_size = 100, max_threads = 1{format}"
                ),
            )
            .await;
            assert_eq!(e.kind, ErrorKind::Query, "{format}: {}", e.message);
            assert!(e.message.contains("boom"), "{format}: {}", e.message);
        }
    }
}

#[tokio::test]
async fn read_guard_refuses_a_write_sent_as_read() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let e = s
            .execute_as_kind(&format!("INSERT INTO {db}.logt VALUES (9)"), RequestKind::UserRead)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert!(e.message.contains("readonly"), "{}", e.message);
        assert_eq!(count_of(&c, &format!("{db}.logt")).await, 3);
        drop_db(&c, &db).await;
    }
}

/// URL settings belong to their request: the `readonly=2` of a read does not stay in the
/// server session.
#[tokio::test]
async fn read_guard_does_not_stick_to_the_session() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        let rs = exec(&s, "SELECT toString(getSetting('readonly')) AS r").await.result.unwrap();
        assert_eq!(texts(&rs), [CellValue::Text("2".into())], "the read is guarded");
        let out = exec(&s, &format!("INSERT INTO {db}.logt VALUES (9)")).await;
        assert_eq!(out.rows_affected, Some(1));
        let rs = s
            .execute_as_kind("SELECT toString(getSetting('readonly')) AS r", RequestKind::UserWrite)
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(texts(&rs), [CellValue::Text("0".into())]);
        assert_eq!(count_of(&c, &format!("{db}.logt")).await, 4);
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn readonly_user_sql_tab() {
    let url = clickhouse_urls().remove(0);
    let c = admin(&url);
    let table = unique("tmx_ch");
    run(&c, &format!("CREATE TABLE tablemax_test.{table} (n UInt8) ENGINE = Log")).await;
    let s = connect(&clickhouse_reader_url()).await;
    assert_eq!(s.server_readonly(), 1);
    let rs = exec(&s, "SELECT 1 AS a, 'x' AS b;").await.result.unwrap();
    assert_eq!(
        names_and_types(&rs),
        [("a".into(), "UInt8".into()), ("b".into(), "String".into())]
    );
    // No clause can be added after a comma, and the reader may not set `default_format`:
    // the server's own output, as text.
    let rs = exec(&s, "SELECT 1,").await.result.unwrap();
    assert_eq!(names_and_types(&rs), [(TEXT_RESULT_COLUMN.into(), "String".into())]);
    assert_eq!(texts(&rs), [CellValue::Text("1".into())]);
    exec(&s, "USE tablemax_test").await;
    let rs = exec(&s, &format!("SELECT count() AS n FROM {table}")).await.result.unwrap();
    assert_eq!(texts(&rs), ints(&[0]));
    let e = exec_err(&s, &format!("INSERT INTO {table} VALUES (1)")).await;
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.contains("DB::Exception"), "{}", e.message);
    assert_eq!(count_of(&c, &format!("tablemax_test.{table}")).await, 0);
    run(&c, &format!("DROP TABLE tablemax_test.{table} SYNC")).await;
}

#[tokio::test]
async fn cancel_slow_select_frees_the_session() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let s = Arc::new(connect(&url).await);
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let sql = format!(
            "SELECT sum(sleepEachRow(0.5)) FROM numbers(40) SETTINGS max_block_size = 1 /* {marker} */"
        );
        let task = {
            let s = s.clone();
            tokio::spawn(async move { s.execute(&sql).await })
        };
        wait_running(&c, &marker).await;
        let cancel_at = Instant::now();
        s.canceller().cancel().await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("returns within 1 s of the cancel")
            .unwrap();
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        wait_gone(&c, &marker, cancel_at, "cancel").await;
        let rs = exec(&s, "SELECT 1 AS one").await.result.unwrap();
        assert_eq!(texts(&rs), ints(&[1]));
    }
}

#[tokio::test]
async fn cancel_insert_select_is_killed() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        run(&c, &format!("CREATE TABLE {db}.slow (s UInt8, n UInt64) ENGINE = Log")).await;
        let s = Arc::new(connect(&url).await);
        let marker = uuid::Uuid::new_v4().simple().to_string();
        let sql = format!(
            "INSERT INTO {db}.slow SELECT sleepEachRow(0.5), number FROM numbers(100) \
             SETTINGS max_block_size = 1 /* {marker} */"
        );
        let task = {
            let s = s.clone();
            tokio::spawn(async move { s.execute(&sql).await })
        };
        wait_running(&c, &marker).await;
        let cancel_at = Instant::now();
        s.canceller().cancel().await.unwrap();
        let out = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("returns within 1 s of the cancel")
            .unwrap();
        assert_eq!(out.unwrap_err().kind, ErrorKind::Cancelled);
        wait_gone(&c, &marker, cancel_at, "cancel").await;
        assert!(count_of(&c, &format!("{db}.slow")).await < 100);
        // The tab goes on in its session.
        assert!(exec(&s, "SELECT 1").await.result.is_some());
        drop_db(&c, &db).await;
    }
}

#[tokio::test]
async fn expired_server_session_is_connection_lost() {
    for url in clickhouse_urls() {
        let s = connect(&url).await;
        s.set_tab_session_timeout(1);
        exec(&s, "SELECT 1").await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let e = exec_err(&s, "SELECT 1").await;
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(s.is_lost());
    }
}

#[tokio::test]
async fn two_statements_are_refused() {
    for url in clickhouse_urls() {
        let c = admin(&url);
        let db = dataset(&c).await;
        let s = connect(&url).await;
        for sql in [
            "SELECT 1; SELECT 2".to_string(),
            format!("INSERT INTO {db}.logt SELECT 7; INSERT INTO {db}.logt SELECT 8"),
        ] {
            let e = exec_err(&s, &sql).await;
            assert_eq!(e.kind, ErrorKind::Query, "{sql}: {}", e.message);
        }
        assert_eq!(count_of(&c, &format!("{db}.logt")).await, 3);
        drop_db(&c, &db).await;
    }
}
