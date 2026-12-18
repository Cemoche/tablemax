//! SSH tunnel integration tests against the test sshd (`TABLEMAX_TEST_SSH`), which
//! reaches the databases as `pg16:5432`, `mysql8:3306` and `mariadb11:3306`.
//! Every test uses its own app `known_hosts` in a tempdir and no system file.
//!
//! The tests at the end are those of #151: the tunnel is not a forwarder on a local
//! port, and what does listen (a MySQL connection's relay, MongoDB's SOCKS end) serves
//! this process only. "Another program" in them is another process: this test binary
//! started again on `foreign_child`.
mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls, ssh_addr, ssh_file, ssl};
use russh::keys::{Algorithm, PrivateKey};
use tablemax_lib::driver::tls::{CERT_WRONG_HOST, SslConfig, SslMode, TlsState};
use tablemax_lib::driver::{self, ConnectParams, DriverKind, Session};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::relay::{OneShot, Route};
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::ssh::tunnel::{
    HANDSHAKE_TIMEOUT, HostKeyPolicy, SshAuthMaterial, SshTarget, SshTunnel, open_tunnel,
};
use tablemax_lib::traffic::Totals;
use tablemax_lib::value::CellValue;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// `driver::connect` for the SQL engines these tests reach.
async fn connect_sql(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Ok(driver::connect(p).await?.sql()?.clone())
}

const SSH_USER: &str = "tunnel";
const SSH_PASSWORD: &str = "tunnel-pass";

fn target(auth: SshAuthMaterial) -> SshTarget {
    let (host, port) = ssh_addr();
    SshTarget {
        host,
        port,
        user: SSH_USER.into(),
        auth,
        host_keys: Default::default(),
    }
}

fn password() -> SshAuthMaterial {
    SshAuthMaterial::Password(SSH_PASSWORD.into())
}

fn key(name: &str, passphrase: Option<&str>) -> SshAuthMaterial {
    SshAuthMaterial::Key {
        path: ssh_file(name),
        passphrase: passphrase.map(String::from),
    }
}

fn app_known_hosts(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join("app").join("known_hosts")
}

fn policy(dir: &TempDir, accept: Option<String>) -> HostKeyPolicy {
    HostKeyPolicy {
        known_hosts: KnownHosts {
            system: None,
            app: app_known_hosts(dir),
        },
        accept_fingerprint: accept,
    }
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// The fingerprint the test sshd presents (asked with an empty known_hosts).
async fn server_fingerprint() -> String {
    let dir = tempfile::tempdir().unwrap();
    let e = open_tunnel(&target(password()), "pg16", 5432, &policy(&dir, None))
        .await
        .err()
        .expect("an unknown host must not connect");
    assert_eq!(e.kind, ErrorKind::HostKeyUnknown, "{}", e.message);
    e.message
}

/// Opens a tunnel with a fresh app known_hosts, confirming the host key like the UI:
/// first attempt without `accept_fingerprint`, second with the fingerprint it reported.
async fn open_trusted(
    auth: SshAuthMaterial,
    remote_host: &str,
    remote_port: u16,
) -> (TempDir, AppResult<Arc<SshTunnel>>) {
    let dir = tempfile::tempdir().unwrap();
    let t = target(auth);
    let res = match open_tunnel(&t, remote_host, remote_port, &policy(&dir, None)).await {
        Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
            open_tunnel(&t, remote_host, remote_port, &policy(&dir, Some(e.message))).await
        }
        other => other,
    };
    (dir, res)
}

/// PostgreSQL params for `host:5432` as seen from sshd, through the tunnel (`host` is
/// the TLS name; the tunnel leads where it was opened for).
fn pg_via(tunnel: &Arc<SshTunnel>, host: &str, ssl: SslConfig) -> ConnectParams {
    let mut p = params_from_url(&pg_urls()[0], DriverKind::Postgres);
    p.host = host.into();
    p.port = 5432;
    p.ssl = ssl;
    p.tunnel = Some(tunnel.clone());
    p
}

/// (url, kind, host as seen from sshd) for MySQL 8 then MariaDB 11.
fn mysql_targets() -> Vec<(String, DriverKind, &'static str)> {
    let urls = mysql_urls();
    vec![
        (urls[0].clone(), DriverKind::MySql, "mysql8"),
        (urls[1].clone(), DriverKind::MariaDb, "mariadb11"),
    ]
}

fn mysql_via(tunnel: &Arc<SshTunnel>, url: &str, kind: DriverKind, host: &str) -> ConnectParams {
    let mut p = params_from_url(url, kind);
    p.host = host.into();
    p.port = 3306;
    p.ssl = ssl(SslMode::Disable, None);
    p.tunnel = Some(tunnel.clone());
    p
}

async fn assert_select_one(s: &Arc<dyn Session>) {
    let out = s.execute("select 1").await.unwrap();
    let rs = out.result.expect("select returns rows");
    assert_eq!(rs.rows, vec![vec![CellValue::Int(1)]]);
}

async fn assert_pg_reachable(tunnel: &Arc<SshTunnel>) {
    let s = connect_sql(&pg_via(tunnel, "pg16", ssl(SslMode::Disable, None)))
        .await
        .unwrap();
    assert_select_one(&s).await;
    s.close().await.unwrap();
}

/// Runs `sql` (a 30 s sleep) and cancels it: must end as `Cancelled` within 4 s, and
/// the session must stay usable.
async fn assert_sleep_is_cancelled(s: &Arc<dyn Session>, sql: &'static str) {
    let canceller = s.canceller();
    let start = Instant::now();
    let s2 = s.clone();
    let task = tokio::spawn(async move { s2.execute(sql).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let res = tokio::time::timeout(Duration::from_secs(3), async {
        let mut task = task;
        loop {
            canceller.cancel().await.unwrap();
            tokio::select! {
                r = &mut task => break r.unwrap(),
                _ = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        }
    })
    .await
    .expect("cancel timed out");
    assert_eq!(res.err().unwrap().kind, ErrorKind::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_select_one(s).await;
}

#[tokio::test]
async fn unknown_host_key_requires_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let t = target(password());
    let e = open_tunnel(&t, "pg16", 5432, &policy(&dir, None))
        .await
        .err()
        .expect("an unknown host must not connect");
    assert_eq!(e.kind, ErrorKind::HostKeyUnknown, "{}", e.message);
    assert!(e.message.starts_with("SHA256:"), "{}", e.message);
    // The prompt names the server the key is checked and stored for.
    let (host, port) = ssh_addr();
    assert_eq!(e.host.as_deref(), Some(format!("{host}:{port}").as_str()));
    assert_eq!(read(&app_known_hosts(&dir)), None, "nothing is trusted yet");

    // A fingerprint that does not match the presented key trusts nothing.
    let wrong = open_tunnel(&t, "pg16", 5432, &policy(&dir, Some("SHA256:bogus".into())))
        .await
        .err()
        .unwrap();
    assert_eq!(wrong.kind, ErrorKind::HostKeyUnknown);
    assert_eq!(read(&app_known_hosts(&dir)), None);

    let tunnel = open_tunnel(&t, "pg16", 5432, &policy(&dir, Some(e.message.clone())))
        .await
        .unwrap();
    let kh = read(&app_known_hosts(&dir)).expect("key written to the app known_hosts");
    assert!(kh.contains(&format!("[{host}]:{port}")), "{kh}");
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;

    // Now known: no confirmation needed.
    let again = open_tunnel(&t, "pg16", 5432, &policy(&dir, None))
        .await
        .unwrap();
    again.close().await;
}

#[tokio::test]
async fn tunnel_refuses_changed_host_key() {
    let real = server_fingerprint().await;
    let dir = tempfile::tempdir().unwrap();
    let p = policy(&dir, Some(real.clone()));
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let (host, port) = ssh_addr();
    p.known_hosts
        .trust(&host, port, other.public_key())
        .unwrap();
    let before = read(&app_known_hosts(&dir)).unwrap();

    // Refused even though the presented fingerprint is "accepted".
    let e = open_tunnel(&target(password()), "pg16", 5432, &p)
        .await
        .err()
        .expect("a changed host key must block the connection");
    assert_eq!(e.kind, ErrorKind::HostKeyChanged, "{}", e.message);
    assert_eq!(e.message, real);
    assert_eq!(e.host.as_deref(), Some(format!("{host}:{port}").as_str()));
    assert_eq!(read(&app_known_hosts(&dir)).unwrap(), before);
}

/// `[host]:port <type> <base64>` of the test sshd's host key `name` (test-secrets.sh).
fn sshd_host_key_line(name: &str) -> String {
    let (host, port) = ssh_addr();
    let public = std::fs::read_to_string(ssh_file(&format!("host/{name}.pub"))).unwrap();
    let mut parts = public.split_whitespace();
    let (kind, b64) = (parts.next().unwrap(), parts.next().unwrap());
    format!("[{host}]:{port} {kind} {b64}\n")
}

#[tokio::test]
async fn recorded_ecdsa_host_key_is_asked_for_and_known() {
    // The sshd also has an Ed25519 key, which it presents by default.
    let dir = tempfile::tempdir().unwrap();
    let path = app_known_hosts(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let line = sshd_host_key_line("ssh_host_ecdsa_key");
    assert!(line.contains("ecdsa-sha2-nistp256"), "{line}");
    std::fs::write(&path, &line).unwrap();
    let tunnel = open_tunnel(&target(password()), "pg16", 5432, &policy(&dir, None))
        .await
        .expect("the recorded ECDSA key must be negotiated and recognised");
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
    assert_eq!(read(&path).unwrap(), line, "nothing new trusted");
}

#[tokio::test]
async fn recorded_key_of_another_algorithm_blocks() {
    let real = server_fingerprint().await;
    let dir = tempfile::tempdir().unwrap();
    let path = app_known_hosts(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // An RSA key on record: the sshd has none, so it presents another type of key.
    let (host, port) = ssh_addr();
    let rsa = std::fs::read_to_string(ssh_file("id_rsa_pem.pub")).unwrap();
    let rsa = rsa.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let recorded = format!("[{host}]:{port} {rsa}\n");
    std::fs::write(&path, &recorded).unwrap();
    for accept in [None, Some(real.clone())] {
        let e = open_tunnel(&target(password()), "pg16", 5432, &policy(&dir, accept))
            .await
            .err()
            .expect("a key of another type than the recorded one must block");
        assert_eq!(e.kind, ErrorKind::HostKeyChanged, "{}", e.message);
        assert_eq!(e.message, real);
        assert_eq!(read(&path).unwrap(), recorded, "known_hosts untouched");
    }
}

#[tokio::test]
async fn unverifiable_known_hosts_blocks_without_trusting() {
    let real = server_fingerprint().await;
    let dir = tempfile::tempdir().unwrap();
    let path = app_known_hosts(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // Recorded under the test sshd's own address ("[host]:port", non-22 port).
    let (host, port) = ssh_addr();
    let garbage = format!("[{host}]:{port} ssh-ed25519 !!!notbase64!!!\n");
    std::fs::write(&path, &garbage).unwrap();

    for accept in [None, Some(real)] {
        let e = open_tunnel(&target(password()), "pg16", 5432, &policy(&dir, accept))
            .await
            .err()
            .expect("an unreadable known_hosts entry must block the connection");
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(
            e.message.starts_with("cannot verify the SSH host key: "),
            "{}",
            e.message
        );
        assert_eq!(read(&path).unwrap(), garbage);
    }
}

/// `|1|salt|hash` naming `name`, as `ssh-keygen -H` writes it.
fn hashed_name(name: &str) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let salt = [42u8; 20];
    let mac = <Hmac<sha1::Sha1> as KeyInit>::new_from_slice(&salt)
        .unwrap()
        .chain_update(name)
        .finalize()
        .into_bytes();
    let b64 = data_encoding::BASE64;
    format!("|1|{}|{}", b64.encode(&salt), b64.encode(&mac))
}

/// A key recorded under another letter case, a wildcard or a hashed name is the server's
/// record, as for OpenSSH (#548): another key there refuses the connection as changed,
/// even with the presented fingerprint "accepted"; the server's own key there connects.
#[tokio::test]
async fn host_key_recorded_under_a_pattern_is_checked() {
    let real = server_fingerprint().await;
    let (host, port) = ssh_addr();
    let real_key = sshd_host_key_line("ssh_host_ed25519_key");
    let real_key = real_key.split_once(' ').unwrap().1.trim_end().to_string();
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let other = other.public_key().to_openssh().unwrap();
    // The test sshd's address with its last character as a wildcard, `127.0.0.?`.
    let wildcard = format!("[{}?]:{port}", &host[..host.len() - 1]);
    let names = [
        ("localhost", format!("[LOCALHOST]:{port}")),
        (host.as_str(), wildcard),
        (host.as_str(), hashed_name(&format!("[{host}]:{port}"))),
    ];
    for (connect_to, recorded) in &names {
        let dir = tempfile::tempdir().unwrap();
        let path = app_known_hosts(&dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let t = SshTarget {
            host: connect_to.to_string(),
            ..target(password())
        };
        let changed = format!("{recorded} {other}\n");
        std::fs::write(&path, &changed).unwrap();
        let e = open_tunnel(&t, "pg16", 5432, &policy(&dir, Some(real.clone())))
            .await
            .err()
            .unwrap_or_else(|| panic!("{recorded}: another key must block the connection"));
        assert_eq!(e.kind, ErrorKind::HostKeyChanged, "{recorded}: {}", e.message);
        assert_eq!(e.message, real);
        // The refusal names the entry holding the other key (#601).
        assert_eq!(e.offending.as_deref(), Some(format!("{}:1", path.display()).as_str()), "{recorded}");
        assert_eq!(read(&path).unwrap(), changed, "{recorded}: known_hosts untouched");

        let known = format!("{recorded} {real_key}\n");
        std::fs::write(&path, &known).unwrap();
        let tunnel = open_tunnel(&t, "pg16", 5432, &policy(&dir, None))
            .await
            .unwrap_or_else(|e| panic!("{recorded}: the recorded key must connect: {e:?}"));
        tunnel.close().await;
        assert_eq!(read(&path).unwrap(), known, "{recorded}: nothing new trusted");
    }
}

#[tokio::test]
async fn password_auth_reaches_postgres() {
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    assert!(tunnel.is_alive());
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
}

#[tokio::test]
async fn key_auth_reaches_mysql_and_mariadb() {
    for (url, kind, host) in mysql_targets() {
        let (_dir, tunnel) = open_trusted(key("id_ed25519", None), host, 3306).await;
        let tunnel = tunnel.unwrap();
        let s = connect_sql(&mysql_via(&tunnel, &url, kind, host))
            .await
            .unwrap();
        assert_select_one(&s).await;
        s.close().await.unwrap();
        tunnel.close().await;
    }
}

#[tokio::test]
async fn pem_rsa_key_auth() {
    let (_dir, tunnel) = open_trusted(key("id_rsa_pem", None), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
}

#[tokio::test]
async fn ecdsa_key_auth() {
    let (_dir, tunnel) = open_trusted(key("id_ecdsa", None), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
}

/// #516: a P-256 key whose private scalar ssh-keygen wrote on 31 bytes (about 1 key in 512)
/// loads, signs and is accepted by OpenSSH, plain and encrypted. Fake committed fixture
/// (`tests/fixtures/ssh-keys/`), authorized by `scripts/test-secrets.sh`.
#[tokio::test]
async fn ecdsa_short_scalar_key_auth() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ssh-keys");
    for (name, passphrase) in [
        ("ecdsa-p256-short-scalar", None),
        ("ecdsa-p256-short-scalar-enc", Some("fixture-pass")),
    ] {
        let auth = SshAuthMaterial::Key {
            path: fixtures.join(name),
            passphrase: passphrase.map(String::from),
        };
        let (_dir, tunnel) = open_trusted(auth, "pg16", 5432).await;
        let tunnel = tunnel.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_pg_reachable(&tunnel).await;
        tunnel.close().await;
    }
}

#[tokio::test]
async fn encrypted_legacy_pem_key_auth() {
    let pem = std::fs::read_to_string(ssh_file("id_rsa_pem_enc")).unwrap();
    assert!(
        pem.contains("Proc-Type: 4,ENCRYPTED") && pem.contains("DEK-Info: AES-128-CBC,"),
        "test key must be a legacy encrypted PEM"
    );
    for passphrase in [None, Some("wrong")] {
        let (_dir, res) = open_trusted(key("id_rsa_pem_enc", passphrase), "pg16", 5432).await;
        let e = res.err().expect("must ask for the passphrase");
        assert_eq!(e.kind, ErrorKind::Auth, "{passphrase:?}: {}", e.message);
        assert_eq!(e.message, "ssh passphrase required", "{passphrase:?}");
    }
    let (_dir, tunnel) = open_trusted(key("id_rsa_pem_enc", Some("key-pass")), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
}

#[tokio::test]
async fn encrypted_key_without_passphrase_requires_it() {
    for passphrase in [None, Some("wrong")] {
        let (_dir, res) = open_trusted(key("id_ed25519_enc", passphrase), "pg16", 5432).await;
        let e = res.err().expect("must ask for the passphrase");
        assert_eq!(e.kind, ErrorKind::Auth, "{passphrase:?}: {}", e.message);
        assert_eq!(e.message, "ssh passphrase required", "{passphrase:?}");
    }
    let (_dir, tunnel) = open_trusted(key("id_ed25519_enc", Some("key-pass")), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    assert_pg_reachable(&tunnel).await;
    tunnel.close().await;
}

#[tokio::test]
async fn wrong_password_fails_auth() {
    let (_dir, res) = open_trusted(SshAuthMaterial::Password("nope".into()), "pg16", 5432).await;
    let e = res.err().expect("wrong password must fail");
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    assert_eq!(e.message, "ssh authentication failed");
}

#[tokio::test]
async fn missing_password_is_required() {
    let (_dir, res) = open_trusted(SshAuthMaterial::Password(String::new()), "pg16", 5432).await;
    let e = res.err().expect("an empty password must be asked for");
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    assert_eq!(e.message, "ssh password required");
}

#[tokio::test]
async fn unauthorized_key_fails_auth() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id_stranger");
    let stranger = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    std::fs::write(
        &path,
        stranger
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap(),
    )
    .unwrap();
    let auth = SshAuthMaterial::Key {
        path,
        passphrase: None,
    };
    let (_kh, res) = open_trusted(auth, "pg16", 5432).await;
    let e = res
        .err()
        .expect("a key missing from authorized_keys must fail");
    assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    assert_eq!(e.message, "ssh authentication failed");
}

#[tokio::test]
async fn verify_full_through_tunnel_uses_real_host_name() {
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    // `pg16` is in the certificate: TLS runs over the SSH channel with that name.
    let p = pg_via(&tunnel, "pg16", ssl(SslMode::VerifyFull, Some("ca.pem")));
    let s = connect_sql(&p).await.unwrap();
    assert_select_one(&s).await;
    // The cancel request takes the same route, TLS included.
    assert_sleep_is_cancelled(&s, "select pg_sleep(30)").await;
    s.close().await.unwrap();
    // The certificate has no IP:127.0.0.1 SAN: verifying another name must fail.
    let p = pg_via(
        &tunnel,
        "127.0.0.1",
        ssl(SslMode::VerifyFull, Some("ca.pem")),
    );
    let e = connect_sql(&p).await.err().expect("wrong name must fail");
    assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
    assert_eq!(e.message, CERT_WRONG_HOST);
    tunnel.close().await;
}

#[tokio::test]
async fn mysql_verify_full_through_tunnel_uses_real_host_name() {
    for (url, kind, host) in mysql_targets() {
        let (_dir, tunnel) = open_trusted(password(), host, 3306).await;
        let tunnel = tunnel.unwrap();
        // `mysql8` / `mariadb11` are in the certificate; TCP goes to a relay on loopback.
        let mut p = mysql_via(&tunnel, &url, kind, host);
        p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
        let s = connect_sql(&p)
            .await
            .unwrap_or_else(|e| panic!("{host}: {}", e.message));
        assert_select_one(&s).await;
        // The KILL QUERY connection takes the same route, TLS included.
        assert_sleep_is_cancelled(&s, "select sleep(30)").await;
        s.close().await.unwrap();
        // No IP:127.0.0.1 SAN: verifying the relay's address instead must fail.
        p.host = "127.0.0.1".into();
        let e = connect_sql(&p)
            .await
            .err()
            .unwrap_or_else(|| panic!("{host}: wrong name must fail"));
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{host}: {}", e.message);
        assert_eq!(e.message, CERT_WRONG_HOST, "{host}");
        tunnel.close().await;
    }
}

#[tokio::test]
async fn cancel_through_tunnel() {
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    let s = connect_sql(&pg_via(&tunnel, "pg16", ssl(SslMode::Disable, None)))
        .await
        .unwrap();
    assert_sleep_is_cancelled(&s, "select pg_sleep(30)").await;
    s.close().await.unwrap();
    tunnel.close().await;

    let (url, kind, host) = mysql_targets().remove(0);
    let (_dir, tunnel) = open_trusted(password(), host, 3306).await;
    let tunnel = tunnel.unwrap();
    let s = connect_sql(&mysql_via(&tunnel, &url, kind, host))
        .await
        .unwrap();
    assert_sleep_is_cancelled(&s, "select sleep(30)").await;
    s.close().await.unwrap();
    tunnel.close().await;
}

/// #664: a session that negotiated TLS through the tunnel (`Prefer` and `Require`) sends
/// its cancel over TLS on a channel of its own, and it still cancels.
#[tokio::test]
async fn pg_cancel_over_tls_through_tunnel() {
    for mode in [SslMode::Prefer, SslMode::Require] {
        let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
        let tunnel = tunnel.unwrap();
        let s = connect_sql(&pg_via(&tunnel, "pg16", ssl(mode, None)))
            .await
            .unwrap();
        assert_eq!(s.tls_state(), TlsState::Unverified, "{mode:?}");
        assert_sleep_is_cancelled(&s, "select pg_sleep(30)").await;
        s.close().await.unwrap();
        tunnel.close().await;
    }
}

#[tokio::test]
async fn several_connections_share_one_tunnel() {
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    let p = pg_via(&tunnel, "pg16", ssl(SslMode::Disable, None));
    let (a, b, c) = tokio::join!(connect_sql(&p), connect_sql(&p), connect_sql(&p));
    let sessions = [a.unwrap(), b.unwrap(), c.unwrap()];
    // All three run a statement at the same time over the same SSH session.
    let pids = futures_util::future::join_all(sessions.iter().map(|s| async move {
        let out = s
            .execute("select pg_backend_pid()::int8, pg_sleep(0.3)::text")
            .await
            .unwrap();
        out.result.unwrap().rows[0][0].clone()
    }))
    .await;
    assert_ne!(pids[0], pids[1]);
    assert_ne!(pids[1], pids[2]);
    assert_ne!(pids[0], pids[2]);
    for s in &sessions {
        s.close().await.unwrap();
    }
    assert!(tunnel.is_alive());
    tunnel.close().await;
}

#[tokio::test]
async fn closed_tunnel_reports_dead() {
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    let p = pg_via(&tunnel, "pg16", ssl(SslMode::Disable, None));
    assert!(tunnel.is_alive());
    tunnel.close().await;
    assert!(!tunnel.is_alive());
    let e = connect_sql(&p)
        .await
        .err()
        .expect("closed tunnel must refuse");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
}

#[tokio::test]
async fn unreachable_ssh_server_is_connection_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut t = target(password());
    t.port = 1;
    let e = open_tunnel(&t, "pg16", 5432, &policy(&dir, None))
        .await
        .err()
        .expect("nothing listens on port 1");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
}

#[tokio::test]
async fn unreachable_forward_target_fails_db_not_tunnel() {
    let (_dir, tunnel) = open_trusted(password(), "no-such-host.invalid", 5432).await;
    let tunnel = tunnel.unwrap();
    let p = pg_via(&tunnel, "no-such-host.invalid", ssl(SslMode::Disable, None));
    let e = connect_sql(&p)
        .await
        .err()
        .expect("unreachable target must fail");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(tunnel.is_alive(), "the tunnel survives a failed forward");
    tunnel.close().await;
}

/// Kills the throwaway ssh-agent when the test ends.
struct Agent(std::process::Child);

impl Drop for Agent {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs the ignored test `name` alone in a child process of this test binary, with
/// `envs` set (`None`: removed) only in the child's environment; `why` says what failed.
fn run_child(name: &str, envs: &[(&str, Option<&std::ffi::OsStr>)], why: &str) {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args([name, "--exact", "--ignored", "--nocapture"]);
    for (key, value) in envs {
        match value {
            Some(v) => cmd.env(key, v),
            None => cmd.env_remove(key),
        };
    }
    let out = cmd.output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "{why} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Runs `agent_auth_child` in a child process of this test binary, with
/// `SSH_AUTH_SOCK` set (or removed) only in the child's environment, so parallel tests
/// never see a mutated process environment.
fn run_agent_child(sock: Option<&Path>, expect: &str) {
    run_child(
        "agent_auth_child",
        &[
            ("TABLEMAX_AGENT_EXPECT", Some(expect.as_ref())),
            ("SSH_AUTH_SOCK", sock.map(|s| s.as_os_str())),
        ],
        &format!("agent child ({expect})"),
    );
}

/// Starts a throwaway `ssh-agent` on a socket in `dir`. A key added with a confirmation
/// (`ssh-add -c`) is never confirmed: the agent asks `false`, which says no, as a user who
/// refuses the prompt (or the touch of a hardware key that is not there).
fn start_agent(dir: &Path) -> (Agent, std::path::PathBuf) {
    let sock = dir.join("agent.sock");
    let agent = std::process::Command::new("ssh-agent")
        .arg("-D")
        .arg("-a")
        .arg(&sock)
        .env("SSH_ASKPASS", "false")
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env("DISPLAY", ":0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("ssh-agent must be installed");
    let agent = Agent(agent);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "ssh-agent did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    (agent, sock)
}

/// `ssh-add [args] key` on the agent at `sock`.
fn ssh_add(sock: &Path, args: &[&str], key: &Path) {
    let added = std::process::Command::new("ssh-add")
        .arg("-q")
        .args(args)
        .arg(key)
        .env("SSH_AUTH_SOCK", sock)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );
}

#[test]
fn agent_auth_reaches_postgres() {
    let dir = tempfile::tempdir().unwrap();
    let (_agent, sock) = start_agent(dir.path());
    ssh_add(&sock, &[], &ssh_file("id_ed25519"));
    run_agent_child(Some(&sock), "ok");
    run_agent_child(None, "absent");
}

/// The agent's first key is one the server takes, but the agent does not sign with it
/// (its use is not confirmed): the next key is tried and logs in. With that key alone,
/// the error says the agent did not sign, and comes at once.
#[test]
fn agent_key_the_agent_will_not_sign_with_is_passed_over() {
    let dir = tempfile::tempdir().unwrap();
    let (_agent, sock) = start_agent(dir.path());
    ssh_add(&sock, &["-c"], &ssh_file("id_ed25519"));
    ssh_add(&sock, &[], &ssh_file("id_ecdsa"));
    run_agent_child(Some(&sock), "ok");

    let dir = tempfile::tempdir().unwrap();
    let (_agent, sock) = start_agent(dir.path());
    ssh_add(&sock, &["-c"], &ssh_file("id_ed25519"));
    run_agent_child(Some(&sock), "unsigned");
}

/// More keys the server refuses than OpenSSH's `MaxAuthTries` (6): the sshd closes the
/// connection, which is said as too many authentication failures, at once (the agent's
/// authorized key, added last, is never reached).
#[test]
fn too_many_agent_keys_is_said_as_such() {
    let dir = tempfile::tempdir().unwrap();
    let (_agent, sock) = start_agent(dir.path());
    for i in 0..7 {
        let stranger = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
        let path = dir.path().join(format!("stranger_{i}"));
        let pem = stranger
            .to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap();
        std::fs::write(&path, pem.as_bytes()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        ssh_add(&sock, &[], &path);
    }
    ssh_add(&sock, &[], &ssh_file("id_ed25519"));
    run_agent_child(Some(&sock), "too-many");
}

#[tokio::test]
#[ignore = "run by the agent tests above in a child process with its own SSH_AUTH_SOCK"]
async fn agent_auth_child() {
    let expect =
        std::env::var("TABLEMAX_AGENT_EXPECT").expect("run by agent_auth_reaches_postgres");
    let started = Instant::now();
    let (_dir, res) = open_trusted(SshAuthMaterial::Agent, "pg16", 5432).await;
    let refused = |res: AppResult<Arc<SshTunnel>>| {
        let e = res.err().expect("the agent login must fail");
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(started.elapsed() < Duration::from_secs(15), "no hang");
        e.message
    };
    match expect.as_str() {
        "ok" => {
            let tunnel = res.unwrap();
            assert_pg_reachable(&tunnel).await;
            tunnel.close().await;
        }
        "absent" => assert_eq!(refused(res), "ssh agent not available"),
        "unsigned" => assert_eq!(
            refused(res),
            "ssh authentication failed: the SSH agent did not sign with a key the server \
             accepts (the key is locked, or its use was not confirmed)"
        ),
        "too-many" => {
            let message = refused(res);
            assert!(
                message.starts_with(
                    "ssh authentication failed: too many authentication failures (the SSH \
                     server closed the connection after "
                ),
                "{message}"
            );
        }
        other => panic!("unexpected TABLEMAX_AGENT_EXPECT {other}"),
    }
}

/// The tunnel's TCP connection is abandoned at the deadline: a server that accepts and
/// never answers gives a timeout error (Connection, not Auth), whatever the auth.
#[tokio::test]
async fn a_silent_ssh_server_is_a_connection_error_in_time() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
        drop(sock);
    });
    let dir = tempfile::tempdir().unwrap();
    let t = SshTarget {
        host: "127.0.0.1".into(),
        port: addr.port(),
        user: SSH_USER.into(),
        auth: password(),
        host_keys: Default::default(),
    };
    let started = Instant::now();
    let e = open_tunnel(&t, "pg16", 5432, &policy(&dir, None))
        .await
        .err()
        .expect("a silent server must fail");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(
        e.message.ends_with("the SSH server did not answer in time"),
        "{}",
        e.message
    );
    let waited = started.elapsed();
    assert!(
        waited >= HANDSHAKE_TIMEOUT && waited < HANDSHAKE_TIMEOUT + Duration::from_secs(5),
        "{waited:?}"
    );
    assert!(!e.message.contains(SSH_PASSWORD));
    held.abort();
}

// ---- #151: the tunnel is not a forwarder on a local port ----

/// A route through `tunnel` (which leads to MySQL 8: a server that speaks first).
fn route_via(tunnel: &Arc<SshTunnel>) -> Route {
    Route {
        host: "mysql8".into(),
        port: 3306,
        traffic: tunnel.traffic().clone(),
        tunnel: Some(tunnel.clone()),
    }
}

async fn mysql8_tunnel() -> (TempDir, Arc<SshTunnel>) {
    let (dir, tunnel) = open_trusted(password(), "mysql8", 3306).await;
    (dir, tunnel.unwrap())
}

/// Reads a MySQL server greeting whole: a packet (3-byte length, sequence number) whose
/// payload starts with protocol version 10.
async fn read_mysql_greeting<S: tokio::io::AsyncRead + Unpin>(s: &mut S) {
    let greeting = async {
        let mut head = [0u8; 4];
        s.read_exact(&mut head).await?;
        let len = u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize;
        let mut payload = vec![0u8; len];
        s.read_exact(&mut payload).await?;
        std::io::Result::Ok(payload)
    };
    let payload = tokio::time::timeout(Duration::from_secs(5), greeting)
        .await
        .expect("the server's greeting must come through")
        .unwrap();
    assert_eq!(payload.first(), Some(&10), "MySQL protocol version");
}

/// What a dropped connection still gives: nothing (end of stream or a reset), within 5 s.
async fn read_to_close(c: &mut TcpStream) -> Vec<u8> {
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), c.read_to_end(&mut got))
        .await
        .expect("the connection must be closed");
    got
}

#[tokio::test]
async fn tunnel_stream_is_a_channel_to_the_target() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let mut stream = tunnel.open_stream().await.unwrap();
    read_mysql_greeting(&mut stream).await;
    assert!(
        tunnel.traffic().totals().read >= 5,
        "the channel is counted"
    );
    drop(stream);
    tunnel.close().await;
    let e = tunnel
        .open_stream()
        .await
        .err()
        .expect("a closed tunnel gives no stream");
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
}

/// A MySQL connection's relay, through the tunnel: once the driver's connection is
/// confirmed nothing listens, and a second connection never reaches the SSH channel.
/// A PostgreSQL cancel request through the tunnel goes on an SSH channel of its own, and
/// is over only once the server has acted on it (#45): after `cancel()` returned on an
/// idle session, the next statement (a grid commit) is never the one cancelled. Without
/// TLS and with the certificate checked against the server's name.
#[tokio::test]
async fn an_idle_pg_cancel_through_the_tunnel_never_reaches_the_next_commit() {
    use tablemax_lib::driver::query::Statement;
    let (_dir, tunnel) = open_trusted(password(), "pg16", 5432).await;
    let tunnel = tunnel.unwrap();
    for (route, ssl) in [
        ("tunnel", ssl(SslMode::Disable, None)),
        ("tunnel TLS", ssl(SslMode::VerifyFull, Some("ca.pem"))),
    ] {
        let s = connect_sql(&pg_via(&tunnel, "pg16", ssl)).await.unwrap();
        s.execute("CREATE TEMP TABLE c151 (id int PRIMARY KEY, v int)")
            .await
            .unwrap();
        s.execute("INSERT INTO c151 VALUES (1, 0)").await.unwrap();
        let canceller = s.canceller();
        let bump = Statement {
            sql: "UPDATE c151 SET v = v + 1 WHERE id = 1".into(),
            params: vec![],
        };
        const ROUNDS: i64 = 25;
        for round in 0..ROUNDS {
            canceller
                .cancel()
                .await
                .unwrap_or_else(|e| panic!("{route} round {round}: cancel: {e:?}"));
            let o = s
                .apply(std::slice::from_ref(&bump), &[true])
                .await
                .unwrap_or_else(|e| panic!("{route} round {round}: the commit failed: {e:?}"));
            assert!(o.applied, "{route} round {round}: {:?}", o.error);
        }
        let rs = s
            .execute("SELECT v FROM c151")
            .await
            .unwrap()
            .result
            .unwrap();
        assert_eq!(rs.rows, vec![vec![CellValue::Int(ROUNDS)]], "{route}");
        s.close().await.unwrap();
    }
    tunnel.close().await;
}

/// A channel open whose caller stops waiting half-way (a connect timeout, a dropped
/// future) must not stay open: russh only closes a channel that became a stream, and the
/// SSH server would keep its connection to the database for the life of the tunnel.
/// Seen from the server: connections that never said who they are.
#[tokio::test]
async fn an_abandoned_channel_open_leaves_nothing_on_the_server() {
    use mysql_async::prelude::Queryable;
    const WAITING: &str = "select count(*) from information_schema.processlist \
                           where user = 'unauthenticated user'";
    let (url, _, _) = mysql_targets().remove(0);
    // Not through the tunnel: the server, asked directly.
    let mut server = mysql_async::Conn::new(mysql_async::Opts::from_url(&url).unwrap())
        .await
        .unwrap();
    let (_dir, tunnel) = mysql8_tunnel().await;

    for i in 0..40u64 {
        // Given up after 0 to 4 ms: before, while and after the SSH server answers.
        let open = tokio::time::timeout(Duration::from_micros(i * 100), tunnel.open_stream());
        drop(open.await);
    }
    // Other tests connect meanwhile, for an instant each; what was left behind would
    // stay until the server's own 10 s limit.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let waiting: Option<i64> = server.query_first(WAITING).await.unwrap();
        if waiting == Some(0) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{waiting:?} connections were left open on the server"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(tunnel.is_alive());
    server.disconnect().await.unwrap();
    tunnel.close().await;
}

// Another process, for the tests below (see `foreign_child`).
const FOREIGN_ADDR: &str = "TABLEMAX_TEST_FOREIGN_ADDR";
const FOREIGN_SEND: &str = "TABLEMAX_TEST_FOREIGN_SEND";
const FOREIGN_HAMMER: &str = "TABLEMAX_TEST_FOREIGN_HAMMER";
#[cfg(target_os = "linux")]
const FOREIGN_VICTIM: &str = "TABLEMAX_TEST_FOREIGN_VICTIM";
/// What the child prints before its result (the harness may print on the same line).
const FOREIGN_REPORT: &str = "foreign-child-report=";

fn foreign_command() -> std::process::Command {
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["foreign_child", "--exact", "--ignored", "--nocapture"]);
    cmd
}

fn foreign_report(out: std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "foreign child failed:\n{stdout}");
    let at = stdout
        .find(FOREIGN_REPORT)
        .unwrap_or_else(|| panic!("no report from the foreign child:\n{stdout}"));
    let rest = &stdout[at + FOREIGN_REPORT.len()..];
    rest.lines().next().unwrap_or("").to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

/// Another process connects to `addr`, sends `send` and reads until the connection
/// closes: `None` when it was refused, else the bytes it received.
async fn foreign_connect(addr: std::net::SocketAddr, send: &[u8]) -> Option<Vec<u8>> {
    let mut cmd = foreign_command();
    cmd.env(FOREIGN_ADDR, addr.to_string())
        .env(FOREIGN_SEND, hex(send));
    let out = tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap();
    match foreign_report(out).as_str() {
        "refused" => None,
        received => Some(unhex(received)),
    }
}

/// Another process that connects as fast as it can, for as long as it lives.
struct ForeignRacer(std::process::Child);

impl ForeignRacer {
    fn start(env: &str, value: &str) -> ForeignRacer {
        use std::process::Stdio;
        let child = foreign_command()
            .env(env, value)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        ForeignRacer(child)
    }

    /// Connects in a loop to the port it was last given with [`ForeignRacer::aim`].
    fn hammer() -> ForeignRacer {
        Self::start(FOREIGN_HAMMER, "1")
    }

    /// Connects to every port this process listens on, as soon as it sees one.
    #[cfg(target_os = "linux")]
    fn of_this_process() -> ForeignRacer {
        Self::start(FOREIGN_VICTIM, &std::process::id().to_string())
    }

    fn aim(&mut self, port: u16) {
        use std::io::Write;
        let stdin = self.0.stdin.as_mut().unwrap();
        writeln!(stdin, "{port}").unwrap();
        stdin.flush().unwrap();
    }

    /// Stops it: how many connections it made, and how many bytes they received.
    async fn finish(mut self) -> (usize, usize) {
        drop(self.0.stdin.take());
        let out = tokio::task::spawn_blocking(move || self.0.wait_with_output().unwrap())
            .await
            .unwrap();
        let report = foreign_report(out);
        let number = |key: &str| -> usize {
            let field = report.split_whitespace().find_map(|f| f.strip_prefix(key));
            field
                .unwrap_or_else(|| panic!("no {key} in {report:?}"))
                .parse()
                .unwrap()
        };
        (number("connected="), number("received="))
    }
}

/// Not a test: the other process of the tests of #151.
#[test]
#[ignore = "run in a child process by the tests that need another program"]
fn foreign_child() {
    use std::io::{BufRead, Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    // One connection: send, then read until it is closed.
    if let Ok(addr) = std::env::var(FOREIGN_ADDR) {
        let send = unhex(&std::env::var(FOREIGN_SEND).unwrap_or_default());
        let Ok(mut stream) = std::net::TcpStream::connect(addr) else {
            println!("{FOREIGN_REPORT}refused");
            return;
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let _ = stream.write_all(&send);
        let mut received = Vec::new();
        let _ = stream.read_to_end(&mut received);
        println!("{FOREIGN_REPORT}{}", hex(&received));
        return;
    }

    // A racer, until its standard input closes; ports to hammer come as lines.
    let stop = Arc::new(AtomicBool::new(false));
    let aimed = Arc::new(AtomicU32::new(0));
    {
        let (stop, aimed) = (stop.clone(), aimed.clone());
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if let Ok(port) = line.trim().parse::<u32>() {
                    aimed.store(port, Ordering::SeqCst);
                }
            }
            stop.store(true, Ordering::SeqCst);
        });
    }
    let (mut connected, mut received) = (0usize, 0usize);
    let mut buf = [0u8; 4096];
    if std::env::var(FOREIGN_HAMMER).is_ok() {
        while !stop.load(Ordering::SeqCst) {
            let port = aimed.load(Ordering::SeqCst) as u16;
            let Ok(mut stream) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
                std::thread::sleep(Duration::from_micros(20));
                continue;
            };
            connected += 1;
            // Until the relay closes it; never longer than a driver's handshake.
            stream
                .set_read_timeout(Some(Duration::from_millis(300)))
                .unwrap();
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                received += n;
            }
        }
    } else {
        #[cfg(target_os = "linux")]
        {
            let victim: u32 = std::env::var(FOREIGN_VICTIM)
                .expect("run by the tests of #151")
                .parse()
                .unwrap();
            let mut held: Vec<std::net::TcpStream> = Vec::new();
            let mut drain = |held: &mut Vec<std::net::TcpStream>| {
                held.retain_mut(|s| match s.read(&mut buf) {
                    Ok(0) => false,
                    Ok(n) => {
                        received += n;
                        true
                    }
                    Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
                });
            };
            while !stop.load(Ordering::SeqCst) {
                for port in common::listening_ports_of(victim) {
                    if let Ok(s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                        connected += 1;
                        s.set_nonblocking(true).unwrap();
                        held.push(s);
                    }
                }
                drain(&mut held);
            }
            // Whatever was still on its way.
            std::thread::sleep(Duration::from_millis(300));
            drain(&mut held);
        }
    }
    println!("{FOREIGN_REPORT}connected={connected} received={received}");
}

/// The app's MySQL driver crate, in this process, dialing `addr` (a relay) with the
/// test server's credentials: connects and runs a query.
async fn mysql_driver_through(addr: std::net::SocketAddr) {
    use mysql_async::prelude::Queryable;
    let (url, kind, _) = mysql_targets().remove(0);
    let server = params_from_url(&url, kind);
    let opts = mysql_async::OptsBuilder::default()
        .ip_or_hostname(addr.ip().to_string())
        .tcp_port(addr.port())
        .user(Some(server.user))
        .pass(server.password)
        .prefer_socket(false);
    let mut conn = tokio::time::timeout(Duration::from_secs(10), mysql_async::Conn::new(opts))
        .await
        .expect("the driver must not be kept waiting")
        .expect("the driver connects through its relay");
    let one: Option<u8> = conn.query_first("select 1").await.unwrap();
    assert_eq!(one, Some(1));
    conn.disconnect().await.unwrap();
}

/// A MySQL connection's relay, through the tunnel: once the driver's connection is in
/// nothing listens, and that connection keeps being forwarded.
#[tokio::test]
async fn relay_through_the_tunnel_serves_one_connection() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
    let addr = hop.local_addr();
    let mut driver = TcpStream::connect(addr).await.unwrap();
    read_mysql_greeting(&mut driver).await;

    assert!(
        TcpStream::connect(addr).await.is_err(),
        "nothing listens once the driver is connected"
    );
    assert_eq!(foreign_connect(addr, b"").await, None);
    // The driver's connection is still forwarded: what it sends crosses the tunnel.
    assert_eq!(tunnel.traffic().totals().written, 0);
    driver.write_all(&[1, 0, 0, 1, 0]).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while tunnel.traffic().totals().written < 5 {
        assert!(Instant::now() < deadline, "the relay stopped forwarding");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(hop.take_failure().is_none());
    tunnel.close().await;
}

/// The race for a relay's port, lost by the driver on purpose: another program
/// connects FIRST and the driver only dials half a second later. The program gets no
/// byte, no SSH channel is opened for it (nothing crosses the tunnel), and the driver
/// then connects as usual.
#[tokio::test]
async fn another_program_that_comes_first_gets_nothing_and_the_driver_connects() {
    for round in 0..4 {
        // A tunnel of its own each round: what it counted is this round's alone.
        let (_dir, tunnel) = mysql8_tunnel().await;
        let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
        let addr = hop.local_addr();
        // A MySQL server greets first: a forwarded connection would receive bytes.
        for _ in 0..2 {
            let got = foreign_connect(addr, b"").await;
            assert_eq!(got, Some(Vec::new()), "round {round}: closed, no greeting");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(
            tunnel.traffic().totals(),
            Totals::default(),
            "round {round}: nothing crossed the tunnel for it"
        );
        assert!(hop.take_failure().is_none());

        mysql_driver_through(addr).await;
        assert!(tunnel.traffic().totals().read > 0);
        assert!(hop.take_failure().is_none(), "round {round}");
        tunnel.close().await;
    }
}

/// The same race with nothing arranged: another program connects to the relay's port in
/// a loop, as fast as it can, from before the driver dials (at once, or a little
/// later). Every driver connects, and the program never receives a byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_program_hammering_the_relay_port_never_gets_a_byte() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let mut racer = ForeignRacer::hammer();
    for round in 0..40u64 {
        let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
        racer.aim(hop.local_addr().port());
        // The driver dials at once, or after the program had time to get in first.
        tokio::time::sleep(Duration::from_micros(
            [0, 0, 200, 1000, 4000][round as usize % 5],
        ))
        .await;
        mysql_driver_through(hop.local_addr()).await;
        assert!(hop.take_failure().is_none(), "round {round}");
    }
    let (connected, received) = racer.finish().await;
    assert!(
        connected >= 5,
        "the program did get to the relays: {connected}"
    );
    assert_eq!(received, 0, "and never received a byte");
    tunnel.close().await;
}

/// One SOCKS5 exchange with the tunnel's end as `user` / `password`: the bytes the
/// server answered to the method offer, to the credentials and to a CONNECT request.
async fn socks_exchange(
    addr: std::net::SocketAddr,
    methods: &[u8],
    user: &str,
    password: &str,
) -> (TcpStream, Vec<u8>) {
    let mut c = TcpStream::connect(addr).await.unwrap();
    let mut answered = Vec::new();
    let mut offer = vec![5, methods.len() as u8];
    offer.extend_from_slice(methods);
    if c.write_all(&offer).await.is_err() {
        return (c, answered);
    }
    let mut two = [0u8; 2];
    if c.read_exact(&mut two).await.is_err() {
        return (c, answered);
    }
    answered.extend_from_slice(&two);
    if two != [5, 2] {
        return (c, answered);
    }
    let mut auth = vec![1, user.len() as u8];
    auth.extend_from_slice(user.as_bytes());
    auth.push(password.len() as u8);
    auth.extend_from_slice(password.as_bytes());
    if c.write_all(&auth).await.is_err() {
        return (c, answered);
    }
    if c.read_exact(&mut two).await.is_err() {
        return (c, answered);
    }
    answered.extend_from_slice(&two);
    if two != [1, 0] {
        return (c, answered);
    }
    // CONNECT to a name the hop does not use: it only leads to the tunnel's target.
    let mut request = vec![5, 1, 0, 3, 12];
    request.extend_from_slice(b"elsewhere.db");
    request.extend_from_slice(&5432u16.to_be_bytes());
    if c.write_all(&request).await.is_err() {
        return (c, answered);
    }
    let mut reply = [0u8; 10];
    if c.read_exact(&mut reply).await.is_ok() {
        answered.extend_from_slice(&reply);
    }
    (c, answered)
}

/// MongoDB's end of a tunnel listens for as long as the tunnel lives, so it asks every
/// connection for the tunnel's secret: without it nothing reaches the SSH channel.
#[tokio::test]
async fn socks_end_serves_only_who_has_the_secret() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let hop = tunnel.socks_hop().await.unwrap();
    assert!(hop.addr.ip().is_loopback());
    let again = tunnel.socks_hop().await.unwrap();
    assert_eq!((again.addr, &again.password), (hop.addr, &hop.password));

    // No authentication offered (what an open proxy would take): refused.
    let (mut c, answered) = socks_exchange(hop.addr, &[0], "", "").await;
    assert_eq!(answered, [5, 0xFF]);
    assert_eq!(read_to_close(&mut c).await, b"");
    // A wrong secret, a wrong user: refused.
    for (user, pw) in [
        (hop.user.as_str(), "not-the-secret"),
        ("root", hop.password.as_str()),
    ] {
        let (mut c, answered) = socks_exchange(hop.addr, &[2], user, pw).await;
        assert_eq!(answered, [5, 2, 1, 1], "{user}");
        assert_eq!(read_to_close(&mut c).await, b"");
    }
    // A client that is not SOCKS at all (a database client dialing the port): closed.
    let mut raw = TcpStream::connect(hop.addr).await.unwrap();
    raw.write_all(b"\x00\x00\x00\x08\x04\xd2\x16\x2f")
        .await
        .unwrap();
    assert_eq!(read_to_close(&mut raw).await, b"");
    // A client that says nothing is not kept: closed after the handshake delay.
    let mut silent = TcpStream::connect(hop.addr).await.unwrap();
    let waited = Instant::now();
    let mut got = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(15), silent.read_to_end(&mut got))
        .await
        .expect("a silent client is dropped");
    assert_eq!(got, b"");
    assert!(
        waited.elapsed() < Duration::from_secs(10),
        "{:?}",
        waited.elapsed()
    );
    // Another process, even with the secret: dropped before it is listened to.
    let mut with_secret = vec![5, 1, 2, 1, hop.user.len() as u8];
    with_secret.extend_from_slice(hop.user.as_bytes());
    with_secret.push(hop.password.len() as u8);
    with_secret.extend_from_slice(hop.password.as_bytes());
    with_secret.extend_from_slice(&[5, 1, 0, 1, 127, 0, 0, 1, 0x0c, 0xea]);
    assert_eq!(
        foreign_connect(hop.addr, &with_secret).await,
        Some(Vec::new()),
        "no answer at all for another process"
    );
    assert_eq!(
        tunnel.traffic().totals(),
        Totals::default(),
        "none of them reached the SSH channel"
    );

    // With the secret: the target's greeting comes through, whatever host was asked.
    let (mut c, answered) = socks_exchange(hop.addr, &[0, 2], &hop.user, &hop.password).await;
    assert_eq!(answered, [5, 2, 1, 0, 5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    read_mysql_greeting(&mut c).await;
    assert!(tunnel.traffic().totals().read >= 5);

    // Closing the tunnel ends what went through it; its end keeps the port (a driver
    // that still dials it must not find another program there) and serves nobody.
    tunnel.close().await;
    read_to_close(&mut c).await;
    let (mut c, answered) = socks_exchange(hop.addr, &[2], &hop.user, &hop.password).await;
    assert_eq!(answered, b"", "even the secret opens nothing");
    assert_eq!(read_to_close(&mut c).await, b"");
    assert!(tunnel.socks_hop().await.is_err());
    // The port goes with the tunnel.
    drop(tunnel);
    let deadline = Instant::now() + Duration::from_secs(2);
    while TcpStream::connect(hop.addr).await.is_ok() {
        assert!(
            Instant::now() < deadline,
            "a dropped tunnel's end still listens"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The whole point of #151, seen from the outside: with PostgreSQL and MySQL
/// connections up, cancelled and reconnected through tunnels, this process listens on
/// no TCP port at all. Alone in a child process: other tests' relays would count.
#[cfg(target_os = "linux")]
#[test]
fn no_listener_is_left_behind_a_tunnel() {
    run_child("no_listener_child", &[], "no_listener_child");
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run by no_listener_is_left_behind_a_tunnel in a child process of its own"]
async fn no_listener_child() {
    use common::listening_ports;
    // The check sees a listener when there is one.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert_eq!(listening_ports(), [probe.local_addr().unwrap().port()]);
    drop(probe);
    assert_eq!(listening_ports(), [0u16; 0]);

    let (_pg_dir, pg_tunnel) = open_trusted(password(), "pg16", 5432).await;
    let pg_tunnel = pg_tunnel.unwrap();
    let (_my_dir, my_tunnel) = mysql8_tunnel().await;
    assert_eq!(
        listening_ports(),
        [0u16; 0],
        "an open tunnel listens nowhere"
    );

    let pg = connect_sql(&pg_via(&pg_tunnel, "pg16", ssl(SslMode::Disable, None)))
        .await
        .unwrap();
    let (url, kind, host) = mysql_targets().remove(0);
    let my = connect_sql(&mysql_via(&my_tunnel, &url, kind, host))
        .await
        .unwrap();
    assert_eq!(listening_ports(), [0u16; 0], "connections are up");

    // Cancels open connections of their own (pg cancel request, KILL QUERY).
    assert_sleep_is_cancelled(&pg, "select pg_sleep(30)").await;
    assert_sleep_is_cancelled(&my, "select sleep(30)").await;
    assert_eq!(listening_ports(), [0u16; 0], "after cancel requests");

    // More sessions on the same tunnels, as SQL tabs and reconnects do.
    let pg2 = connect_sql(&pg_via(&pg_tunnel, "pg16", ssl(SslMode::Disable, None)))
        .await
        .unwrap();
    let my2 = connect_sql(&mysql_via(&my_tunnel, &url, kind, host))
        .await
        .unwrap();
    for s in [&pg, &pg2, &my, &my2] {
        assert_select_one(s).await;
    }
    assert_eq!(listening_ports(), [0u16; 0], "more sessions");

    for s in [pg, pg2, my, my2] {
        s.close().await.unwrap();
    }
    pg_tunnel.close().await;
    my_tunnel.close().await;
    assert_eq!(listening_ports(), [0u16; 0]);
}

/// The whole connect path (`connect_mysql`, with its cancel and reconnect connections)
/// while another program connects to every port this process listens on, as soon as it
/// can see one in `/proc`: every attempt succeeds and the program never receives a byte.
/// Alone in a child process, which is the one the program watches.
#[cfg(target_os = "linux")]
#[test]
fn a_program_racing_for_the_relays_changes_nothing() {
    run_child("racing_program_child", &[], "racing_program_child");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by a_program_racing_for_the_relays_changes_nothing in a child process of its own"]
async fn racing_program_child() {
    let (url, kind, host) = mysql_targets().remove(0);
    let (_dir, tunnel) = mysql8_tunnel().await;
    let p = mysql_via(&tunnel, &url, kind, host);
    // The program sees a listener of this process when there is one.
    let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let racer = ForeignRacer::of_this_process();
    let (mut seen, _) = tokio::time::timeout(Duration::from_secs(10), probe.accept())
        .await
        .expect("the program finds this process's listeners")
        .unwrap();
    seen.write_all(b"bait").await.unwrap();
    drop(probe);

    for attempt in 0..30 {
        let started = Instant::now();
        let s = connect_sql(&p)
            .await
            .unwrap_or_else(|e| panic!("attempt {attempt}: {}", e.message));
        assert_select_one(&s).await;
        if attempt % 10 == 0 {
            assert_sleep_is_cancelled(&s, "select sleep(30)").await;
        }
        s.close().await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "attempt {attempt}: {:?}",
            started.elapsed()
        );
    }
    drop(seen);
    let (connected, received) = racer.finish().await;
    assert!(connected >= 1, "the program was running");
    assert_eq!(received, 4, "the bait, and not a byte from a relay");
    assert_eq!(common::listening_ports(), [0u16; 0]);
    tunnel.close().await;
}
