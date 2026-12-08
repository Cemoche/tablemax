//! SSH tunnel integration tests against the test sshd (`TABLEMAX_TEST_SSH`), which
//! reaches the databases as `pg16:5432`, `mysql8:3306` and `mariadb11:3306`.
//! Every test uses its own app `known_hosts` in a tempdir and no system file.
//!
//! The tests at the end are those of #151: the tunnel is not a forwarder on a local
//! port, and what does listen (a MySQL connection's relay, MongoDB's SOCKS end) serves
//! this app only.
mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls, ssh_addr, ssh_file, ssl};
use russh::keys::{Algorithm, PrivateKey};
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::driver::{self, ConnectParams, DriverKind, Session};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::relay::{OneShot, Route};
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::ssh::tunnel::{
    HostKeyPolicy, SshAuthMaterial, SshTarget, SshTunnel, open_tunnel,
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
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(e.message.contains("not valid for name"), "{}", e.message);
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
        assert_eq!(e.kind, ErrorKind::Connection, "{host}: {}", e.message);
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

#[test]
fn agent_auth_reaches_postgres() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("agent.sock");
    let agent = std::process::Command::new("ssh-agent")
        .arg("-D")
        .arg("-a")
        .arg(&sock)
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("ssh-agent must be installed");
    let _agent = Agent(agent);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sock.exists() {
        assert!(Instant::now() < deadline, "ssh-agent did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    let added = std::process::Command::new("ssh-add")
        .arg("-q")
        .arg(ssh_file("id_ed25519"))
        .env("SSH_AUTH_SOCK", &sock)
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "{}",
        String::from_utf8_lossy(&added.stderr)
    );

    run_agent_child(Some(&sock), "ok");
    run_agent_child(None, "absent");
}

#[tokio::test]
#[ignore = "run by agent_auth_reaches_postgres in a child process with its own SSH_AUTH_SOCK"]
async fn agent_auth_child() {
    let expect =
        std::env::var("TABLEMAX_AGENT_EXPECT").expect("run by agent_auth_reaches_postgres");
    let (_dir, res) = open_trusted(SshAuthMaterial::Agent, "pg16", 5432).await;
    match expect.as_str() {
        "ok" => {
            let tunnel = res.unwrap();
            assert_pg_reachable(&tunnel).await;
            tunnel.close().await;
        }
        "absent" => {
            let e = res.err().expect("no agent must fail");
            assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
            assert_eq!(e.message, "ssh agent not available");
        }
        other => panic!("unexpected TABLEMAX_AGENT_EXPECT {other}"),
    }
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
#[tokio::test]
async fn relay_through_the_tunnel_serves_one_connection() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
    let addr = hop.local_addr();
    let mut driver = TcpStream::connect(addr).await.unwrap();
    read_mysql_greeting(&mut driver).await;
    hop.confirm().await.unwrap();

    assert!(
        TcpStream::connect(addr).await.is_err(),
        "nothing listens once the driver is connected"
    );
    // The driver's connection is still forwarded: what it sends crosses the tunnel.
    assert_eq!(tunnel.traffic().totals().written, 0);
    driver.write_all(&[1, 0, 0, 1, 0]).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while tunnel.traffic().totals().written < 5 {
        assert!(Instant::now() < deadline, "the relay stopped forwarding");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tunnel.close().await;
}

/// The race for a relay's port: another local program is connected before the driver.
/// Both are dropped when the driver's connection arrives, nothing went to the SSH
/// channel, and the driver is told why.
#[tokio::test]
async fn relay_through_the_tunnel_forwards_nothing_to_a_racing_connection() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
    // Both are queued on the listener before the relay's task runs (this runtime has
    // one thread, and these connects do not yield to it).
    let other = std::net::TcpStream::connect(hop.local_addr()).unwrap();
    let driver = std::net::TcpStream::connect(hop.local_addr()).unwrap();
    for s in [&other, &driver] {
        s.set_nonblocking(true).unwrap();
    }
    let mut other = TcpStream::from_std(other).unwrap();
    let mut driver = TcpStream::from_std(driver).unwrap();

    assert_eq!(read_to_close(&mut other).await, b"", "no greeting for it");
    assert_eq!(read_to_close(&mut driver).await, b"");
    let e = hop.take_failure().expect("the driver is told why");
    assert_eq!(e.kind, ErrorKind::Connection);
    assert!(e.message.contains("another local program"), "{}", e.message);
    assert_eq!(
        tunnel.traffic().totals(),
        Totals::default(),
        "nothing crossed the tunnel"
    );
    assert!(tunnel.is_alive());
    tunnel.close().await;
}

/// A second connection during the driver's handshake: the relay cannot tell them
/// apart, so both end; the second one got nothing.
#[tokio::test]
async fn relay_through_the_tunnel_ends_on_a_second_connection() {
    let (_dir, tunnel) = mysql8_tunnel().await;
    let hop = OneShot::open(&route_via(&tunnel)).await.unwrap();
    let mut first = TcpStream::connect(hop.local_addr()).await.unwrap();
    read_mysql_greeting(&mut first).await;
    let mut second = TcpStream::connect(hop.local_addr()).await.unwrap();
    assert_eq!(read_to_close(&mut second).await, b"", "no greeting for it");
    read_to_close(&mut first).await;
    let e = hop.confirm().await.expect_err("the connection is gone");
    assert!(e.message.contains("another local program"), "{}", e.message);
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

/// A local program that connects to every port this process opens while MySQL
/// connections are made through a tunnel: it never gets a byte, and a connection attempt
/// either succeeds untouched or fails saying why (never hangs, never talks to it).
/// Alone in a child process: it would hit other tests' relays.
///
/// It connects a moment after it sees a port, so it comes second, during the driver's
/// handshake; coming first is `relay_through_the_tunnel_forwards_nothing_to_a_racing_connection`.
#[cfg(target_os = "linux")]
#[test]
fn a_program_racing_for_the_relay_gets_nothing() {
    run_child("racing_program_child", &[], "racing_program_child");
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run by a_program_racing_for_the_relay_gets_nothing in a child process of its own"]
async fn racing_program_child() {
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let (url, kind, host) = mysql_targets().remove(0);
    let (_dir, tunnel) = mysql8_tunnel().await;
    let p = mysql_via(&tunnel, &url, kind, host);

    let stop = Arc::new(AtomicBool::new(false));
    let connected = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(AtomicUsize::new(0));
    let racer = {
        let (stop, connected, received) = (stop.clone(), connected.clone(), received.clone());
        std::thread::spawn(move || {
            let mut held: Vec<std::net::TcpStream> = Vec::new();
            let mut buf = [0u8; 256];
            // Counts what a connection was sent; false once it is closed.
            let mut open = |s: &mut std::net::TcpStream| match s.read(&mut buf) {
                Ok(0) => false,
                Ok(n) => {
                    received.fetch_add(n, Ordering::SeqCst);
                    true
                }
                Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
            };
            while !stop.load(Ordering::SeqCst) {
                let ports = common::listening_ports();
                if !ports.is_empty() {
                    std::thread::sleep(Duration::from_micros(500));
                }
                for port in ports {
                    if let Ok(s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                        connected.fetch_add(1, Ordering::SeqCst);
                        s.set_nonblocking(true).unwrap();
                        held.push(s);
                    }
                }
                held.retain_mut(&mut open);
            }
            // Whatever was still on its way.
            std::thread::sleep(Duration::from_millis(200));
            held.retain_mut(&mut open);
        })
    };

    let mut refused = 0;
    for attempt in 0..8 {
        let started = Instant::now();
        match connect_sql(&p).await {
            // It was too slow for this one: the connection is the driver's alone.
            Ok(s) => {
                assert_select_one(&s).await;
                s.close().await.unwrap();
            }
            Err(e) => {
                assert_eq!(
                    e.kind,
                    ErrorKind::Connection,
                    "attempt {attempt}: {}",
                    e.message
                );
                assert!(
                    e.message.contains("another local program"),
                    "attempt {attempt}: {}",
                    e.message
                );
                refused += 1;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "attempt {attempt} must not wait for a timeout: {:?}",
            started.elapsed()
        );
    }
    stop.store(true, Ordering::SeqCst);
    racer.join().unwrap();

    assert!(
        connected.load(Ordering::SeqCst) > 0,
        "the racer found the relays"
    );
    assert!(refused > 0, "a raced attempt fails closed");
    assert_eq!(
        received.load(Ordering::SeqCst),
        0,
        "the racer never got a byte"
    );

    // Left alone, the same connection works again.
    let s = connect_sql(&p).await.unwrap();
    assert_select_one(&s).await;
    s.close().await.unwrap();
    assert_eq!(common::listening_ports(), [0u16; 0]);
    tunnel.close().await;
}
