//! What a connection says when the server's TLS cannot be used (#588), against throwaway
//! servers: a self-signed certificate with CA:TRUE (as Railway's PostgreSQL presents), a
//! handshake signed with another key than the certificate's (an interception), and a server
//! that offers no TLS at all. Each case directly and through a relay route (the
//! code path of an SSH tunnel: the driver gets a stream of ours, or a one-shot relay).
//! No database needed; the certificate is generated with `openssl` into a temporary
//! directory and never kept.

#[path = "common/fake_mysql.rs"]
mod fake_mysql;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;

use fake_mysql::{CLIENT_SSL, FakeServer, frame, greeting_with};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::tls::{
    CERT_UNTRUSTED, SslConfig, SslMode, TLS_SIGNATURE_INVALID, TLS_UNAVAILABLE,
    install_crypto_provider,
};
use tablemax_lib::driver::{ConnectParams, DriverKind};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::traffic::Traffic;

/// A self-signed certificate with CA:TRUE for 127.0.0.1, and its key (PEM files in `dir`).
fn self_signed_ca(dir: &Path) -> (PathBuf, PathBuf) {
    let (cert, key) = (dir.join("self-signed.pem"), dir.join("self-signed.key"));
    let status = std::process::Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
        .args(["ec_paramgen_curve:prime256v1", "-nodes", "-days", "30"])
        .args(["-subj", "/CN=db.example.test"])
        .args(["-addext", "subjectAltName=IP:127.0.0.1,DNS:db.example.test"])
        .args(["-addext", "basicConstraints=critical,CA:TRUE"])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stderr(std::process::Stdio::null())
        .status()
        .expect("openssl is needed to generate the test certificate");
    assert!(status.success(), "openssl req failed");
    (cert, key)
}

/// A P-256 key that belongs to no certificate (PEM file in `dir`).
fn stray_key(dir: &Path) -> PathBuf {
    let key = dir.join("stray.key");
    let status = std::process::Command::new("openssl")
        .args(["genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:prime256v1"])
        .arg("-out")
        .arg(&key)
        .stderr(std::process::Stdio::null())
        .status()
        .expect("openssl is needed to generate the test key");
    assert!(status.success(), "openssl genpkey failed");
    key
}

fn chain(cert: &Path) -> Vec<CertificateDer<'static>> {
    CertificateDer::pem_file_iter(cert)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
}

fn server_config(cert: &Path, key: &Path) -> Arc<rustls::ServerConfig> {
    let key = PrivateKeyDer::from_pem_file(key).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(chain(cert), key)
        .unwrap();
    Arc::new(config)
}

/// Always the same certificate and signing key, matched or not (`with_single_cert` would
/// refuse a key that is not the certificate's).
#[derive(Debug)]
struct Fixed(Arc<rustls::sign::CertifiedKey>);

impl rustls::server::ResolvesServerCert for Fixed {
    fn resolve(
        &self,
        _hello: rustls::server::ClientHello<'_>,
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }
}

/// A server that presents `cert` and signs the handshake with `key`, another key: what an
/// interception without the server's key looks like.
fn forged_config(cert: &Path, key: &Path) -> Arc<rustls::ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let signer = provider
        .key_provider
        .load_private_key(PrivateKeyDer::from_pem_file(key).unwrap())
        .unwrap();
    let forged = rustls::sign::CertifiedKey::new(chain(cert), signer);
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(Fixed(Arc::new(forged))));
    Arc::new(config)
}

#[derive(Clone, Copy)]
enum Engine {
    Postgres,
    MySql,
}

/// What the throwaway server does once the client asked for TLS.
#[derive(Clone)]
enum Tls {
    /// Offers no TLS: answers "N" (PostgreSQL), or greets without `CLIENT_SSL` (MySQL).
    Refused,
    /// Runs the handshake with this configuration (and nothing after it).
    Offered(Arc<rustls::ServerConfig>),
}

/// A server that accepts ONE connection, speaks its engine up to the TLS handshake, runs
/// it (or refuses TLS) and closes.
struct Throwaway {
    addr: SocketAddr,
    thread: JoinHandle<()>,
}

impl Throwaway {
    fn start(engine: Engine, tls: Tls) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(std::time::Duration::from_secs(10)))
                .unwrap();
            let offered = match &tls {
                Tls::Offered(config) => Some(config.clone()),
                Tls::Refused => None,
            };
            match engine {
                Engine::Postgres => {
                    let mut request = [0u8; 8]; // SSLRequest
                    if sock.read_exact(&mut request).is_err() {
                        return;
                    }
                    let answer = if offered.is_some() { b"S" } else { b"N" };
                    let _ = sock.write_all(answer);
                }
                Engine::MySql => {
                    let caps = if offered.is_some() { CLIENT_SSL } else { 0 };
                    let _ = sock.write_all(&frame(0, &greeting_with(caps)));
                    if offered.is_some() && read_packet(&mut sock).is_none() {
                        return; // the client gave up before its SSL request
                    }
                }
            }
            if let Some(config) = offered {
                let mut conn = rustls::ServerConnection::new(config).unwrap();
                // Ends when the client refuses the certificate (its alert) or closes.
                while conn.is_handshaking() {
                    if conn.complete_io(&mut sock).is_err() {
                        break;
                    }
                }
            } else {
                // Wait for the client to close (it must not go on in clear text).
                let _ = sock.read(&mut [0u8; 64]);
            }
        });
        Throwaway { addr, thread }
    }

    fn finish(self) {
        self.thread.join().expect("the throwaway server panicked");
    }
}

/// One MySQL packet (the client's SSL request), or `None` at EOF.
fn read_packet(sock: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = [0u8; 4];
    sock.read_exact(&mut head).ok()?;
    let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
    let mut payload = vec![0u8; len];
    sock.read_exact(&mut payload).ok()?;
    Some(payload)
}

fn params(engine: Engine, addr: SocketAddr, ssl: SslConfig, routed: bool) -> ConnectParams {
    install_crypto_provider();
    ConnectParams {
        kind: match engine {
            Engine::Postgres => DriverKind::Postgres,
            Engine::MySql => DriverKind::MySql,
        },
        host: "127.0.0.1".into(),
        port: addr.port(),
        user: "someone".into(),
        password: Some("tablemax".into()),
        database: None,
        sqlite_path: None,
        ssl,
        tunnel: None,
        mongo: None,
        // A route of ours (byte counting): the stream / relay an SSH tunnel also takes.
        traffic: routed.then(|| Arc::new(Traffic::default())),
    }
}

fn ssl(mode: SslMode, ca_file: Option<&Path>) -> SslConfig {
    SslConfig {
        mode,
        ca_file: ca_file.map(|p| p.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

async fn connect(engine: Engine, p: &ConnectParams) -> Result<(), AppError> {
    match engine {
        Engine::Postgres => connect_postgres(p).await.map(|_| ()),
        Engine::MySql => connect_mysql(p).await.map(|_| ()),
    }
}

const ENGINES: [(Engine, &str); 2] = [(Engine::Postgres, "PostgreSQL"), (Engine::MySql, "MySQL")];

#[tokio::test]
async fn self_signed_ca_certificate_is_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = self_signed_ca(dir.path());
    let config = server_config(&cert, &key);
    for (engine, name) in ENGINES {
        for routed in [false, true] {
            let server = Throwaway::start(engine, Tls::Offered(config.clone()));
            let p = params(engine, server.addr, ssl(SslMode::VerifyFull, None), routed);
            let e = connect(engine, &p).await.expect_err("must be refused");
            let what = format!("{name}, routed {routed}: {}", e.message);
            assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{what}");
            assert_eq!(e.message, CERT_UNTRUSTED, "{what}");
            assert!(!e.message.contains("CaUsedAsEndEntity"), "{what}");
            server.finish();
        }
    }
}

/// webpki never takes a CA certificate as the server's own: given as the CA file, the
/// self-signed CA:TRUE certificate is still refused (only Require gets through).
#[tokio::test]
async fn self_signed_ca_certificate_given_as_ca_file_is_still_untrusted() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = self_signed_ca(dir.path());
    let config = server_config(&cert, &key);
    for (engine, name) in ENGINES {
        let server = Throwaway::start(engine, Tls::Offered(config.clone()));
        let p = params(
            engine,
            server.addr,
            ssl(SslMode::VerifyFull, Some(&cert)),
            false,
        );
        let e = connect(engine, &p).await.expect_err("must be refused");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{name}: {}", e.message);
        assert_eq!(e.message, CERT_UNTRUSTED, "{name}");
        server.finish();
    }
}

/// Require does not check the certificate: the handshake passes, and the connection then
/// fails on what the throwaway server does not do (it closes after the handshake).
#[tokio::test]
async fn require_accepts_the_self_signed_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, key) = self_signed_ca(dir.path());
    let config = server_config(&cert, &key);
    for (engine, name) in ENGINES {
        let server = Throwaway::start(engine, Tls::Offered(config.clone()));
        let p = params(engine, server.addr, ssl(SslMode::Require, None), false);
        let e = connect(engine, &p).await.expect_err("the server closes");
        assert_eq!(e.kind, ErrorKind::Connection, "{name}: {}", e.message);
        server.finish();
    }
}

/// A handshake signed with another key than the certificate's is refused in every mode,
/// Require included, as a `Connection` error: never the question that offers a lower mode.
#[tokio::test]
async fn a_forged_handshake_signature_is_never_offered_a_lower_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (cert, _key) = self_signed_ca(dir.path());
    let config = forged_config(&cert, &stray_key(dir.path()));
    for (engine, name) in ENGINES {
        for routed in [false, true] {
            let server = Throwaway::start(engine, Tls::Offered(config.clone()));
            let p = params(engine, server.addr, ssl(SslMode::Require, None), routed);
            let e = connect(engine, &p).await.expect_err("must be refused");
            let what = format!("{name}, routed {routed}: {}", e.message);
            assert_eq!(e.kind, ErrorKind::Connection, "{what}");
            assert_eq!(e.message, TLS_SIGNATURE_INVALID, "{what}");
            server.finish();
        }
    }
}

#[tokio::test]
async fn a_server_without_tls_is_said_plainly() {
    for (engine, name) in ENGINES {
        for mode in [SslMode::Require, SslMode::VerifyFull] {
            for routed in [false, true] {
                let what = format!("{name} {mode:?}, routed {routed}");
                let (port, refusal) = match engine {
                    Engine::Postgres => {
                        let server = Throwaway::start(engine, Tls::Refused);
                        (server.addr.port(), Some(server))
                    }
                    // The fake of #520 greets without CLIENT_SSL.
                    Engine::MySql => {
                        let fake = FakeServer::start(Vec::new()).await;
                        let port = fake.addr.port();
                        tokio::spawn(fake.finish());
                        (port, None)
                    }
                };
                let addr = SocketAddr::from(([127, 0, 0, 1], port));
                let p = params(engine, addr, ssl(mode, None), routed);
                let e = connect(engine, &p).await.expect_err("must be refused");
                assert_eq!(e.kind, ErrorKind::TlsUnavailable, "{what}: {}", e.message);
                assert_eq!(e.message, TLS_UNAVAILABLE, "{what}");
                if let Some(server) = refusal {
                    server.finish();
                }
            }
        }
    }
}

/// Prefer still falls back to clear text on a server without TLS: no refusal to show.
#[tokio::test]
async fn prefer_is_not_refused_by_a_server_without_tls() {
    let server = Throwaway::start(Engine::Postgres, Tls::Refused);
    let p = params(Engine::Postgres, server.addr, ssl(SslMode::Prefer, None), false);
    let e = connect(Engine::Postgres, &p).await.expect_err("the server closes");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    server.finish();
}
