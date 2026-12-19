//! The ClickHouse HTTP transport (`driver::clickhouse::http`, Task 6 of the ClickHouse plan):
//! against the test server (25.8) over HTTP, HTTPS and SSH, and against fake servers on
//! loopback that answer what a broken or hostile server could. Every real-server test loops
//! over `TABLEMAX_TEST_CLICKHOUSE_URLS`; the TLS port and the reader are those of the first.
//!
//! Two tests run in a child process of this binary (`run_child`): the SSH one, which checks
//! that the process listens on no port (the fake servers of the other tests would count),
//! and the one that sets proxy variables (the environment is the process's).
mod common;

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{clickhouse_reader_url, clickhouse_tls_port, clickhouse_urls, ssl, tls_file};
use tablemax_lib::driver::clickhouse::http::{
    AbortSignal, ChRequest, ChResponse, Chunk, HttpClient, HttpTarget, ServerSession, Timeouts,
    abort_pair,
};
use tablemax_lib::driver::query::SqlParam;
use tablemax_lib::driver::tls::{
    CERT_EXPIRED, CERT_UNTRUSTED, CERT_WRONG_HOST, SslMode, TLS_UNAVAILABLE,
    install_crypto_provider, rustls_client_config,
};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::relay::Route;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// What a test URL (`http://user:password@host:port/database`) says.
#[derive(Clone)]
struct Server {
    host: String,
    port: u16,
    user: String,
    password: String,
    database: String,
}

fn server(url: &str) -> Server {
    let u = url::Url::parse(url).unwrap_or_else(|e| panic!("bad test url {url}: {e}"));
    Server {
        host: u.host_str().expect("url host").to_string(),
        port: u.port().expect("url port"),
        user: u.username().to_string(),
        password: u.password().expect("url password").to_string(),
        database: u.path().trim_start_matches('/').to_string(),
    }
}

fn servers() -> Vec<Server> {
    clickhouse_urls().iter().map(|u| server(u)).collect()
}

fn direct(host: &str, port: u16) -> Route {
    Route {
        host: host.into(),
        port,
        traffic: Arc::default(),
        tunnel: None,
    }
}

/// A plain HTTP target for `s` (`host` and `port` replaced when given).
fn target(s: &Server) -> HttpTarget {
    install_crypto_provider();
    HttpTarget {
        route: direct(&s.host, s.port),
        tls: None,
        host: s.host.clone(),
        port: s.port,
        user: s.user.clone(),
        password: Some(s.password.clone()),
    }
}

fn client(s: &Server) -> HttpClient {
    HttpClient::new(target(s)).unwrap()
}

fn query_id() -> String {
    format!("tablemax-{}", uuid::Uuid::new_v4())
}

fn req(sql: &str) -> ChRequest {
    ChRequest {
        sql: sql.into(),
        params: Vec::new(),
        settings: Vec::new(),
        query_id: query_id(),
        database: None,
        session: None,
        retry_safe: true,
    }
}

/// The settings that make the server stop a read when its client goes away (spec §6.4).
fn read_guard() -> Vec<(&'static str, String)> {
    vec![
        ("readonly", "2".into()),
        ("cancel_http_readonly_queries_on_client_close", "1".into()),
    ]
}

fn never() -> AbortSignal {
    // The handle is dropped: the signal never trips.
    abort_pair().1
}

/// The whole body and how it ended (`End` or `Broken`).
async fn read_body(resp: &mut ChResponse) -> (Vec<u8>, Chunk) {
    let signal = never();
    let mut body = Vec::new();
    loop {
        match resp.next_chunk(&signal).await.unwrap() {
            Chunk::Data(b) => body.extend_from_slice(&b),
            end => return (body, end),
        }
    }
}

/// The body of a request that must succeed and end cleanly, as text.
async fn text(c: &HttpClient, r: &ChRequest) -> String {
    let mut resp = c
        .send(r, &never())
        .await
        .unwrap_or_else(|e| panic!("{:?} failed: {:?} {}", r, e.kind, e.message));
    let (body, end) = read_body(&mut resp).await;
    assert_eq!(end, Chunk::End, "{r:?}");
    String::from_utf8(body).unwrap()
}

async fn sql(c: &HttpClient, s: &str) -> String {
    text(c, &req(s)).await
}

async fn send_err(c: &HttpClient, r: &ChRequest) -> AppError {
    match c.send(r, &never()).await {
        Ok(mut resp) => {
            let (body, end) = read_body(&mut resp).await;
            panic!("{r:?} should fail, got {end:?} with {} bytes", body.len())
        }
        Err(e) => e,
    }
}

/// Whether `id` is still in `system.processes` (asked as the full-rights user).
async fn running(admin: &HttpClient, id: &str) -> bool {
    let mut r = req("SELECT count() FROM system.processes WHERE query_id = {p1:String}");
    r.params = vec![SqlParam::Text(id.into())];
    text(admin, &r).await.trim() != "0"
}

/// Waits up to `limit` for `id` to leave `system.processes`; how long it took.
async fn gone_within(admin: &HttpClient, id: &str, limit: Duration) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if !running(admin, id).await {
            return Some(start.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn kill(admin: &HttpClient, id: &str) {
    let mut r = req("KILL QUERY WHERE query_id = {p1:String} SYNC");
    r.params = vec![SqlParam::Text(id.into())];
    let _ = text(admin, &r).await;
}

/// Upper-case hexadecimal, as ClickHouse's `hex` writes it.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 15)]));
    }
    out
}

// --- The real server ---------------------------------------------------------------

#[tokio::test]
async fn post_select_returns_body() {
    for s in servers() {
        let c = client(&s);
        let mut resp = c
            .send(&req("SELECT 1 FORMAT TabSeparatedWithNamesAndTypes"), &never())
            .await
            .unwrap();
        assert_eq!(resp.format.as_deref(), Some("TabSeparatedWithNamesAndTypes"));
        assert!(resp.summary.is_some(), "X-ClickHouse-Summary is read");
        assert_eq!(resp.exception_tag, None, "25.8 sends no exception tag");
        assert!(resp.peer.is_some(), "over TCP the server's address is known");
        let (body, end) = read_body(&mut resp).await;
        assert_eq!((body.as_slice(), end), (&b"1\nUInt8\n1\n"[..], Chunk::End));
        // The database of the request, else the user's default.
        let mut r = req("SELECT currentDatabase()");
        r.database = Some("system".into());
        assert_eq!(text(&c, &r).await, "system\n");
        assert_eq!(sql(&c, "SELECT currentUser()").await.trim(), s.user);
        let mut r = req("SELECT currentDatabase()");
        r.database = Some(s.database.clone());
        assert_eq!(text(&c, &r).await.trim(), s.database);
    }
}

#[tokio::test]
async fn params_round_trip_every_byte() {
    let mut users = servers();
    users.push(server(&clickhouse_reader_url()));
    for s in users {
        let c = client(&s);
        let every: Vec<u8> = (0..=255).collect();
        let values = [
            every.clone(),
            "a&b=c#d\ne\0f😀".as_bytes().to_vec(),
            b"\\N".to_vec(),
            b"tab\there\r\n".to_vec(),
            b"param_p2=x&readonly=0".to_vec(),
            Vec::new(),
        ];
        for value in values {
            let mut r = req("SELECT hex({p1:String}), isNull({p2:Nullable(String)})");
            r.params = vec![SqlParam::Bytes(value.clone()), SqlParam::Bytes(value.clone())];
            // The text `\N` is never NULL.
            let expected = format!("{}\t0\n", hex(&value));
            assert_eq!(text(&c, &r).await, expected, "{value:?} as {}", s.user);
        }
        // Typed: a UInt64 beyond 2^53 keeps every digit (the reader too: not a setting).
        let mut r = req("SELECT {p1:UInt64} + 1");
        r.params = vec![SqlParam::Text("9007199254740993".into())];
        assert_eq!(text(&c, &r).await, "9007199254740994\n");
    }
}

/// Parameters travel in the URL. The server takes a field of up to 128 KiB (25.8: "HTML
/// Form Exception: Field value too long" beyond, in a multipart body too); the client
/// refuses a URL over 65,534 bytes first, with its own message, before dialing.
#[tokio::test]
async fn parameter_size_is_bounded_before_sending() {
    for s in servers() {
        let c = client(&s);
        let mut r = req("SELECT length({p1:String})");
        r.params = vec![SqlParam::Text("a".repeat(65_000))];
        assert_eq!(text(&c, &r).await, "65000\n");
        let opened = c.connections_opened();
        let mut r = req("SELECT length({p1:String})");
        r.params = vec![SqlParam::Text("a".repeat(70_000))];
        let e = c.send(&r, &never()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("too long to send"), "{}", e.message);
        assert_eq!(c.connections_opened(), opened, "nothing was sent");
        // A composite type is refused too: its value would be read without unescaping.
        let mut r = req("SELECT {p1:Array(String)}");
        r.params = vec![SqlParam::Text("['a']".into())];
        assert_eq!(c.send(&r, &never()).await.unwrap_err().kind, ErrorKind::Invalid);
    }
}

#[tokio::test]
async fn wrong_password_is_auth_without_secret() {
    for mut s in servers() {
        s.password = "wrong-secret-358".into();
        let c = client(&s);
        let e = send_err(&c, &req("SELECT 1")).await;
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(e.message.starts_with("Code: 516."), "{}", e.message);
        assert!(!e.message.contains("wrong-secret"), "{}", e.message);
        assert!(!e.message.contains("(version"), "{}", e.message);
        assert!(!format!("{e:?} {c:?}").contains("wrong-secret"));
    }
}

#[tokio::test]
async fn server_errors_keep_code_and_kind() {
    for s in servers() {
        let c = client(&s);
        let e = send_err(&c, &req("SELEC 1")).await;
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.starts_with("Code: 62. DB::Exception: Syntax error"), "{}", e.message);
        let e = send_err(&c, &req("SELECT throwIf(1, 'boom-358')")).await;
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.contains("boom-358") && !e.message.contains("(version"));
        let mut r = req("SELECT 1");
        r.database = Some("no_such_db_358".into());
        let e = send_err(&c, &r).await;
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.starts_with("Code: 81."), "{}", e.message);
        // An expired or unknown server session (spec §6.7).
        let mut r = req("SELECT 1");
        r.session = Some(ServerSession {
            id: format!("tablemax-{}", uuid::Uuid::new_v4()),
            timeout_secs: None,
            check: true,
        });
        let e = send_err(&c, &r).await;
        assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        assert!(e.message.starts_with("Code: 372."), "{}", e.message);
    }
    // A `readonly = 1` user may not send a setting: the server refuses it (164).
    let reader = client(&server(&clickhouse_reader_url()));
    let mut r = req("SELECT 1");
    r.settings = read_guard();
    let e = send_err(&reader, &r).await;
    assert_eq!(e.kind, ErrorKind::Query);
    assert!(e.message.starts_with("Code: 164."), "{}", e.message);
    // Once the session knows the level (Task 7's probe), the transport refuses first.
    assert_eq!(text(&reader, &req("SELECT getSetting('readonly')")).await, "1\n");
    reader.set_server_readonly(1);
    let opened = reader.connections_opened();
    let e = reader.send(&r, &never()).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    assert_eq!(reader.connections_opened(), opened, "nothing was sent");
    // And no write.
    let e = send_err(&reader, &req("CREATE TABLE tablemax_test.never_358 (a UInt8) ENGINE = Memory")).await;
    assert_eq!(e.kind, ErrorKind::Query);
    assert!(e.message.starts_with("Code: 497."), "{}", e.message);
}

#[tokio::test]
async fn settings_and_sessions_reach_the_server() {
    for s in servers() {
        let c = client(&s);
        let mut r = req("SELECT getSetting('readonly'), getSetting('stream_like_engine_allow_direct_select')");
        r.settings = vec![
            ("readonly", "2".into()),
            ("stream_like_engine_allow_direct_select", "0".into()),
        ];
        assert_eq!(text(&c, &r).await, "2\tfalse\n");
        // default_format applies to a statement without its own FORMAT.
        let mut r = req("SELECT 1 AS one");
        r.settings = vec![("default_format", "TabSeparatedWithNamesAndTypes".into())];
        assert_eq!(text(&c, &r).await, "one\nUInt8\n1\n");
    }
}

#[tokio::test]
async fn server_session_keeps_state() {
    for s in servers() {
        let c = client(&s);
        let session = ServerSession {
            id: format!("tablemax-{}", uuid::Uuid::new_v4()),
            timeout_secs: Some(60),
            check: false,
        };
        let in_session = |sql: &str, check: bool| {
            let mut r = req(sql);
            r.session = Some(ServerSession {
                check,
                ..session.clone()
            });
            r
        };
        assert_eq!(text(&c, &in_session("SET max_threads = 3", false)).await, "");
        assert_eq!(text(&c, &in_session("SELECT getSetting('max_threads')", true)).await, "3\n");
        // A setting sent with one request does not stay in the session (K5).
        let mut r = in_session("SELECT getSetting('readonly')", true);
        r.settings = vec![("readonly", "2".into())];
        assert_eq!(text(&c, &r).await, "2\n");
        assert_eq!(text(&c, &in_session("SELECT getSetting('readonly')", true)).await, "0\n");
    }
}

#[tokio::test]
async fn insert_summary_counts_written_rows() {
    for s in servers() {
        let c = client(&s);
        let table = format!("tablemax_test.{}", common::unique_schema());
        sql(&c, &format!("CREATE TABLE {table} (n UInt64) ENGINE = Memory")).await;
        let mut resp = c
            .send(&req(&format!("INSERT INTO {table} SELECT number FROM numbers(3)")), &never())
            .await
            .unwrap();
        assert_eq!(resp.summary.map(|s| s.written_rows), Some(3));
        assert_eq!(read_body(&mut resp).await, (Vec::new(), Chunk::End));
        sql(&c, &format!("DROP TABLE {table}")).await;
    }
}

#[tokio::test]
async fn idle_connection_is_reused_then_replaced() {
    for s in servers() {
        let c = client(&s);
        assert_eq!(sql(&c, "SELECT 1").await, "1\n");
        assert_eq!(sql(&c, "SELECT 2").await, "2\n");
        assert_eq!(c.connections_opened(), 1, "reused within 2 s");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(sql(&c, "SELECT 3").await, "3\n");
        assert_eq!(c.connections_opened(), 2, "replaced after 2 s");
        // A failed request does not keep its connection.
        send_err(&c, &req("SELEC 1")).await;
        assert_eq!(sql(&c, "SELECT 4").await, "4\n");
        assert_eq!(c.connections_opened(), 3);
        c.close_idle();
        assert_eq!(sql(&c, "SELECT 5").await, "5\n");
        assert_eq!(c.connections_opened(), 4);
    }
}

/// 25.8 when a query fails after rows were sent: a 200, the rows, `__exception__` and the
/// exception's text, then the connection closes without the last chunk (no exception tag
/// header in this version). That is `Broken`, never `End`, and the text is in the tail.
#[tokio::test]
async fn mid_stream_exception_is_a_broken_body() {
    for s in servers() {
        let c = client(&s);
        let r = req(
            "SELECT number, repeat('x', 1000) AS pad, throwIf(number = 5000, 'boom-358') \
             FROM numbers(10000) SETTINGS max_block_size = 100, max_threads = 1 \
             FORMAT TabSeparatedWithNamesAndTypes",
        );
        let mut resp = c.send(&r, &never()).await.unwrap();
        assert_eq!(resp.exception_tag, None);
        let (body, end) = read_body(&mut resp).await;
        assert_eq!(end, Chunk::Broken);
        assert!(body.len() > 1_000_000, "rows came first: {} bytes", body.len());
        let tail = String::from_utf8_lossy(&body[body.len() - 4096..]);
        assert!(tail.contains("__exception__"), "{tail}");
        assert!(tail.contains("Code: 395.") && tail.contains("boom-358"), "{tail}");
        // Then the client works on.
        assert_eq!(sql(&c, "SELECT 1").await, "1\n");
    }
}

#[tokio::test]
async fn tls_modes_against_the_https_port() {
    let s = servers().remove(0);
    let port = clickhouse_tls_port();
    let tls_client = |host: &str, mode: SslMode, ca: Option<&str>| {
        let mut t = target(&s);
        t.route = direct(host, port);
        t.host = host.into();
        t.port = port;
        t.tls = rustls_client_config(&ssl(mode, ca)).unwrap();
        assert!(t.tls.is_some());
        HttpClient::new(t).unwrap()
    };
    // `require`: encrypted, not checked.
    assert_eq!(sql(&tls_client(&s.host, SslMode::Require, None), "SELECT 1").await, "1\n");
    // `verifyCa`: the chain, not the name.
    let c = tls_client(&s.host, SslMode::VerifyCa, Some("ca.pem"));
    assert_eq!(sql(&c, "SELECT 1").await, "1\n");
    let e = send_err(&tls_client(&s.host, SslMode::VerifyCa, Some("foreign-ca.pem")), &req("SELECT 1")).await;
    // The drivers' shared mapping (`tls::certificate_error`): a kind the UI asks about, a
    // fixed text.
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::CertificateUntrusted, CERT_UNTRUSTED));
    // `verifyFull`: the name too (the test certificate has no IP address).
    let c = tls_client("localhost", SslMode::VerifyFull, Some("ca.pem"));
    assert_eq!(sql(&c, "SELECT 1").await, "1\n");
    let e = send_err(&tls_client(&s.host, SslMode::VerifyFull, Some("ca.pem")), &req("SELECT 1")).await;
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::CertificateUntrusted, CERT_WRONG_HOST));
    let e = send_err(&tls_client("localhost", SslMode::VerifyFull, Some("foreign-ca.pem")), &req("SELECT 1")).await;
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::CertificateUntrusted, CERT_UNTRUSTED));
}

/// TLS to the HTTP port, plain HTTP to the HTTPS port: the fixed texts that say what to
/// change. Nothing falls back to the other.
#[tokio::test]
async fn wrong_port_for_the_tls_mode_says_so() {
    let s = servers().remove(0);
    let mut t = target(&s);
    t.tls = rustls_client_config(&ssl(SslMode::Require, None)).unwrap();
    let e = send_err(&HttpClient::new(t).unwrap(), &req("SELECT 1")).await;
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::TlsUnavailable, TLS_UNAVAILABLE));
    let mut t = target(&s);
    t.route = direct(&s.host, clickhouse_tls_port());
    t.port = clickhouse_tls_port();
    let e = send_err(&HttpClient::new(t).unwrap(), &req("SELECT 1")).await;
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(
        e.message.contains("closed the connection without answering; if it is an HTTPS port"),
        "{}",
        e.message
    );
}

/// Abort while the server computes (nothing sent yet), and while rows flow: `Cancelled` at
/// once, and with the read guard the server stops the query (measured on 25.8: about 0.1 s
/// silent, 0.3 s streaming).
#[tokio::test]
async fn abort_drops_the_request_fast() {
    for s in servers() {
        let c = client(&s);
        let admin = client(&s);
        for streaming in [false, true] {
            let mut r = req(if streaming {
                "SELECT sleepEachRow(0.5) FROM numbers(100) SETTINGS max_block_size = 1"
            } else {
                "SELECT sum(sleepEachRow(0.1)) FROM numbers(200) SETTINGS max_block_size = 1"
            });
            r.settings = read_guard();
            let (handle, signal) = abort_pair();
            let id = r.query_id.clone();
            let (took, result) = if streaming {
                let mut resp = c.send(&r, &signal).await.unwrap();
                assert!(matches!(resp.next_chunk(&signal).await.unwrap(), Chunk::Data(_)));
                let start = Instant::now();
                handle.abort();
                (start.elapsed(), resp.next_chunk(&signal).await.map(|_| ()))
            } else {
                let aborter = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    handle.abort();
                    Instant::now()
                });
                let result = c.send(&r, &signal).await.map(|_| ());
                (aborter.await.unwrap().elapsed(), result)
            };
            assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled);
            assert!(took < Duration::from_millis(200), "streaming {streaming}: {took:?}");
            let gone = gone_within(&admin, &id, Duration::from_secs(3)).await;
            assert!(gone.is_some(), "streaming {streaming}: the server still runs {id}");
            // The connection was closed: the next request opens another.
            let opened = c.connections_opened();
            assert_eq!(sql(&c, "SELECT 7").await, "7\n");
            assert_eq!(c.connections_opened(), opened + 1);
        }
    }
}

/// Dropping an answer half read closes its connection: the next request gets a new one and
/// its own answer, never the rest of the old one.
#[tokio::test]
async fn an_abandoned_answer_never_serves_the_next_request() {
    for s in servers() {
        let c = client(&s);
        let admin = client(&s);
        let mut r = req("SELECT number, repeat('y', 100) FROM numbers(100000000)");
        r.settings = read_guard();
        let id = r.query_id.clone();
        let mut resp = c.send(&r, &never()).await.unwrap();
        assert!(matches!(resp.next_chunk(&never()).await.unwrap(), Chunk::Data(_)));
        drop(resp);
        assert_eq!(sql(&c, "SELECT 'next'").await, "next\n");
        assert_eq!(c.connections_opened(), 2);
        assert!(gone_within(&admin, &id, Duration::from_secs(3)).await.is_some());
    }
}

/// A `readonly = 1` user cannot send `cancel_http_readonly_queries_on_client_close`: on
/// 25.8, a query of theirs that has sent nothing yet runs on after the connection closes.
/// `KILL QUERY` is the way (Task 7), and it needs `SELECT(query_id, user, query) ON
/// system.processes`, which the test's reader does not have: the server says so (497).
#[tokio::test]
async fn readonly_user_query_outlives_the_abandon() {
    let s = servers().remove(0);
    let admin = client(&s);
    let table = format!("tablemax_test.{}", common::unique_schema());
    sql(&admin, &format!("CREATE TABLE {table} (n UInt64) ENGINE = Memory")).await;
    // One row per block: the sleep below is per block, at most 3 s each.
    sql(
        &admin,
        &format!(
            "INSERT INTO {table} SELECT number FROM numbers(2000) SETTINGS max_block_size = 1, \
             min_insert_block_size_rows = 1, min_insert_block_size_bytes = 1"
        ),
    )
    .await;
    let reader = client(&server(&clickhouse_reader_url()));
    let r = req(&format!("SELECT sum(sleepEachRow(0.25)) FROM {table}"));
    let id = r.query_id.clone();
    let (handle, signal) = abort_pair();
    let aborter = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        handle.abort();
    });
    let e = reader.send(&r, &signal).await.unwrap_err();
    aborter.await.unwrap();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let still = running(&admin, &id).await;
    let mut k = req("KILL QUERY WHERE query_id = {p1:String} ASYNC");
    k.params = vec![SqlParam::Text(id.clone())];
    let killed = reader.send_on(None, &k).await;
    kill(&admin, &id).await;
    sql(&admin, &format!("DROP TABLE {table}")).await;
    assert!(still, "25.8 kept running a closed readonly = 1 query");
    let e = killed.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.starts_with("Code: 497."), "{}", e.message);
    assert!(e.message.contains("system.processes"), "{}", e.message);
}

/// `send_on`: a new connection to the address a request reached, never pooled.
#[tokio::test]
async fn send_on_kills_by_query_id() {
    for s in servers() {
        let c = client(&s);
        let admin = client(&s);
        // A write: the abandon alone does not stop it (no read guard can apply).
        let table = format!("tablemax_test.{}", common::unique_schema());
        sql(&admin, &format!("CREATE TABLE {table} (n UInt64) ENGINE = Memory")).await;
        let r = req(&format!(
            "INSERT INTO {table} SELECT sleepEachRow(0.5) FROM numbers(100) SETTINGS max_block_size = 1"
        ));
        let id = r.query_id.clone();
        let (handle, signal) = abort_pair();
        let aborter = tokio::spawn({
            let handle = handle.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(700)).await;
                handle.abort();
            }
        });
        assert_eq!(c.send(&r, &signal).await.unwrap_err().kind, ErrorKind::Cancelled);
        aborter.await.unwrap();
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(running(&admin, &id).await, "an abandoned INSERT … SELECT runs on");
        // Where it went is known although it never answered.
        let peer = handle.peer();
        assert_eq!(peer.map(|a| a.port()), Some(s.port));
        let mut k = req("KILL QUERY WHERE query_id IN ({p1:String}) ASYNC");
        k.params = vec![SqlParam::Text(id.clone())];
        let opened = c.connections_opened();
        c.send_on(peer, &k).await.unwrap();
        assert_eq!(c.connections_opened(), opened + 1);
        assert!(gone_within(&admin, &id, Duration::from_secs(3)).await.is_some());
        sql(&admin, &format!("DROP TABLE {table}")).await;
    }
}

// --- Children: SSH without a listener, proxy variables ------------------------------

fn run_child(name: &str, envs: &[(&str, &str)]) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([name, "--exact", "--ignored", "--nocapture"]);
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{name} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn through_ssh_http_and_https_verify_full() {
    run_child("ssh_child", &[]);
}

/// Through the test sshd to `clickhouse25:8123` and `clickhouse25:8443`, `verifyFull` on
/// the name `clickhouse25`: the process listens on no port at any point.
#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run by through_ssh_http_and_https_verify_full in a child process of its own"]
async fn ssh_child() {
    use common::{listening_ports, ssh_addr};
    use tablemax_lib::ssh::known_hosts::KnownHosts;
    use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, open_tunnel};

    // The check sees a listener when there is one.
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert_eq!(listening_ports(), [probe.local_addr().unwrap().port()]);
    drop(probe);
    assert_eq!(listening_ports(), [0u16; 0]);

    let dir = tempfile::tempdir().unwrap();
    let (host, port) = ssh_addr();
    let ssh = SshTarget {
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
    let open = |remote_port: u16| {
        let ssh = &ssh;
        let policy = &policy;
        async move {
            match open_tunnel(ssh, "clickhouse25", remote_port, &policy(None)).await {
                Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
                    open_tunnel(ssh, "clickhouse25", remote_port, &policy(Some(e.message)))
                        .await
                        .unwrap()
                }
                other => other.unwrap(),
            }
        }
    };
    let s = servers().remove(0);
    for (remote_port, mode) in [(8123, SslMode::Disable), (8443, SslMode::VerifyFull)] {
        let tunnel = open(remote_port).await;
        let mut t = target(&s);
        t.route = Route {
            host: "clickhouse25".into(),
            port: remote_port,
            traffic: tunnel.traffic().clone(),
            tunnel: Some(tunnel.clone()),
        };
        t.host = "clickhouse25".into();
        t.port = remote_port;
        t.tls = rustls_client_config(&ssl(mode, Some("ca.pem"))).unwrap();
        let c = HttpClient::new(t).unwrap();
        let mut resp = c.send(&req("SELECT 1"), &never()).await.unwrap();
        assert_eq!(resp.peer, None, "through SSH the server resolves the name");
        assert_eq!(read_body(&mut resp).await, (b"1\n".to_vec(), Chunk::End));
        assert_eq!(listening_ports(), [0u16; 0], "port {remote_port}");
        // A kill goes through the tunnel too.
        c.send_on(None, &req("SELECT 2")).await.unwrap();
        assert!(tunnel.traffic().totals().read > 0);
        assert_eq!(listening_ports(), [0u16; 0], "port {remote_port}, after send_on");
        // The name checked is the server's, not the tunnel's end.
        if mode == SslMode::VerifyFull {
            let mut t = target(&s);
            t.route = Route {
                host: "clickhouse25".into(),
                port: remote_port,
                traffic: tunnel.traffic().clone(),
                tunnel: Some(tunnel.clone()),
            };
            t.host = "mysql8".into();
            t.port = remote_port;
            t.tls = rustls_client_config(&ssl(mode, Some("foreign-ca.pem"))).unwrap();
            let e = send_err(&HttpClient::new(t).unwrap(), &req("SELECT 1")).await;
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::CertificateUntrusted, CERT_UNTRUSTED)
            );
        }
        tunnel.close().await;
    }
    assert_eq!(listening_ports(), [0u16; 0]);
}

#[test]
fn proxy_variables_are_ignored() {
    // A proxy that does not exist: a client that used it would fail.
    let dead = "http://127.0.0.1:9";
    run_child(
        "proxy_child",
        &[
            ("HTTP_PROXY", dead),
            ("http_proxy", dead),
            ("HTTPS_PROXY", dead),
            ("https_proxy", dead),
            ("ALL_PROXY", dead),
            ("all_proxy", dead),
        ],
    );
}

#[tokio::test]
#[ignore = "run by proxy_variables_are_ignored with proxy variables set"]
async fn proxy_child() {
    assert_eq!(std::env::var("HTTP_PROXY").as_deref(), Ok("http://127.0.0.1:9"));
    for s in servers() {
        assert_eq!(sql(&client(&s), "SELECT 1").await, "1\n");
    }
}

// --- Fake servers --------------------------------------------------------------------

/// A fake server on loopback: every connection goes to `serve` with its number (0, 1…).
async fn fake<F, Fut>(serve: F) -> u16
where
    F: Fn(TcpStream, usize) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut n = 0;
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(serve(stream, n));
            n += 1;
        }
    });
    port
}

/// Reads one request: its head, then `Content-Length` bytes of body (at most 1 MiB kept).
async fn read_request(s: &mut TcpStream) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 8192];
    let head_end = loop {
        if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        match s.read(&mut buf).await {
            Ok(0) | Err(_) => return raw,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    };
    let head = String::from_utf8_lossy(&raw[..head_end]).to_ascii_lowercase();
    let length: usize = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while raw.len() < head_end + length.min(1 << 20) {
        match s.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
        }
    }
    raw
}

fn fake_target(port: u16) -> HttpTarget {
    install_crypto_provider();
    HttpTarget {
        route: direct("127.0.0.1", port),
        tls: None,
        host: "127.0.0.1".into(),
        port,
        user: "fake-user".into(),
        password: Some("fake-secret-358".into()),
    }
}

fn fake_client(port: u16, timeouts: Timeouts) -> HttpClient {
    HttpClient::with_timeouts(fake_target(port), timeouts).unwrap()
}

/// Answers every request of every connection with `answer`, then keeps the connection
/// open for a while (or closes it when `close`).
async fn answering(answer: Vec<u8>, close: bool) -> u16 {
    let answer = Arc::new(answer);
    fake(move |mut s, _| {
        let answer = answer.clone();
        async move {
            read_request(&mut s).await;
            let _ = s.write_all(&answer).await;
            if !close {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    })
    .await
}

/// The error of the first request to a fake answering `answer`, and how long it took.
async fn fake_err(answer: &[u8], close: bool) -> (AppError, Duration) {
    let port = answering(answer.to_vec(), close).await;
    let c = fake_client(port, Timeouts::default());
    let start = Instant::now();
    let e = send_err(&c, &req("SELECT 1")).await;
    (e, start.elapsed())
}

/// The chunks of the body of a fake's 200 answer.
async fn fake_body(answer: &[u8]) -> (Vec<u8>, Chunk) {
    let port = answering(answer.to_vec(), true).await;
    let c = fake_client(port, Timeouts::default());
    let mut resp = c.send(&req("SELECT 1"), &never()).await.unwrap();
    read_body(&mut resp).await
}

#[tokio::test]
async fn not_http_answers_are_refused() {
    let mysql_greeting = b"\x4a\x00\x00\x00\x0a8.4.0\x00\x08\x00\x00\x00abcdefgh\x00\xff\xf7".to_vec();
    for answer in [
        b"SSH-2.0-OpenSSH_9.6p1 Ubuntu-3ubuntu13\r\n".to_vec(),
        mysql_greeting,
        b"hello, this is HTTP/0.9\n".to_vec(),
        b"\x00\x01\x02\x03garbage\r\n\r\n".to_vec(),
        b"HTTP/1.1 abc OK\r\n\r\n".to_vec(),
    ] {
        for close in [false, true] {
            let (e, took) = fake_err(&answer, close).await;
            assert_eq!(e.kind, ErrorKind::Connection, "{answer:?}: {}", e.message);
            assert!(e.message.contains("did not answer as an HTTP server"), "{answer:?}: {}", e.message);
            assert!(took < Duration::from_secs(3), "{answer:?}: {took:?}");
        }
    }
    // A TLS record where an HTTP answer was expected: the fixed text.
    let (e, _) = fake_err(b"\x15\x03\x03\x00\x02\x02\x46", true).await;
    assert!(e.message.contains("answered with TLS: it is an HTTPS port"), "{}", e.message);
}

#[tokio::test]
async fn oversized_heads_are_refused() {
    // A header of 64 MiB: refused after at most 64 KiB, long before the server is done.
    let written = Arc::new(AtomicU64::new(0));
    let w = written.clone();
    let port = fake(move |mut s, _| {
        let w = w.clone();
        async move {
            read_request(&mut s).await;
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nX-Big: ").await;
            let piece = vec![b'a'; 1 << 20];
            for _ in 0..64 {
                if s.write_all(&piece).await.is_err() {
                    break;
                }
                w.fetch_add(piece.len() as u64, Ordering::SeqCst);
            }
        }
    })
    .await;
    let start = Instant::now();
    let e = send_err(&fake_client(port, Timeouts::default()), &req("SELECT 1")).await;
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(e.message.contains("head larger than 64 KiB"), "{}", e.message);
    assert!(start.elapsed() < Duration::from_secs(3));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(written.load(Ordering::SeqCst) < 32 << 20, "the client stopped reading");
    // 100,000 headers.
    let mut answer = b"HTTP/1.1 200 OK\r\n".to_vec();
    for i in 0..100_000 {
        answer.extend_from_slice(format!("X-{i}: 1\r\n").as_bytes());
    }
    answer.extend_from_slice(b"Content-Length: 0\r\n\r\n");
    let (e, _) = fake_err(&answer, false).await;
    assert!(e.message.contains("more than 100 header lines"), "{}", e.message);
    // 101 short ones: still too many.
    let mut answer = b"HTTP/1.1 200 OK\r\n".to_vec();
    for i in 0..101 {
        answer.extend_from_slice(format!("X-{i}: 1\r\n").as_bytes());
    }
    answer.extend_from_slice(b"Content-Length: 0\r\n\r\n");
    let (e, _) = fake_err(&answer, false).await;
    assert!(e.message.contains("more than 100 header lines"), "{}", e.message);
}

#[tokio::test]
async fn a_short_content_length_is_a_broken_body() {
    let mut answer = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n".to_vec();
    answer.extend_from_slice(&[b'r'; 50]);
    assert_eq!(fake_body(&answer).await, (vec![b'r'; 50], Chunk::Broken));
    // Exactly its length: complete.
    let mut answer = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n".to_vec();
    answer.extend_from_slice(&[b'r'; 100]);
    assert_eq!(fake_body(&answer).await, (vec![b'r'; 100], Chunk::End));
    // A row cut in the middle, the connection closed: broken, not a shorter result.
    let answer = b"HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\nn\nUInt8\n1\n2";
    assert_eq!(fake_body(answer).await.1, Chunk::Broken);
}

#[tokio::test]
async fn chunked_bodies_end_only_on_their_last_chunk() {
    let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
    let with = |body: &[u8]| [&head[..], body].concat();
    assert_eq!(
        fake_body(&with(b"5\r\nhello\r\n0\r\n\r\n")).await,
        (b"hello".to_vec(), Chunk::End)
    );
    // No last chunk: the 25.8 shape of a failed query.
    assert_eq!(fake_body(&with(b"5\r\nhello\r\n")).await, (b"hello".to_vec(), Chunk::Broken));
    // A row cut in the middle.
    assert_eq!(fake_body(&with(b"b\r\nn\nUInt8\n1\n2\r\n")).await.1, Chunk::Broken);
    // A bad chunk size, a chunk longer than said.
    assert_eq!(fake_body(&with(b"5\r\nhello\r\nzz\r\nxx\r\n0\r\n\r\n")).await.1, Chunk::Broken);
    assert_eq!(fake_body(&with(b"2\r\nhello\r\n0\r\n\r\n")).await.1, Chunk::Broken);
    // Trailers are read and ignored.
    assert_eq!(
        fake_body(&with(b"5\r\nhello\r\n0\r\nX-Trailer: 1\r\n\r\n")).await,
        (b"hello".to_vec(), Chunk::End)
    );
    // Trailers beyond the bound: broken.
    let mut huge = b"5\r\nhello\r\n0\r\n".to_vec();
    huge.extend_from_slice(format!("X-T: {}\r\n\r\n", "t".repeat(200_000)).as_bytes());
    assert_eq!(fake_body(&with(&huge)).await.1, Chunk::Broken);
}

/// The dripping server sends its head, then one byte of body per second.
async fn dripping(closed: Arc<AtomicUsize>) -> u16 {
    fake(move |mut s, _| {
        let closed = closed.clone();
        async move {
            read_request(&mut s).await;
            let _ = s
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1\r\nx\r\n")
                .await;
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if s.write_all(b"1\r\nx\r\n").await.is_err() {
                    closed.fetch_add(1, Ordering::SeqCst);
                    return;
                }
            }
        }
    })
    .await
}

#[tokio::test]
async fn a_dripping_body_hits_the_idle_deadline_and_abort_is_immediate() {
    let closed = Arc::new(AtomicUsize::new(0));
    let port = dripping(closed.clone()).await;
    let timeouts = Timeouts {
        idle: Some(Duration::from_millis(300)),
        ..Timeouts::default()
    };
    let c = fake_client(port, timeouts);
    let mut resp = c.send(&req("SELECT 1"), &never()).await.unwrap();
    assert_eq!(resp.next_chunk(&never()).await.unwrap(), Chunk::Data("x".into()));
    let start = Instant::now();
    let e = resp.next_chunk(&never()).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConnectionLost);
    assert!(e.message.contains("sent nothing for 300 ms"), "{}", e.message);
    assert!(start.elapsed() < Duration::from_millis(900), "{:?}", start.elapsed());
    // The default deadline is long: the drip goes on until the caller aborts.
    let c = fake_client(port, Timeouts::default());
    let (handle, signal) = abort_pair();
    let mut resp = c.send(&req("SELECT 1"), &signal).await.unwrap();
    let reader = tokio::spawn(async move {
        let mut got = 0;
        loop {
            match resp.next_chunk(&signal).await {
                Ok(Chunk::Data(b)) => got += b.len(),
                Ok(other) => panic!("{other:?}"),
                Err(e) => return (got, e, Instant::now()),
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let aborted = Instant::now();
    handle.abort();
    let (got, e, at) = reader.await.unwrap();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(at - aborted < Duration::from_millis(200));
    assert!(got >= 2, "{got}");
    // The server sees the connection closed (its next write fails).
    let start = Instant::now();
    while closed.load(Ordering::SeqCst) < 2 && start.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(closed.load(Ordering::SeqCst), 2, "both connections were closed");
}

#[tokio::test]
async fn a_dripping_or_endless_head_hits_the_head_deadline() {
    let timeouts = Timeouts {
        head: Duration::from_secs(1),
        ..Timeouts::default()
    };
    let drip = fake(|mut s, _| async move {
        read_request(&mut s).await;
        let _ = s.write_all(b"HTTP/1.1 200 OK\r\nX-Slow: ").await;
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if s.write_all(b"s").await.is_err() {
                return;
            }
        }
    })
    .await;
    let endless = fake(|mut s, _| async move {
        read_request(&mut s).await;
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").await.is_err() {
                return;
            }
        }
    })
    .await;
    for port in [drip, endless] {
        let start = Instant::now();
        let e = send_err(&fake_client(port, timeouts), &req("SELECT 1")).await;
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert!(e.message.contains("did not finish the head of its answer within 1 s"), "{}", e.message);
        let took = start.elapsed();
        assert!(took >= Duration::from_secs(1) && took < Duration::from_secs(3), "{took:?}");
    }
}

#[tokio::test]
async fn a_silent_server_waits_until_abort_or_its_first_byte_deadline() {
    let silent = fake(|mut s, _| async move {
        read_request(&mut s).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    })
    .await;
    // By default a query may compute as long as it needs: only the caller ends the wait.
    let c = fake_client(silent, Timeouts::default());
    let (handle, signal) = abort_pair();
    let r = req("SELECT 1");
    let send = c.send(&r, &signal);
    tokio::pin!(send);
    assert!(tokio::time::timeout(Duration::from_millis(1500), &mut send).await.is_err());
    handle.abort();
    let start = Instant::now();
    assert_eq!(send.await.unwrap_err().kind, ErrorKind::Cancelled);
    assert!(start.elapsed() < Duration::from_millis(200));
    // With a first-byte deadline.
    let timeouts = Timeouts {
        first_byte: Some(Duration::from_millis(500)),
        ..Timeouts::default()
    };
    let e = send_err(&fake_client(silent, timeouts), &req("SELECT 1")).await;
    assert_eq!(e.kind, ErrorKind::ConnectionLost);
    assert!(e.message.contains("did not start answering within 500 ms"), "{}", e.message);
}

#[tokio::test]
async fn a_server_that_does_not_read_hits_the_send_deadline() {
    let deaf = fake(|s, _| async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(s);
    })
    .await;
    let timeouts = Timeouts {
        send: Duration::from_secs(1),
        ..Timeouts::default()
    };
    let big = format!("SELECT '{}'", "z".repeat(64 << 20));
    let start = Instant::now();
    let e = send_err(&fake_client(deaf, timeouts), &req(&big)).await;
    assert_eq!(e.kind, ErrorKind::ConnectionLost);
    assert!(e.message.contains("did not read the request for 1 s"), "{}", e.message);
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

#[tokio::test]
async fn unasked_compression_is_refused() {
    for header in [
        "Content-Encoding: gzip",
        "Content-Encoding: br",
        "Content-Encoding: identity, zstd",
        "Transfer-Encoding: gzip, chunked",
    ] {
        // A gzip member's first bytes.
        let answer = [
            format!("HTTP/1.1 200 OK\r\n{header}\r\nContent-Length: 4\r\n\r\n").into_bytes(),
            b"\x1f\x8b\x08\x00".to_vec(),
        ]
        .concat();
        let (e, _) = fake_err(&answer, false).await;
        assert_eq!(e.kind, ErrorKind::Connection, "{header}");
        assert!(
            e.message.contains("compressed its answer") || e.message.contains("transfer coding"),
            "{header}: {}",
            e.message
        );
    }
}

#[tokio::test]
async fn an_answer_without_framing_is_refused() {
    let (e, _) = fake_err(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n1\nUInt8\n1\n", true).await;
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(e.message.contains("without saying where its answer ends"), "{}", e.message);
    // HTTP/1.0 without a length: the same.
    let (e, _) = fake_err(b"HTTP/1.0 200 OK\r\n\r\n1\n", true).await;
    assert!(e.message.contains("without saying where its answer ends"), "{}", e.message);
}

#[tokio::test]
async fn error_pages_are_cut_and_kinded() {
    let page = format!(
        "<html><head><title>Bad</title></head>\n<body>{}\x1b[31m</body></html>",
        "é".repeat(500_000)
    );
    for (status, kind) in [
        ("401 Unauthorized", ErrorKind::Auth),
        ("403 Forbidden", ErrorKind::Auth),
        ("404 Not Found", ErrorKind::Connection),
        ("500 Internal Server Error", ErrorKind::Connection),
        ("502 Bad Gateway", ErrorKind::Connection),
    ] {
        for framing in ["content-length", "chunked", "close"] {
            let head = match framing {
                "content-length" => format!("Content-Length: {}\r\n", page.len()),
                "chunked" => "Transfer-Encoding: chunked\r\n".to_string(),
                _ => "Connection: close\r\n".to_string(),
            };
            let body = if framing == "chunked" {
                format!("{:x}\r\n{page}\r\n0\r\n\r\n", page.len())
            } else {
                page.clone()
            };
            let answer = format!("HTTP/1.1 {status}\r\nContent-Type: text/html\r\n{head}\r\n{body}");
            let (e, took) = fake_err(answer.as_bytes(), framing == "close").await;
            assert_eq!(e.kind, kind, "{status}: {}", e.message);
            assert!(e.message.contains(&format!("HTTP {status}")), "{}", e.message);
            assert!(e.message.contains("<html><head><title>Bad</title>"), "{}", e.message);
            assert!(e.message.chars().count() < 2_200, "{status}: cut");
            assert!(!e.message.chars().any(char::is_control), "{status}");
            assert!(took < Duration::from_secs(3), "{status} {framing}: {took:?}");
        }
    }
    // ClickHouse's own error shape behind the same statuses keeps ClickHouse's kind.
    let answer = b"HTTP/1.1 500 Internal Server Error\r\nX-ClickHouse-Exception-Code: 60\r\nContent-Length: 64\r\n\r\nCode: 60. DB::Exception: Unknown table x. (UNKNOWN_TABLE) (versi";
    let (e, _) = fake_err(answer, false).await;
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.starts_with("Code: 60. DB::Exception: Unknown table x."));
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let elsewhere_hits = Arc::new(AtomicUsize::new(0));
    let hits = elsewhere_hits.clone();
    let elsewhere = fake(move |mut s, _| {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            read_request(&mut s).await;
        }
    })
    .await;
    for status in ["301 Moved Permanently", "302 Found", "307 Temporary Redirect", "308 Permanent Redirect"] {
        let requests = Arc::new(AtomicUsize::new(0));
        let r2 = requests.clone();
        let answer = format!(
            "HTTP/1.1 {status}\r\nLocation: http://127.0.0.1:{elsewhere}/\r\nContent-Length: 0\r\n\r\n"
        );
        let port = fake(move |mut s, _| {
            let r2 = r2.clone();
            let answer = answer.clone();
            async move {
                loop {
                    if read_request(&mut s).await.is_empty() {
                        return;
                    }
                    r2.fetch_add(1, Ordering::SeqCst);
                    if s.write_all(answer.as_bytes()).await.is_err() {
                        return;
                    }
                }
            }
        })
        .await;
        let e = send_err(&fake_client(port, Timeouts::default()), &req("SELECT 1")).await;
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains(&format!("HTTP {status}, a redirect")), "{}", e.message);
        assert!(!e.message.contains(&elsewhere.to_string()), "{}", e.message);
        assert_eq!(requests.load(Ordering::SeqCst), 1, "{status}");
    }
    assert_eq!(elsewhere_hits.load(Ordering::SeqCst), 0);
}

/// What the server receives: the SQL as the body, the credentials in headers only; with a
/// TLS mode, nothing in clear, whatever the server answers.
#[tokio::test]
async fn credentials_travel_in_headers_and_never_in_clear_with_tls() {
    let seen = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
    let s2 = seen.clone();
    let port = fake(move |mut s, _| {
        let seen = s2.clone();
        async move {
            // Everything the client sends before it waits: a request, or a TLS ClientHello.
            let mut raw = Vec::new();
            let mut buf = vec![0u8; 64 * 1024];
            while let Ok(Ok(n)) =
                tokio::time::timeout(Duration::from_millis(300), s.read(&mut buf)).await
            {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            seen.lock().unwrap().push(raw);
            // ClickHouse's answer to bytes it cannot read.
            let _ = s
                .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: Close\r\n\r\n")
                .await;
        }
    })
    .await;
    let mut r = req("SELECT {p1:String}");
    r.params = vec![SqlParam::Text("value-358".into())];
    send_err(&fake_client(port, Timeouts::default()), &r).await;
    let mut t = fake_target(port);
    t.tls = rustls_client_config(&ssl(SslMode::Require, None)).unwrap();
    let e = send_err(&HttpClient::new(t).unwrap(), &req("SELECT 1")).await;
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::TlsUnavailable, TLS_UNAVAILABLE));
    let seen = seen.lock().unwrap();
    let plain = String::from_utf8_lossy(&seen[0]);
    let request_line = plain.lines().next().unwrap();
    assert!(request_line.starts_with("POST /?query_id=tablemax-"), "{request_line}");
    assert!(request_line.ends_with(" HTTP/1.1"), "{request_line}");
    assert!(request_line.contains("&param_p1=value-358"), "{request_line}");
    for secret in ["fake-secret", "fake-user", "SELECT"] {
        assert!(!request_line.contains(secret), "{request_line}");
    }
    let lower = plain.to_ascii_lowercase();
    assert!(lower.contains("\r\nx-clickhouse-user: fake-user\r\n"), "{plain}");
    assert!(lower.contains("\r\nx-clickhouse-key: fake-secret-358\r\n"), "{plain}");
    assert!(!lower.contains("authorization:") && !lower.contains("accept-encoding:"));
    assert!(plain.ends_with("\r\n\r\nSELECT {p1:String}"), "{plain}");
    let hello = &seen[1];
    assert_eq!(&hello[..2], b"\x16\x03", "a TLS ClientHello first");
    let hello = String::from_utf8_lossy(hello);
    assert!(!hello.contains("fake-secret") && !hello.to_ascii_lowercase().contains("x-clickhouse"));
}

/// A TLS mode pointed at a plain HTTP port whose server reads the ClientHello as the start
/// of a request line and waits for the rest (ClickHouse does that for about one hello in a
/// few dozen, until its `http_receive_timeout`, #894): not one byte comes back before the
/// handshake limit, and that is said as the TLS-unavailable text, within the limit. A server
/// that answers late, but within the limit, still gets the answer's own mapping.
#[tokio::test]
async fn a_plain_port_silent_after_the_client_hello_is_tls_unavailable() {
    let silent = fake(|mut s, _| async move {
        let mut buf = vec![0u8; 64 * 1024];
        let _ = s.read(&mut buf).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    })
    .await;
    let late = fake(|mut s, _| async move {
        let mut buf = vec![0u8; 64 * 1024];
        let _ = s.read(&mut buf).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = s
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: Close\r\n\r\n")
            .await;
    })
    .await;
    let limit = Duration::from_secs(1);
    let tls_client = |port| {
        let mut t = fake_target(port);
        t.tls = rustls_client_config(&ssl(SslMode::Require, None)).unwrap();
        HttpClient::with_timeouts(t, Timeouts { tls: limit, ..Timeouts::default() }).unwrap()
    };
    for port in [silent, late] {
        let start = Instant::now();
        let e = send_err(&tls_client(port), &req("SELECT 1")).await;
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::TlsUnavailable, TLS_UNAVAILABLE));
        assert!(start.elapsed() < limit + Duration::from_secs(2), "{:?}", start.elapsed());
    }
}

/// A server that sends the password back in its error: it is taken out.
#[tokio::test]
async fn an_echoed_password_is_redacted() {
    let port = fake(|mut s, _| async move {
        let request = read_request(&mut s).await;
        let mut answer = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n",
            request.len() + 20
        )
        .into_bytes();
        answer.extend_from_slice(b"Code: 1. you sent: ");
        answer.extend_from_slice(&request);
        answer.push(b'\n');
        let _ = s.write_all(&answer).await;
    })
    .await;
    let e = send_err(&fake_client(port, Timeouts::default()), &req("SELECT 1")).await;
    assert!(e.message.contains("you sent: POST"), "{}", e.message);
    assert!(!e.message.contains("fake-secret-358"), "{}", e.message);
    assert!(e.message.contains("<redacted>"), "{}", e.message);
}

/// A password echoed where the message is cut (character 1,990 of 2,000) leaves no prefix:
/// it is taken out of the raw body first. Also beyond the cut, and twice.
#[tokio::test]
async fn an_echoed_password_at_the_cut_leaves_nothing() {
    for at in [1_985, 1_990, 1_995, 60_000, 65_530] {
        let body = format!(
            "Code: 1. DB::Exception: {}fake-secret-358 and again fake-secret-358 {}",
            "x".repeat(at),
            "y".repeat(100)
        );
        let answer = format!(
            "HTTP/1.1 500 Internal Server Error\r\nX-ClickHouse-Exception-Code: 1\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (e, _) = fake_err(answer.as_bytes(), false).await;
        for prefix in ["fake-s", "fake-secret", "fake-secret-35"] {
            assert!(!e.message.contains(prefix), "at {at}: {prefix} in {}", e.message);
        }
    }
}

/// A connection the server dropped while it was idle in the pool: a read is sent again on
/// a new connection; a write is not (it may have run).
#[tokio::test]
async fn a_dead_reused_connection_is_retried_for_reads_only() {
    for retry_safe in [true, false] {
        let requests = Arc::new(AtomicUsize::new(0));
        let r2 = requests.clone();
        let port = fake(move |mut s, n| {
            let requests = r2.clone();
            async move {
                if read_request(&mut s).await.is_empty() {
                    return;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n").await;
                if n == 0 {
                    // The second request on this connection is read, then dropped unanswered.
                    if !read_request(&mut s).await.is_empty() {
                        requests.fetch_add(1, Ordering::SeqCst);
                    }
                    return;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        })
        .await;
        let c = fake_client(port, Timeouts::default());
        assert_eq!(text(&c, &req("SELECT 1")).await, "ok\n");
        let mut second = req("INSERT INTO t VALUES (1)");
        second.retry_safe = retry_safe;
        let result = c.send(&second, &never()).await;
        if retry_safe {
            let mut resp = result.unwrap();
            assert_eq!(read_body(&mut resp).await, (b"ok\n".to_vec(), Chunk::End));
            assert_eq!(c.connections_opened(), 2);
            assert_eq!(requests.load(Ordering::SeqCst), 3);
        } else {
            let e = result.unwrap_err();
            assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
            assert!(e.message.contains("closed before it answered"), "{}", e.message);
            assert_eq!(c.connections_opened(), 1);
            assert_eq!(requests.load(Ordering::SeqCst), 2);
        }
    }
}

/// 25.11+ frames an exception after rows with a tag announced in a header: the transport
/// hands the tag and the bytes to the decoder (Task 5), which makes it an error.
#[tokio::test]
async fn a_tagged_exception_reaches_the_decoder() {
    let body = b"n\nUInt8\n1\n__exception__\r\nqwertyuiopasdfgh\r\n30 Code: 395. DB::Exception: boom\n\r\nqwertyuiopasdfgh\r\n__exception__\r\n";
    let answer = [
        format!(
            "HTTP/1.1 200 OK\r\nX-ClickHouse-Exception-Tag: qwertyuiopasdfgh\r\nX-ClickHouse-Format: TabSeparatedWithNamesAndTypes\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes(),
        body.to_vec(),
    ]
    .concat();
    let port = answering(answer, true).await;
    let c = fake_client(port, Timeouts::default());
    let mut resp = c.send(&req("SELECT 1"), &never()).await.unwrap();
    assert_eq!(resp.exception_tag.as_deref(), Some("qwertyuiopasdfgh"));
    assert_eq!(resp.format.as_deref(), Some("TabSeparatedWithNamesAndTypes"));
    assert_eq!(read_body(&mut resp).await, (body.to_vec(), Chunk::End));
}

/// An expired certificate, signed by the test CA for `localhost`, made with `openssl ca`.
fn expired_certificate(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let run = |args: &[&str]| {
        let out = std::process::Command::new("openssl")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("openssl is needed to make an expired certificate");
        assert!(out.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    std::fs::write(dir.join("index.txt"), "").unwrap();
    std::fs::write(dir.join("serial"), "1000\n").unwrap();
    std::fs::write(
        dir.join("ca.cnf"),
        "[ca]\ndefault_ca = test\n[test]\ndatabase = index.txt\nserial = serial\n\
         new_certs_dir = .\ndefault_md = sha256\npolicy = any\nx509_extensions = ext\n\
         unique_subject = no\n[any]\ncommonName = supplied\n\
         [ext]\nsubjectAltName = DNS:localhost\nbasicConstraints = CA:FALSE\n",
    )
    .unwrap();
    run(&["req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "expired.key", "-out", "expired.csr", "-subj", "/CN=localhost"]);
    run(&[
        "ca", "-batch", "-config", "ca.cnf", "-cert", &tls_file("ca.pem"), "-keyfile", &tls_file("ca.key"),
        "-in", "expired.csr", "-out", "expired.pem", "-startdate", "20200101000000Z", "-enddate", "20200102000000Z",
        "-notext",
    ]);
    (dir.join("expired.pem"), dir.join("expired.key"))
}

/// A TLS fake that answers `SELECT 1`'s body with the given certificate.
async fn tls_fake(cert: &std::path::Path, key: &std::path::Path) -> u16 {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let key = PrivateKeyDer::from_pem_file(key).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    fake(move |s, _| {
        let acceptor = acceptor.clone();
        async move {
            let Ok(mut tls) = acceptor.accept(s).await else { return };
            let mut buf = vec![0u8; 8192];
            let _ = tls.read(&mut buf).await;
            let _ = tls
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n1\n")
                .await;
            let _ = tls.shutdown().await;
        }
    })
    .await
}

#[tokio::test]
async fn expired_certificate_is_refused() {
    install_crypto_provider();
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = expired_certificate(dir.path());
    let client_for = |port: u16, mode: SslMode| {
        let mut t = fake_target(port);
        t.route = direct("localhost", port);
        t.host = "localhost".into();
        t.tls = rustls_client_config(&ssl(mode, Some("ca.pem"))).unwrap();
        HttpClient::new(t).unwrap()
    };
    // The same fake with the stack's valid certificate passes: the fake is sound.
    let valid = tls_fake(std::path::Path::new(&tls_file("server.pem")), std::path::Path::new(&tls_file("server.key"))).await;
    assert_eq!(text(&client_for(valid, SslMode::VerifyFull), &req("SELECT 1")).await, "1\n");
    let expired = tls_fake(&cert, &key).await;
    for mode in [SslMode::VerifyFull, SslMode::VerifyCa] {
        let e = send_err(&client_for(expired, mode), &req("SELECT 1")).await;
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::CertificateUntrusted, CERT_EXPIRED),
            "{mode:?}"
        );
    }
    // `require` does not check the certificate (libpq's meaning, spec §4).
    assert_eq!(text(&client_for(expired, SslMode::Require), &req("SELECT 1")).await, "1\n");
}
