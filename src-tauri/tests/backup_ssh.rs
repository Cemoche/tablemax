//! Backups through the workspace's SSH tunnel (backup plan Task 8, #316), against the test
//! sshd (`TABLEMAX_TEST_SSH`), which reaches the databases as `pg16:5432`, `mysql8:3306` and
//! `mariadb11:3306`: names that only resolve on the sshd side, so a dump that works went
//! through the tunnel. The real test tools (`TABLEMAX_TEST_TOOLS_DIR`) dial the job's
//! loopback relay (`relay::ToolRelay`); the copies are restored by the test clients
//! straight to the servers and checked as in `backup_dump.rs`.
//!
//! The tests of this file run one at a time ([`SERIAL`]): each checks that no listening
//! port of this process is left behind, which another test's relay would disturb.

mod backup_support;
mod common;

use std::io::{Read, Write};
use std::time::Duration;

use backup_support::*;
use common::{mysql_urls, pg_urls, ssh_addr};
use tablemax_lib::backup::BackupFormat;
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::store::{ConnectionConfig, PasswordMode, SshAuth, SshSettings};

const SSH_USER: &str = "tunnel";
/// The documented fake password of the test sshd.
const SSH_PASSWORD: &str = "tunnel-pass";
/// Bound on one backup through the tunnel.
const BOUND: Duration = Duration::from_secs(180);

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `cfg` going through the test sshd (password in the keyring) to `host:port`.
fn via_ssh(mut cfg: ConnectionConfig, host: &str, port: u16) -> ConnectionConfig {
    let (ssh_host, ssh_port) = ssh_addr();
    cfg.host = host.into();
    cfg.port = port;
    cfg.ssh = Some(SshSettings {
        host: ssh_host,
        port: Some(ssh_port),
        user: Some(SSH_USER.into()),
        auth: SshAuth::Password,
        key_file: None,
        secret_mode: PasswordMode::Keyring,
    });
    cfg
}

/// Saves the connection with the hostile database password and the sshd's password, and
/// opens it, confirming the sshd's host key as the UI does when it is not known yet. Returns the workspace.
async fn open_ssh(fx: &Fx, cfg: ConnectionConfig) -> String {
    let saved = fx
        .mgr
        .save_connection(cfg, Some(PASSWORD.into()), Some(SSH_PASSWORD.into()))
        .await
        .unwrap();
    // The sshd's host key is confirmed the first time, as the UI does; known afterwards.
    let ws = match fx.mgr.open_workspace(&saved.id, None, None, None).await {
        Ok(info) => info.workspace_id,
        Err(e) => {
            assert_eq!(e.kind, ErrorKind::HostKeyUnknown, "{}", e.message);
            fx.mgr
                .open_workspace(&saved.id, None, None, Some(e.message))
                .await
                .unwrap()
                .workspace_id
        }
    };
    fx.secrets.reset();
    ws
}

/// The final event of `events`, within [`BOUND`].
async fn last(events: &mut Events) -> tablemax_lib::transfer::TransferEvent {
    tokio::time::timeout(BOUND, events.last())
        .await
        .expect("the backup through SSH ends in time")
}

#[cfg(target_os = "linux")]
fn listening() -> Vec<u16> {
    let mut ports = common::listening_ports();
    ports.sort_unstable();
    ports
}

#[cfg(not(target_os = "linux"))]
fn listening() -> Vec<u16> {
    Vec::new()
}

/// Waits (at most 2 s) until this process listens on exactly the ports of `idle` again.
async fn back_to(idle: &[u16]) {
    for _ in 0..200 {
        if listening() == idle {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(listening(), idle, "a listener of the job is left");
}

/// The relay's port while the job runs: the one listening port of this process that was not
/// there before (`None` once the job is over, or off Linux).
async fn relay_port(before: &[u16]) -> Option<u16> {
    for _ in 0..200 {
        if let Some(p) = listening().into_iter().find(|p| !before.contains(p)) {
            return Some(p);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    None
}

/// A PostgreSQL `SSLRequest`: a server answers it with one byte (`S` or `N`).
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];

/// What a connection to the relay's `port` gets after sending `SSL_REQUEST`, from this
/// process (`own`) or from another one (bash): `None` when it could not connect at all (the
/// job ended first: the probe proved nothing), else what came back (nothing, if the relay
/// dropped it unread).
fn probe(port: u16, own: bool) -> Option<Vec<u8>> {
    if own {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let _ = s.write_all(&SSL_REQUEST);
        let mut got = Vec::new();
        let _ = s.read_to_end(&mut got);
        return Some(got);
    }
    // Another process: bash's `/dev/tcp`, the request written as octal escapes; it says on
    // stderr whether it connected.
    let script = format!(
        "exec 3<>/dev/tcp/127.0.0.1/{port} || exit 7; echo connected >&2; printf '\\0\\0\\0\\010\\004\\322\\026\\057' >&3; timeout 5 cat <&3"
    );
    let out = std::process::Command::new("bash")
        .args(["-c", &script])
        .output()
        .expect("bash runs");
    String::from_utf8_lossy(&out.stderr)
        .contains("connected")
        .then_some(out.stdout)
}

#[tokio::test]
async fn pg_backup_through_ssh_round_trips() {
    let _serial = SERIAL.lock().await;
    let fx = fixture().await;
    let pg = Pg::new(&pg_urls()[0]);
    let account = pg.account("");
    // `VerifyFull` with the test CA: the tool checks `pg16` (`host=`) while it dials the
    // relay (`hostaddr=`), as the app's own connection did through the tunnel.
    let cfg = config(
        DriverKind::Postgres,
        "pg16",
        "5432",
        &account.name,
        common::ssl(SslMode::VerifyFull, Some("ca.pem")),
    );
    let ws = open_ssh(&fx, via_ssh(cfg, "pg16", 5432)).await;
    let idle = listening();
    let target = fx.out(&format!("{}.dump", account.name));
    let mut events = backup(&fx, &ws, request(BackupFormat::Custom), &target).await;
    // While it runs, a connection to the relay that is not the tool's is dropped unread:
    // from another process, and from this very process (the app).
    let port = relay_port(&idle).await;
    // On Linux the relay is seen (its listening port is read from /proc): the probe runs.
    assert!(port.is_some() || !cfg!(target_os = "linux"), "the job's relay is not listening");
    if let Some(port) = port {
        for own in [false, true] {
            let got = tokio::task::spawn_blocking(move || probe(port, own)).await.unwrap();
            let got = got.unwrap_or_else(|| panic!("own={own}: the probe did not connect"));
            assert!(got.is_empty(), "own={own}: the server answered through the relay: {got:?}");
        }
    }
    let (bytes, _) = finished(last(&mut events).await);
    assert_eq!(bytes, std::fs::metadata(&target).unwrap().len());
    assert_owner_only(&target);
    fx.no_cred_left();
    // Nothing of the job listens any more.
    back_to(&idle).await;
    pg.restore_custom(&account.restore_db(), &target);
    check_pg_copy(&pg, &account.restore_db());
}

#[tokio::test]
async fn mysql_backup_through_ssh_round_trips() {
    let _serial = SERIAL.lock().await;
    let fx = fixture().await;
    let urls = mysql_urls();
    for (url, kind, host) in [
        (&urls[0], DriverKind::MySql, "mysql8"),
        (&urls[1], DriverKind::MariaDb, "mariadb11"),
    ] {
        let my = My::new(url);
        let account = my.account("");
        let cfg = config(kind, host, "3306", &account.name, my.ssl());
        let ws = open_ssh(&fx, via_ssh(cfg, host, 3306)).await;
        let idle = listening();
        let target = fx.out(&format!("{}.sql", account.name));
        let mut events = backup(&fx, &ws, request(BackupFormat::Plain), &target).await;
        let (bytes, _) = finished(last(&mut events).await);
        assert_eq!(bytes, std::fs::metadata(&target).unwrap().len(), "{host}");
        fx.no_cred_left();
        back_to(&idle).await;
        let mut dump = Vec::new();
        std::fs::File::open(&target).unwrap().read_to_end(&mut dump).unwrap();
        let program = if my.mariadb {
            tool(2, "mariadb")
        } else {
            tool(1, "mysql")
        };
        client(
            &program,
            &[
                "--protocol=TCP",
                "-h",
                &my.host,
                "-P",
                &my.port,
                "-u",
                &my.user,
                "--default-character-set=utf8mb4",
                "-D",
                &account.restore_db(),
            ],
            &[("MYSQL_PWD", my.password.as_str())],
            &dump,
        );
        check_my_copy(&my, &account.restore_db());
    }
}

/// A dump the server refuses through the tunnel (the account's password changed after the
/// workspace opened): `Auth` from the tool's own message (the relay saw nothing wrong), and
/// nothing left behind: no part, no password file, no listener.
#[tokio::test]
async fn refused_password_through_ssh_is_auth_and_leaves_nothing() {
    let _serial = SERIAL.lock().await;
    let fx = fixture().await;
    let pg = Pg::new(&pg_urls()[0]);
    let account = pg.account("");
    let cfg = config(DriverKind::Postgres, "pg16", "5432", &account.name, SslConfig::default());
    let ws = open_ssh(&fx, via_ssh(cfg, "pg16", 5432)).await;
    pg.sql("postgres", &format!("ALTER ROLE {} PASSWORD 'tablemax';\n", account.name));
    let idle = listening();
    let mut events = backup(&fx, &ws, request(BackupFormat::Custom), &fx.out("refused.dump")).await;
    match last(&mut events).await {
        tablemax_lib::transfer::TransferEvent::Failed { error, .. } => {
            assert_eq!(error.kind, ErrorKind::Auth, "{}", error.message);
        }
        other => panic!("{other:?}"),
    }
    assert!(fx.out_files().is_empty(), "{:?}", fx.out_files());
    fx.no_cred_left();
    back_to(&idle).await;
}
