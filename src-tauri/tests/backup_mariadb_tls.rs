//! #977: the TLS arguments `backup::args` gives `mariadb-dump`, run by the real tools of
//! `scripts/test-tools.sh` (`mariadb114`: 11.4.10, Connector/C 3.4.9; `mariadb1011`: 10.11.7,
//! Connector/C 3.3) against the test MariaDB 11.4, which presents `server.pem` (the test CA,
//! not a system root; names `localhost` and `mariadb11`, not `127.0.0.1`).
//!
//! - `Require` without a CA file, direct: kept by the server's zero-configuration proof
//!   (`--ssl --ssl-verify-server-cert`), which 10.11 has not.
//! - `Require` without a CA file, through the SSH relay (the test sshd, the tool dialing a
//!   relay on 127.0.0.1): Connector/C treats 127.0.0.1 as local, TLS stays required.
//! - Why `VerifyFull` without a CA file stays refused for MariaDB tools: without one, 11.4
//!   accepts a certificate that names another host and chains to no system root once the
//!   server proves it, so the name check `VerifyFull` promises is not made; with a CA file
//!   the name is checked.
//!
//! What these tests cannot show: a server WITHOUT TLS refused (the test MariaDB always offers
//! it; `args` unit tests and the Connector/C source cover that), and a login that cannot
//! prove the certificate (another plugin, an empty password): refused by the tool, not run.
mod common;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, ssh_addr, ssl, tls_file, tools_dir};
use tablemax_lib::backup::args::{self, ArgsInput, Endpoint, PinnedTls};
use tablemax_lib::backup::{BackupRequest, ServerVersion, ToolKind, tools};
use tablemax_lib::driver::tls::{SslConfig, SslMode, TlsState};
use tablemax_lib::driver::{self, ConnectParams, DriverKind};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, SshTunnel, open_tunnel};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// Bound on one run of the tool (a schema-only dump of the test database).
const RUN_BOUND: Duration = Duration::from_secs(60);

fn maria_url() -> String {
    mysql_urls()
        .into_iter()
        .nth(1)
        .expect("TABLEMAX_TEST_MYSQL_URLS lists MySQL then MariaDB")
}

fn tool(family: &str) -> PathBuf {
    let path = tools_dir().join(family).join("bin").join("mariadb-dump");
    assert!(
        path.is_file(),
        "{} is missing: run `scripts/test-tools.sh` (`pnpm test:rust` does it)",
        path.display()
    );
    path
}

/// The test MariaDB's version, as the app reads it from a session.
async fn server(p: &ConnectParams) -> ServerVersion {
    let mut p = p.clone();
    p.ssl = ssl(SslMode::Disable, None);
    let s = driver::connect(&p).await.unwrap().sql().unwrap().clone();
    let text = s.server_version();
    s.close().await.unwrap();
    let v = tools::parse_server(DriverKind::MariaDb, &text).unwrap();
    assert!(v.version.major == 11 && v.version.minor >= 4, "{text}");
    v
}

fn schema_only() -> BackupRequest {
    serde_json::from_value(serde_json::json!({
        "database": null,
        "content": "schemaOnly",
        "format": "plain",
        "toolId": null,
        "stamp": "20261220-101500",
    }))
    .unwrap()
}

struct Dump {
    _dir: TempDir,
    secret: PathBuf,
    output: PathBuf,
}

/// A private folder with the password file (the format the job writes) and the output path.
fn dump_files(password: &str) -> Dump {
    let dir = tempfile::tempdir().unwrap();
    let secret = dir.path().join("cred");
    std::fs::write(
        &secret,
        tablemax_lib::backup::child::mysql_option_file(password).unwrap(),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let output = dir.path().join("out.sql");
    Dump {
        _dir: dir,
        secret,
        output,
    }
}

/// The arguments `args` builds for `tool` (its real `--version`), or its refusal.
fn build(
    tool: &Path,
    server: &ServerVersion,
    endpoint: &Endpoint,
    p: &ConnectParams,
    tls: &SslConfig,
    files: &Dump,
) -> Result<Vec<OsString>, String> {
    let out = std::process::Command::new(tool)
        .arg("--version")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .unwrap();
    let (kind, flavor, version) =
        tools::parse_tool_version(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(kind, ToolKind::MariadbDump);
    let request = schema_only();
    let input = ArgsInput {
        tool: kind,
        tool_flavor: flavor,
        tool_version: version,
        server,
        endpoint,
        user: &p.user,
        database: p.database.as_deref().unwrap(),
        ssl: PinnedTls::new(tls, TlsState::Verified),
        request: &request,
        secret_file: &files.secret,
        output: &files.output,
    };
    args::mysqldump_args(&input).map_err(|e| {
        assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        e.message
    })
}

/// Runs `tool` with `argv` the way the app does (empty environment), bounded. Ok: the dump
/// file's text; Err: the tool's stderr.
async fn run(tool: &Path, argv: &[OsString], files: &Dump) -> Result<String, String> {
    let child = tokio::process::Command::new(tool)
        .args(argv)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(RUN_BOUND, child)
        .await
        .expect("mariadb-dump did not finish in time")
        .unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let text = std::fs::read_to_string(&files.output).unwrap();
    assert!(text.contains("MariaDB dump"), "{text}");
    Ok(text)
}

fn direct(host: &str, p: &ConnectParams) -> Endpoint {
    Endpoint {
        host: host.into(),
        port: p.port,
        relay: None,
    }
}

#[tokio::test]
async fn require_without_a_ca_direct_is_kept_by_the_servers_proof() {
    let p = params_from_url(&maria_url(), DriverKind::MariaDb);
    let server = server(&p).await;
    let files = dump_files(p.password.as_deref().unwrap());
    let require = ssl(SslMode::Require, None);
    // `localhost` over TCP is not "local" for Connector/C on Unix: the chain and the name are
    // checked, the chain fails (the test CA is no system root), the proof passes.
    let endpoint = direct("localhost", &p);
    let argv = build(&tool("mariadb114"), &server, &endpoint, &p, &require, &files).unwrap();
    let shown: Vec<_> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(shown.contains(&"--ssl-verify-server-cert".to_string()), "{shown:?}");
    assert!(!shown.iter().any(|a| a.starts_with("--ssl-ca")), "{shown:?}");
    run(&tool("mariadb114"), &argv, &files).await.unwrap();

    // 10.11 is refused by `args`, and rightly: the same arguments fail with it (no proof).
    let refused = build(&tool("mariadb1011"), &server, &endpoint, &p, &require, &files);
    assert!(refused.unwrap_err().contains("mariadb-dump 11.4 or later"));
    let e = run(&tool("mariadb1011"), &argv, &files).await.unwrap_err();
    assert!(e.to_lowercase().contains("certificate"), "{e}");
}

/// A test-side relay on 127.0.0.1 that forwards one connection over the SSH tunnel, as the
/// job's relay will (the app's `OneShot` serves this process only, not a child tool).
async fn relay(tunnel: Arc<SshTunnel>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut local, _) = listener.accept().await.unwrap();
        let mut remote = tunnel.open_stream().await.unwrap();
        let _ = tokio::io::copy_bidirectional(&mut local, &mut remote).await;
    });
    addr
}

async fn tunnel_to_mariadb(dir: &TempDir) -> Arc<SshTunnel> {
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
    match open_tunnel(&target, "mariadb11", 3306, &policy(None)).await {
        Ok(t) => t,
        Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
            open_tunnel(&target, "mariadb11", 3306, &policy(Some(e.message)))
                .await
                .unwrap()
        }
        Err(e) => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn require_without_a_ca_through_the_ssh_relay() {
    let p = params_from_url(&maria_url(), DriverKind::MariaDb);
    let server = server(&p).await;
    let files = dump_files(p.password.as_deref().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let tunnel = tunnel_to_mariadb(&dir).await;
    let endpoint = Endpoint {
        host: "mariadb11".into(),
        port: 3306,
        relay: Some(relay(tunnel.clone()).await),
    };
    let require = ssl(SslMode::Require, None);
    let argv = build(&tool("mariadb114"), &server, &endpoint, &p, &require, &files).unwrap();
    let shown: Vec<_> = argv.iter().map(|a| a.to_string_lossy().into_owned()).collect();
    assert!(shown.contains(&"--host=127.0.0.1".to_string()), "{shown:?}");
    assert!(shown.contains(&"--ssl-verify-server-cert".to_string()), "{shown:?}");
    run(&tool("mariadb114"), &argv, &files).await.unwrap();
    // 10.11 through SSH: refused by `args`.
    let refused = build(&tool("mariadb1011"), &server, &endpoint, &p, &require, &files);
    assert!(refused.is_err());
}

/// The evidence behind keeping `VerifyFull` without a CA file refused for MariaDB tools.
#[tokio::test]
async fn without_a_ca_mariadb_dump_checks_no_name() {
    let p = params_from_url(&maria_url(), DriverKind::MariaDb);
    let server = server(&p).await;
    let files = dump_files(p.password.as_deref().unwrap());
    let maria = tool("mariadb114");
    // `127.1` is 127.0.0.1 for the resolver but not for Connector/C's "local" list, and the
    // certificate does not name it: the name check fails, the chain check fails, the
    // server's proof is enough. `--ssl-verify-server-cert` without a CA is not `VerifyFull`.
    let other_name = direct("127.1", &p);
    let argv = build(&maria, &server, &other_name, &p, &ssl(SslMode::Require, None), &files).unwrap();
    run(&maria, &argv, &files).await.unwrap();
    let refused = build(&maria, &server, &other_name, &p, &ssl(SslMode::VerifyFull, None), &files);
    assert!(refused.unwrap_err().contains("set a CA certificate file"));

    // With a CA file the name is checked: refused for `127.1`, run for `localhost`.
    let verify = ssl(SslMode::VerifyFull, Some("ca.pem"));
    let argv = build(&maria, &server, &other_name, &p, &verify, &files).unwrap();
    let ca = format!("--ssl-ca={}", tls_file("ca.pem"));
    assert!(argv.iter().any(|a| a.to_string_lossy() == ca), "{argv:?}");
    let e = run(&maria, &argv, &files).await.unwrap_err();
    assert!(e.contains("Hostname verification failed"), "{e}");
    let argv = build(&maria, &server, &direct("localhost", &p), &p, &verify, &files).unwrap();
    run(&maria, &argv, &files).await.unwrap();
    // A CA that did not sign the certificate: refused, proof or not.
    let foreign = ssl(SslMode::VerifyFull, Some("foreign-ca.pem"));
    let argv = build(&maria, &server, &direct("localhost", &p), &p, &foreign, &files).unwrap();
    run(&maria, &argv, &files).await.unwrap_err();
}
