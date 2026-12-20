//! What an open session reports about its own transport (#612), against the test servers:
//! TLS with a verified certificate, TLS without verification, clear text, and `Prefer`
//! against a server with TLS and against one without. The test servers all offer TLS, so
//! "without" is a small proxy in front of them that refuses it (PostgreSQL: answers "N" to
//! the SSL request; MySQL / MariaDB: clears `CLIENT_SSL` in the greeting) and then relays
//! the rest as is. Each state is checked against what the server itself sees
//! (`pg_stat_ssl`, `Ssl_cipher`), directly and through a route of ours (the code path of
//! an SSH tunnel). Redis (#709) has no TLS negotiation: its state follows the mode, and its
//! "server without TLS" is the plain port of the same server.

mod common;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{mysql_urls, params_from_url, pg_urls, redis_params, redis_tls_url, redis_urls, ssl};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::tls::{SslMode, TlsState};
use tablemax_lib::driver::{self, ConnectParams, DriverKind, Session};
use tablemax_lib::flags::AppFlags;
use tablemax_lib::error::ErrorKind;
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, RedisSettings};
use tablemax_lib::traffic::Traffic;
use tablemax_lib::value::CellValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy, Debug)]
enum Refuse {
    Postgres,
    MySql,
    /// Redis cannot refuse TLS inside its protocol: "refusing" relays to the plain port
    /// `plain` of the same server instead.
    Redis { plain: u16 },
}

/// A proxy to `upstream` that refuses TLS to every client, then relays both ways.
async fn no_tls_proxy(upstream: SocketAddr, refuse: Refuse) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(relay_without_tls(client, upstream, refuse));
        }
    });
    addr
}

async fn relay_without_tls(mut client: TcpStream, upstream: SocketAddr, refuse: Refuse) {
    let target = match refuse {
        Refuse::Redis { plain } => SocketAddr::from(([127, 0, 0, 1], plain)),
        Refuse::Postgres | Refuse::MySql => upstream,
    };
    let Ok(mut server) = TcpStream::connect(target).await else {
        return;
    };
    match refuse {
        Refuse::Redis { .. } => {}
        Refuse::Postgres => {
            // The SSLRequest: length 8, code 80877103.
            let mut request = [0u8; 8];
            if client.read_exact(&mut request).await.is_err() {
                return;
            }
            assert_eq!(request, [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f], "SSLRequest");
            if client.write_all(b"N").await.is_err() {
                return;
            }
        }
        Refuse::MySql => {
            let mut head = [0u8; 4];
            if server.read_exact(&mut head).await.is_err() {
                return;
            }
            let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
            let mut greeting = vec![0u8; len];
            if server.read_exact(&mut greeting).await.is_err() {
                return;
            }
            // Protocol 10, version (NUL-terminated), thread id (4), scramble part 1 (8),
            // filler (1), then the lower two bytes of the capabilities: CLIENT_SSL = 0x800.
            assert_eq!(greeting[0], 10, "handshake v10");
            let nul = greeting.iter().position(|&b| b == 0).unwrap();
            let caps = nul + 1 + 4 + 8 + 1;
            greeting[caps + 1] &= !0x08;
            if client.write_all(&head).await.is_err() || client.write_all(&greeting).await.is_err()
            {
                return;
            }
        }
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
}

fn routed(mut p: ConnectParams, route: bool) -> ConnectParams {
    p.traffic = route.then(|| Arc::new(Traffic::default()));
    p
}

fn upstream(p: &ConnectParams) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], p.port))
}

async fn only_cell(s: &Arc<dyn Session>, sql: &str, col: usize) -> CellValue {
    let out = s.execute(sql).await.unwrap();
    let rs = out.result.expect("a result set");
    assert_eq!(rs.rows.len(), 1, "{sql}");
    rs.rows[0][col].clone()
}

/// What PostgreSQL's own statistics say about the session's connection.
async fn pg_server_sees_tls(s: &Arc<dyn Session>) -> bool {
    match only_cell(s, "select ssl from pg_stat_ssl where pid = pg_backend_pid()", 0).await {
        CellValue::Bool(b) => b,
        other => panic!("pg_stat_ssl.ssl: {other:?}"),
    }
}

/// What MySQL / MariaDB say about the session's connection (`Ssl_cipher` empty: clear text).
async fn my_server_sees_tls(s: &Arc<dyn Session>) -> bool {
    match only_cell(s, "SHOW SESSION STATUS LIKE 'Ssl_cipher'", 1).await {
        CellValue::Text(c) => !c.is_empty(),
        other => panic!("Ssl_cipher: {other:?}"),
    }
}

fn pg(url: &str, host: &str, mode: SslMode, ca: Option<&str>) -> ConnectParams {
    let mut p = params_from_url(url, DriverKind::Postgres);
    p.host = host.into();
    p.ssl = ssl(mode, ca);
    p
}

fn my(url: &str, index: usize, host: &str, mode: SslMode, ca: Option<&str>) -> ConnectParams {
    let kind = if index == 0 {
        DriverKind::MySql
    } else {
        DriverKind::MariaDb
    };
    let mut p = params_from_url(url, kind);
    p.host = host.into();
    p.ssl = ssl(mode, ca);
    p
}

/// Every mode against a server with TLS: the state matches the handshake, and the server.
#[tokio::test]
async fn pg_reports_what_the_handshake_negotiated() {
    let cases = [
        (SslMode::Disable, "127.0.0.1", None, TlsState::Off),
        (SslMode::Prefer, "127.0.0.1", None, TlsState::Unverified),
        (SslMode::Require, "127.0.0.1", None, TlsState::Unverified),
        // The chain only: the host name is not checked (127.0.0.1 is not in the certificate).
        (SslMode::VerifyCa, "127.0.0.1", Some("ca.pem"), TlsState::VerifiedCa),
        (SslMode::VerifyFull, "localhost", Some("ca.pem"), TlsState::Verified),
    ];
    for url in pg_urls() {
        for (mode, host, ca, want) in cases {
            for route in [false, true] {
                let what = format!("{mode:?}, routed {route}");
                let s = connect_postgres(&routed(pg(&url, host, mode, ca), route))
                    .await
                    .unwrap_or_else(|e| panic!("{what}: {}", e.message));
                assert_eq!(s.tls_state(), want, "{what}");
                assert_eq!(pg_server_sees_tls(&s).await, want != TlsState::Off, "{what}");
                s.close().await.unwrap();
            }
        }
    }
}

/// `Prefer` against a server that refuses TLS goes on in clear text, and says so.
#[tokio::test]
async fn pg_prefer_without_tls_reports_clear_text() {
    for url in pg_urls() {
        for route in [false, true] {
            let mut p = pg(&url, "127.0.0.1", SslMode::Prefer, None);
            p.port = no_tls_proxy(upstream(&p), Refuse::Postgres).await.port();
            let s = connect_postgres(&routed(p, route)).await.unwrap();
            assert_eq!(s.tls_state(), TlsState::Off, "routed {route}");
            assert!(!pg_server_sees_tls(&s).await, "routed {route}");
            s.close().await.unwrap();
        }
    }
}

#[tokio::test]
async fn mysql_reports_what_the_handshake_negotiated() {
    let cases = [
        (SslMode::Disable, "127.0.0.1", None, TlsState::Off),
        (SslMode::Prefer, "127.0.0.1", None, TlsState::Unverified),
        (SslMode::Require, "127.0.0.1", None, TlsState::Unverified),
        (SslMode::VerifyFull, "localhost", Some("ca.pem"), TlsState::Verified),
    ];
    for (i, url) in mysql_urls().into_iter().enumerate() {
        for (mode, host, ca, want) in cases {
            for route in [false, true] {
                let what = format!("server {i}, {mode:?}, routed {route}");
                let s = connect_mysql(&routed(my(&url, i, host, mode, ca), route))
                    .await
                    .unwrap_or_else(|e| panic!("{what}: {}", e.message));
                assert_eq!(s.tls_state(), want, "{what}");
                assert_eq!(my_server_sees_tls(&s).await, want != TlsState::Off, "{what}");
                s.close().await.unwrap();
            }
        }
    }
}

/// `Prefer` against a server that does not offer TLS: the clear-text retry, reported.
#[tokio::test]
async fn mysql_prefer_without_tls_reports_clear_text() {
    for (i, url) in mysql_urls().into_iter().enumerate() {
        for route in [false, true] {
            let what = format!("server {i}, routed {route}");
            let mut p = my(&url, i, "127.0.0.1", SslMode::Prefer, None);
            p.port = no_tls_proxy(upstream(&p), Refuse::MySql).await.port();
            let s = connect_mysql(&routed(p, route))
                .await
                .unwrap_or_else(|e| panic!("{what}: {}", e.message));
            assert_eq!(s.tls_state(), TlsState::Off, "{what}");
            assert!(!my_server_sees_tls(&s).await, "{what}");
            s.close().await.unwrap();
        }
    }
}

// ---- #641: the connections a workspace opens after its first one ----

/// A proxy whose TLS offer can be withdrawn while it runs, and whose relayed connections
/// can be cut: the server "changes" between the first connection and the next ones.
struct Switchable {
    addr: SocketAddr,
    refuse: Arc<AtomicBool>,
    live: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
}

impl Switchable {
    async fn start(upstream: SocketAddr, kind: Refuse) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let refuse = Arc::new(AtomicBool::new(false));
        let live: Arc<Mutex<Vec<tokio::task::AbortHandle>>> = Arc::default();
        let (r, l) = (refuse.clone(), live.clone());
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let refusing = r.load(Ordering::SeqCst);
                let task = tokio::spawn(async move {
                    if refusing {
                        relay_without_tls(client, upstream, kind).await;
                    } else if let Ok(mut server) = TcpStream::connect(upstream).await {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
                l.lock().unwrap().push(task.abort_handle());
            }
        });
        Switchable { addr, refuse, live }
    }

    /// From now on, every new connection is told the server has no TLS.
    fn refuse_tls(&self, on: bool) {
        self.refuse.store(on, Ordering::SeqCst);
    }

    /// Drops every connection relayed so far (a network cut).
    fn cut(&self) {
        for task in self.live.lock().unwrap().drain(..) {
            task.abort();
        }
    }
}

/// A manager with one saved connection to `p` through `proxy` (password in the memory
/// keyring), and the open workspace's id and reported state.
async fn workspace_through(
    p: &ConnectParams,
    proxy: &Switchable,
    dir: &tempfile::TempDir,
) -> (SessionManager, String, TlsState) {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    )
    .with_flags(redis_flags());
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "tls".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: p.kind,
        host: p.host.clone(),
        port: proxy.addr.port(),
        user: p.user.clone(),
        database: p.database.clone(),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: p.ssl.clone(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: (p.kind == DriverKind::Redis).then(RedisSettings::default),
    };
    let saved = mgr
        .save_connection(cfg, p.password.clone(), None)
        .await
        .unwrap();
    let ws = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap_or_else(|e| panic!("open: {}", e.message));
    (mgr, ws.workspace_id, ws.security.tls)
}

/// Cuts the browse connection and waits until its session knows it is gone.
async fn lose_browse(mgr: &SessionManager, id: &str, proxy: &Switchable) {
    let old = mgr.browse(id).await.unwrap();
    proxy.cut();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !old.is_lost() {
        assert!(tokio::time::Instant::now() < deadline, "browse never lost");
        let _ = old.execute("SELECT 1").await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn refusal_kind<T>(r: Result<T, tablemax_lib::error::AppError>) -> ErrorKind {
    match r {
        Ok(_) => panic!("a weaker connection was opened"),
        Err(e) => e.kind,
    }
}

/// Every server of the matrix with `mode`, behind a switchable proxy.
fn servers(mode: SslMode, host: &str, ca: Option<&str>) -> Vec<(String, ConnectParams, Refuse)> {
    let mut all = Vec::new();
    for url in pg_urls() {
        all.push((url.clone(), pg(&url, host, mode, ca), Refuse::Postgres));
    }
    for (i, url) in mysql_urls().into_iter().enumerate() {
        all.push((url.clone(), my(&url, i, host, mode, ca), Refuse::MySql));
    }
    all
}

/// A `Prefer` session that got TLS, whose server stops offering it: the silent rebuild of the
/// browse connection and a new query session are refused (never opened in clear text, so
/// the recorded `unverified` stays true); Reconnect renegotiates and reports `off`, which
/// the server confirms.
#[tokio::test]
async fn prefer_session_never_goes_on_in_clear_text_silently() {
    for (url, p, kind) in servers(SslMode::Prefer, "127.0.0.1", None) {
        let what = format!("{kind:?} {}", url.split('@').next_back().unwrap_or_default());
        let dir = tempfile::tempdir().unwrap();
        let proxy = Switchable::start(upstream(&p), kind).await;
        let (mgr, id, opened) = workspace_through(&p, &proxy, &dir).await;
        assert_eq!(opened, TlsState::Unverified, "{what}");
        // Later connections still work while the server offers TLS.
        mgr.open_sql_session(&id).await.unwrap();

        proxy.refuse_tls(true);
        lose_browse(&mgr, &id, &proxy).await;
        assert_eq!(refusal_kind(mgr.browse(&id).await), ErrorKind::TlsUnavailable, "{what}");
        assert_eq!(
            refusal_kind(mgr.open_sql_session(&id).await),
            ErrorKind::TlsUnavailable,
            "{what}"
        );

        let info = mgr
            .reconnect_workspace(&id)
            .await
            .unwrap_or_else(|e| panic!("{what}: {}", e.message));
        assert_eq!(info.security.tls, TlsState::Off, "{what}");
        let browse = mgr.browse(&id).await.unwrap();
        let tls = match kind {
            Refuse::Postgres => pg_server_sees_tls(&browse).await,
            Refuse::MySql => my_server_sees_tls(&browse).await,
            Refuse::Redis { .. } => unreachable!("Redis is not in servers()"),
        };
        assert!(!tls, "{what}");
        // Now recorded as clear text: later connections may be what they get.
        mgr.open_sql_session(&id).await.unwrap();
        mgr.close_workspace(&id).await.unwrap();
    }
}

/// The other way round: a `Prefer` session recorded in clear text whose server starts
/// offering TLS rebuilds silently (a stronger connection promises nothing false).
#[tokio::test]
async fn prefer_session_recorded_clear_text_may_rebuild_encrypted() {
    for (url, p, kind) in servers(SslMode::Prefer, "127.0.0.1", None) {
        let what = format!("{kind:?} {}", url.split('@').next_back().unwrap_or_default());
        let dir = tempfile::tempdir().unwrap();
        let proxy = Switchable::start(upstream(&p), kind).await;
        proxy.refuse_tls(true);
        let (mgr, id, opened) = workspace_through(&p, &proxy, &dir).await;
        assert_eq!(opened, TlsState::Off, "{what}");
        proxy.refuse_tls(false);
        lose_browse(&mgr, &id, &proxy).await;
        let browse = mgr
            .browse(&id)
            .await
            .unwrap_or_else(|e| panic!("{what}: {}", e.message));
        assert_eq!(browse.tls_state(), TlsState::Unverified, "{what}");
        mgr.open_sql_session(&id).await.unwrap();
        mgr.close_workspace(&id).await.unwrap();
    }
}

/// `verify-full`: a server that stops offering TLS fails the silent rebuild, and Reconnect
/// fails too (the frontend then drops the state): the indicator never stays "verified" on
/// a connection that is not.
#[tokio::test]
async fn verified_session_never_stays_verified_without_tls() {
    for url in pg_urls() {
        let p = pg(&url, "localhost", SslMode::VerifyFull, Some("ca.pem"));
        let dir = tempfile::tempdir().unwrap();
        let proxy = Switchable::start(upstream(&p), Refuse::Postgres).await;
        let (mgr, id, opened) = workspace_through(&p, &proxy, &dir).await;
        assert_eq!(opened, TlsState::Verified, "{url}");
        proxy.refuse_tls(true);
        lose_browse(&mgr, &id, &proxy).await;
        assert_eq!(refusal_kind(mgr.browse(&id).await), ErrorKind::TlsUnavailable);
        assert_eq!(
            refusal_kind(mgr.reconnect_workspace(&id).await),
            ErrorKind::TlsUnavailable
        );
        mgr.close_workspace(&id).await.unwrap();
    }
}

/// A database switch reports the weakest state since the open or the last Reconnect: the
/// query sessions opened before it stay.
#[tokio::test]
async fn database_switch_reports_the_weakest_state_since_the_open() {
    for url in pg_urls() {
        let p = pg(&url, "127.0.0.1", SslMode::Prefer, None);
        let db = p.database.clone().expect("test database");
        let dir = tempfile::tempdir().unwrap();
        let proxy = Switchable::start(upstream(&p), Refuse::Postgres).await;
        let (mgr, id, opened) = workspace_through(&p, &proxy, &dir).await;
        assert_eq!(opened, TlsState::Unverified);
        proxy.refuse_tls(true);
        let switched = mgr.switch_database(&id, &db).await.unwrap();
        assert_eq!(switched.security.tls, TlsState::Off, "{url}");
        // TLS is back, but a clear-text connection was opened since the open.
        proxy.refuse_tls(false);
        mgr.open_sql_session(&id).await.unwrap();
        let again = mgr.switch_database(&id, &db).await.unwrap();
        assert_eq!(again.security.tls, TlsState::Off, "{url}");
        let info = mgr.reconnect_workspace(&id).await.unwrap();
        assert_eq!(info.security.tls, TlsState::Unverified, "{url}");
        mgr.close_workspace(&id).await.unwrap();
    }
}

/// #641: the pin alone (no backstop): the mode a later connection of an encrypted `Prefer`
/// session is opened under never falls back to clear text against a server without TLS.
#[tokio::test]
async fn pinned_mode_alone_never_falls_back_to_clear_text() {
    let pinned = SslMode::Prefer.pinned(TlsState::Unverified);
    for url in pg_urls() {
        for route in [false, true] {
            let mut p = pg(&url, "127.0.0.1", pinned, None);
            p.port = no_tls_proxy(upstream(&p), Refuse::Postgres).await.port();
            let refused = connect_postgres(&routed(p, route)).await.err().unwrap();
            assert_eq!(refused.kind, ErrorKind::TlsUnavailable, "routed {route}");
        }
    }
    for (i, url) in mysql_urls().into_iter().enumerate() {
        for route in [false, true] {
            let mut p = my(&url, i, "127.0.0.1", pinned, None);
            p.port = no_tls_proxy(upstream(&p), Refuse::MySql).await.port();
            let refused = connect_mysql(&routed(p, route)).await.err().unwrap();
            assert_eq!(refused.kind, ErrorKind::TlsUnavailable, "server {i}, routed {route}");
        }
    }
}

// ---- #664: the cancel connection of a session ----

/// The SSLRequest: length 8, code 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];
/// The CancelRequest code, 80877102.
const CANCEL_REQUEST_CODE: [u8; 4] = [0x04, 0xd2, 0x16, 0x2e];

/// A proxy that relays every connection as is until [`CancelStripper::strip`] is on; from
/// then on it answers "N" to the SSL request of each new connection, keeps whatever the
/// client then sends in clear text (the cancel request: the backend's pid and its secret
/// key) and never relays it to the server.
struct CancelStripper {
    addr: SocketAddr,
    strip: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<u8>>>,
    /// Stripped connections whose handler has finished reading.
    finished: Arc<AtomicUsize>,
}

impl CancelStripper {
    async fn start(upstream: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let strip = Arc::new(AtomicBool::new(false));
        let seen: Arc<Mutex<Vec<u8>>> = Arc::default();
        let finished: Arc<AtomicUsize> = Arc::default();
        let (st, se, fin) = (strip.clone(), seen.clone(), finished.clone());
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let stripping = st.load(Ordering::SeqCst);
                let seen = se.clone();
                let finished = fin.clone();
                tokio::spawn(async move {
                    if !stripping {
                        if let Ok(mut server) = TcpStream::connect(upstream).await {
                            let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                        }
                        return;
                    }
                    // Every byte the client sends in clear is recorded, the SSL request
                    // included; nothing is asserted in this detached task (a panic here
                    // would be swallowed): the test body asserts on `seen`.
                    let _ = tokio::time::timeout(Duration::from_secs(5), async {
                        let mut got = 0usize;
                        let mut answered = false;
                        let mut chunk = [0u8; 256];
                        loop {
                            match client.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    seen.lock().unwrap().extend_from_slice(&chunk[..n]);
                                    got += n;
                                }
                            }
                            if got >= 8 && !answered {
                                answered = true;
                                if client.write_all(b"N").await.is_err() {
                                    break;
                                }
                            }
                        }
                    })
                    .await;
                    finished.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        CancelStripper {
            addr,
            strip,
            seen,
            finished,
        }
    }
}

/// Runs `sql` on `s`, sends ONE cancel while it runs, and returns the cancel's result and
/// the statement's.
async fn cancel_once(
    s: &Arc<dyn Session>,
    sql: &'static str,
) -> (
    tablemax_lib::error::AppResult<()>,
    tablemax_lib::error::AppResult<()>,
) {
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.execute(sql).await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let cancelled = s.canceller().cancel().await;
    let ran = tokio::time::timeout(Duration::from_secs(20), task)
        .await
        .expect("the statement never returned")
        .unwrap();
    (cancelled, ran)
}

/// The issue: a `Prefer` session that negotiated TLS sends its cancel requests over TLS
/// only. An attacker who strips TLS from the cancel connection reads nothing (only the SSL
/// request goes out), the cancel fails with an error, and the statement runs to its end.
#[tokio::test]
async fn pg_cancel_of_an_encrypted_prefer_session_never_goes_out_in_clear_text() {
    for url in pg_urls() {
        for route in [false, true] {
            let what = format!("{url}, routed {route}");
            let mut p = pg(&url, "127.0.0.1", SslMode::Prefer, None);
            let proxy = CancelStripper::start(upstream(&p)).await;
            p.port = proxy.addr.port();
            let s = connect_postgres(&routed(p, route)).await.unwrap();
            assert_eq!(s.tls_state(), TlsState::Unverified, "{what}");
            proxy.strip.store(true, Ordering::SeqCst);
            let (cancelled, ran) = cancel_once(&s, "select pg_sleep(2)").await;
            let refused = cancelled.expect_err("a cancel went out without TLS");
            assert_eq!(refused.kind, ErrorKind::Connection, "{what}: {}", refused.message);
            assert!(refused.message.contains("TLS"), "{what}: {}", refused.message);
            ran.unwrap_or_else(|e| panic!("{what}: the statement did not run to its end: {e:?}"));
            // The proxy's task has read to the end of the cancel connection (bounded wait),
            // so the assertions below cannot pass on a race.
            let mut waited = 0;
            while proxy.finished.load(Ordering::SeqCst) < 1 {
                assert!(waited < 100, "{what}: the proxy never finished reading");
                tokio::time::sleep(Duration::from_millis(100)).await;
                waited += 1;
            }
            let seen = proxy.seen.lock().unwrap().clone();
            assert_eq!(
                seen, SSL_REQUEST,
                "{what}: only the SSLRequest may go out in clear text"
            );
            assert!(
                !seen.windows(4).any(|w| w == CANCEL_REQUEST_CODE),
                "{what}: the CancelRequest code went out in clear text"
            );
            s.close().await.unwrap();
        }
    }
}

/// Cancel still works against an honest server whatever the mode, and a `Prefer` session
/// that fell back to clear text (reported `off`) keeps a clear-text cancel.
#[tokio::test]
async fn pg_cancel_works_on_honest_servers_in_every_mode() {
    let cases = [
        (SslMode::Disable, "127.0.0.1", None),
        (SslMode::Prefer, "127.0.0.1", None),
        (SslMode::Require, "127.0.0.1", None),
        (SslMode::VerifyCa, "127.0.0.1", Some("ca.pem")),
        (SslMode::VerifyFull, "localhost", Some("ca.pem")),
    ];
    for url in pg_urls() {
        for (mode, host, ca) in cases {
            for route in [false, true] {
                let what = format!("{mode:?}, routed {route}");
                let s = connect_postgres(&routed(pg(&url, host, mode, ca), route))
                    .await
                    .unwrap();
                let (cancelled, ran) = cancel_once(&s, "select pg_sleep(30)").await;
                cancelled.unwrap_or_else(|e| panic!("{what}: {}", e.message));
                assert_eq!(ran.unwrap_err().kind, ErrorKind::Cancelled, "{what}");
                s.close().await.unwrap();
            }
        }
        for route in [false, true] {
            let mut p = pg(&url, "127.0.0.1", SslMode::Prefer, None);
            p.port = no_tls_proxy(upstream(&p), Refuse::Postgres).await.port();
            let s = connect_postgres(&routed(p, route)).await.unwrap();
            assert_eq!(s.tls_state(), TlsState::Off, "routed {route}");
            let (cancelled, ran) = cancel_once(&s, "select pg_sleep(30)").await;
            cancelled.unwrap_or_else(|e| panic!("clear text, routed {route}: {}", e.message));
            assert_eq!(ran.unwrap_err().kind, ErrorKind::Cancelled, "routed {route}");
            s.close().await.unwrap();
        }
    }
}

/// MySQL / MariaDB: the `KILL QUERY` connection of a `Prefer` session that got TLS reuses
/// the options that worked (with TLS): a server that stops offering TLS refuses the KILL
/// (`TlsUnavailable`) instead of receiving the password in clear text.
#[tokio::test]
async fn mysql_kill_of_an_encrypted_prefer_session_refuses_clear_text() {
    for (i, url) in mysql_urls().into_iter().enumerate() {
        for route in [false, true] {
            let what = format!("server {i}, routed {route}");
            let p = my(&url, i, "127.0.0.1", SslMode::Prefer, None);
            let proxy = Switchable::start(upstream(&p), Refuse::MySql).await;
            let mut through = p.clone();
            through.port = proxy.addr.port();
            let s = connect_mysql(&routed(through, route)).await.unwrap();
            assert_eq!(s.tls_state(), TlsState::Unverified, "{what}");
            proxy.refuse_tls(true);
            let (cancelled, ran) = cancel_once(&s, "select sleep(2)").await;
            let refused = cancelled.expect_err("a KILL went out without TLS");
            assert_eq!(refused.kind, ErrorKind::TlsUnavailable, "{what}: {}", refused.message);
            ran.unwrap_or_else(|e| panic!("{what}: {e:?}"));
            s.close().await.unwrap();
        }
    }
}

// ---- #709: Redis ----

/// The experimental engine on, as in a build with `TABLEMAX_EXPERIMENTAL=redis`.
fn redis_flags() -> AppFlags {
    AppFlags {
        redis: true,
        ..AppFlags::default()
    }
}

fn redis(mode: SslMode, host: &str, ca: Option<&str>) -> ConnectParams {
    let url = if mode == SslMode::Disable {
        redis_urls().remove(0)
    } else {
        redis_tls_url()
    };
    let mut p = redis_params(&url);
    p.host = host.into();
    p.ssl = ssl(mode, ca);
    p
}

/// Every mode Redis takes, directly and through a route of ours: the state is the stream's.
#[tokio::test]
async fn redis_reports_what_the_handshake_negotiated() {
    let cases = [
        (SslMode::Disable, "127.0.0.1", None, TlsState::Off),
        (SslMode::Require, "127.0.0.1", None, TlsState::Unverified),
        // The chain only: 127.0.0.1 is not in the certificate.
        (SslMode::VerifyCa, "127.0.0.1", Some("ca.pem"), TlsState::VerifiedCa),
        (SslMode::VerifyFull, "localhost", Some("ca.pem"), TlsState::Verified),
    ];
    for (mode, host, ca, want) in cases {
        for route in [false, true] {
            let what = format!("{mode:?}, routed {route}");
            let s = driver::connect_with(&routed(redis(mode, host, ca), route), redis_flags())
                .await
                .unwrap_or_else(|e| panic!("{what}: {}", e.message));
            assert_eq!(s.base().tls_state(), want, "{what}");
            s.base().close().await.unwrap();
        }
    }
}

/// A Redis workspace opened over TLS reports it (so #641 pins it), and a rebuild of its
/// browse connection against a server that no longer speaks TLS (the plain port behind the
/// same address) is refused, as is Reconnect: never a clear-text connection under a
/// workspace that shows an encrypted one.
#[tokio::test]
async fn redis_tls_workspace_never_rebuilds_in_clear_text() {
    let plain = redis_params(&redis_urls().remove(0)).port;
    let cases = [
        (SslMode::Require, "127.0.0.1", None, TlsState::Unverified),
        (SslMode::VerifyFull, "localhost", Some("ca.pem"), TlsState::Verified),
    ];
    for (mode, host, ca, want) in cases {
        let what = format!("{mode:?}");
        let p = redis(mode, host, ca);
        let dir = tempfile::tempdir().unwrap();
        let proxy = Switchable::start(upstream(&p), Refuse::Redis { plain }).await;
        let (mgr, id, opened) = workspace_through(&p, &proxy, &dir).await;
        assert_eq!(opened, want, "{what}");

        proxy.refuse_tls(true);
        let old = mgr.browse_any(&id).await.unwrap();
        proxy.cut();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !old.base().is_lost() {
            assert!(tokio::time::Instant::now() < deadline, "{what}: browse never lost");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rebuilt = tokio::time::timeout(Duration::from_secs(30), mgr.browse_any(&id))
            .await
            .expect("the rebuild never ended");
        assert!(rebuilt.is_err(), "{what}: a clear-text browse connection was opened");
        let again = tokio::time::timeout(Duration::from_secs(30), mgr.reconnect_workspace(&id))
            .await
            .expect("the reconnect never ended");
        assert!(again.is_err(), "{what}: Reconnect went on in clear text");
        mgr.close_workspace(&id).await.unwrap();
    }
}
