//! What an open session reports about its own transport (#612), against the test servers:
//! TLS with a verified certificate, TLS without verification, clear text, and `Prefer`
//! against a server with TLS and against one without. The test servers all offer TLS, so
//! "without" is a small proxy in front of them that refuses it (PostgreSQL: answers "N" to
//! the SSL request; MySQL / MariaDB: clears `CLIENT_SSL` in the greeting) and then relays
//! the rest as is. Each state is checked against what the server itself sees
//! (`pg_stat_ssl`, `Ssl_cipher`), directly and through a route of ours (the code path of
//! an SSH tunnel).

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use common::{mysql_urls, params_from_url, pg_urls, ssl};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::tls::{SslMode, TlsState};
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
use tablemax_lib::traffic::Traffic;
use tablemax_lib::value::CellValue;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone, Copy)]
enum Refuse {
    Postgres,
    MySql,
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
    let Ok(mut server) = TcpStream::connect(upstream).await else {
        return;
    };
    match refuse {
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
