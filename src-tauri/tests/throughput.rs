//! Workspace throughput (#112) against the test databases, direct connections: the
//! drivers count the bytes of the browse connection, the SQL sessions and the cancel
//! requests (PostgreSQL on its own stream, MySQL / MariaDB through a one-shot relay per
//! connection). Over SSH: `manager_ssh.rs`.
//! Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.
mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls};
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::manager::{ExecEvent, SessionManager};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::traffic::{Throughput, Totals};

const WAIT: Duration = Duration::from_secs(15);

/// Size of the value each query brings back.
const BIG: u64 = 300_000;

fn manager(dir: &tempfile::TempDir) -> SessionManager {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        known_hosts,
    )
}

fn config(url: &str, kind: DriverKind) -> (ConnectionConfig, Option<String>) {
    let p = params_from_url(url, kind);
    let cfg = ConnectionConfig {
        id: String::new(),
        name: format!("{kind:?}"),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: p.host,
        port: p.port,
        user: p.user,
        database: p.database,
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    (cfg, p.password)
}

/// Runs `sql` on the SQL session `sid`; panics on a failed statement.
async fn run(mgr: &SessionManager, sid: &str, sql: &str) {
    let failed: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let failed = failed.clone();
        move |e: ExecEvent| {
            if let ExecEvent::StatementFailed { error, .. } = &e {
                failed.lock().unwrap().push(error.message.clone());
            }
        }
    };
    mgr.execute_batch(sid, vec![sql.into()], false, sink)
        .await
        .unwrap();
    assert!(failed.lock().unwrap().is_empty(), "{:?}", failed.lock().unwrap());
}

/// Runs `sleep_sql` on `sid` and cancels it: the counted connection paths keep cancel
/// working (PostgreSQL `cancel_query_raw`, MySQL `KILL QUERY` through its own relay).
async fn assert_cancels(mgr: &Arc<SessionManager>, sid: &str, sleep_sql: &str) {
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let started = Arc::new(tokio::sync::Notify::new());
    let sink = {
        let (events, started) = (events.clone(), started.clone());
        move |e: ExecEvent| {
            let s = match &e {
                ExecEvent::StatementStarted { index } => format!("started{index}"),
                ExecEvent::StatementFinished { index, .. } => format!("finished{index}"),
                ExecEvent::StatementFailed { index, error, .. } => {
                    format!("failed{index}:{:?}", error.kind)
                }
                ExecEvent::BatchFinished { cancelled } => format!("batch:{cancelled}"),
            };
            if s == "started0" {
                started.notify_one();
            }
            events.lock().unwrap().push(s);
        }
    };
    let (m, s, q) = (mgr.clone(), sid.to_string(), sleep_sql.to_string());
    let batch = tokio::spawn(async move { m.execute_batch(&s, vec![q], false, sink).await });
    tokio::time::timeout(WAIT, started.notified())
        .await
        .expect("statement never started");
    // The statement may not have reached the server yet when the cancel arrives (a busy
    // machine): ask again until the batch ends, within a deadline, instead of guessing a delay.
    let deadline = tokio::time::Instant::now() + WAIT;
    while !batch.is_finished() {
        assert!(tokio::time::Instant::now() < deadline, "batch did not stop");
        tokio::time::timeout(WAIT, mgr.cancel(sid))
            .await
            .expect("cancel timed out")
            .unwrap();
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    batch.await.unwrap().unwrap();
    assert_eq!(*events.lock().unwrap(), ["started0", "failed0:Cancelled", "batch:true"]);
}

/// One reading of the workspace traffic on a synthetic clock: the counted totals just
/// before and just after the call, and the rate it returned.
struct Reading {
    before: Totals,
    after: Totals,
    rate: Option<Throughput>,
}

/// Samples the workspace rate at `base + at`. The window never sees the wall clock: the
/// test decides how much time "passed", so a busy machine cannot slide it.
fn sample(mgr: &SessionManager, id: &str, base: Instant, at: Duration) -> Reading {
    let before = mgr.workspace_traffic_totals(id).unwrap();
    let rate = mgr.workspace_throughput_at(id, base + at).unwrap();
    let after = mgr.workspace_traffic_totals(id).unwrap();
    Reading { before, after, rate }
}

/// The rate is the bytes counted since the reference sample over the span between them:
/// `rate * span` lies between what was counted from the reference's last totals to this
/// sample's first totals, and from the reference's first totals to this sample's last
/// (a byte of slack per second for the rounding of the rate).
#[track_caller]
fn assert_rate_matches_counts(what: &str, reference: &Reading, now: &Reading, span_s: u64) {
    let rate = now.rate.unwrap_or_else(|| panic!("{what}: a rate"));
    let check = |dir: &str, per_sec: u64, lo: u64, hi: u64| {
        let bytes = per_sec * span_s;
        assert!(
            bytes + span_s >= lo && bytes <= hi + span_s,
            "{what}: {dir} {per_sec}/s over {span_s} s is outside the counted {lo}..={hi} ({rate:?})"
        );
    };
    check(
        "read",
        rate.read_per_sec,
        now.before.read - reference.after.read,
        now.after.read - reference.before.read,
    );
    check(
        "written",
        rate.written_per_sec,
        now.before.written - reference.after.written,
        now.after.written - reference.before.written,
    );
}

/// What the status pill relies on, on a synthetic clock and the counted totals: a query that
/// brings `BIG` bytes back is counted (browse connection, then a SQL session's), the rate
/// is those counted bytes over the window, and it falls back to exactly what was moved
/// (0 when idle) once the window rolls past the traffic; then a cancel on the counted SQL
/// session.
async fn assert_counted(url: &str, kind: DriverKind, big_value_sql: &str, sleep_sql: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(manager(&dir));
    let (cfg, pw) = config(url, kind);
    let saved = mgr.save_connection(cfg, pw, None).await.unwrap();
    let ws = mgr.open_workspace(&saved.id, None, None, None).await.unwrap();
    assert!(ws.capabilities.throughput, "{kind:?}");
    let id = ws.workspace_id.as_str();
    let base = Instant::now();
    let sec = Duration::from_secs;

    let r0 = sample(&mgr, id, base, sec(0));
    assert_eq!(r0.rate, None, "{kind:?}: the first call only takes a reference");

    // Browse connection: BIG bytes come back, and something was sent to ask for them.
    mgr.browse(id).await.unwrap().execute(big_value_sql).await.unwrap();
    let r1 = sample(&mgr, id, base, sec(1));
    let moved_read = r1.after.read - r0.before.read;
    assert!(moved_read >= BIG, "{kind:?}: {moved_read} bytes counted, expected at least {BIG}");
    assert!(r1.after.written > r0.before.written, "{kind:?}: nothing counted as written");
    let rate = r1.rate.expect("a rate");
    assert!(rate.read_per_sec > 0 && rate.written_per_sec > 0, "{kind:?}: {rate:?}");
    assert_rate_matches_counts(&format!("{kind:?} browse"), &r0, &r1, 1);

    // A SQL session's connection is counted into the same workspace traffic. The reference
    // for the next rate is the sample taken once the session is open.
    let sid = mgr.open_sql_session(id).await.unwrap();
    let r2 = sample(&mgr, id, base, sec(3));
    run(&mgr, &sid, big_value_sql).await;
    let r3 = sample(&mgr, id, base, sec(5));
    let moved_read = r3.after.read - r2.before.read;
    assert!(moved_read >= BIG, "{kind:?} SQL session: {moved_read} bytes counted");
    assert!(r3.rate.expect("a rate").read_per_sec > 0, "{kind:?} SQL session");
    assert_rate_matches_counts(&format!("{kind:?} SQL session"), &r2, &r3, 2);

    // Idle: the window rolls past the query and the rate is what was counted since, which
    // is nothing: exactly 0 (a stray byte from the server would show in the counts and
    // bound the rate the same way).
    let r4 = sample(&mgr, id, base, sec(7));
    assert_rate_matches_counts(&format!("{kind:?} idle"), &r3, &r4, 2);
    if r4.after == r3.after {
        let idle = r4.rate.expect("a rate");
        assert_eq!((idle.read_per_sec, idle.written_per_sec), (0, 0), "{kind:?}");
    }

    assert_cancels(&mgr, &sid, sleep_sql).await;
    run(&mgr, &sid, "SELECT 1").await;
    mgr.close_workspace(id).await.unwrap();
}

#[tokio::test]
async fn postgres_direct_throughput() {
    for url in pg_urls() {
        assert_counted(
            &url,
            DriverKind::Postgres,
            &format!("SELECT repeat('x', {BIG})"),
            "SELECT pg_sleep(30)",
        )
        .await;
    }
}

#[tokio::test]
async fn mysql_and_mariadb_direct_throughput() {
    // URL order from `scripts/test-dbs.sh env`: MySQL 8 first, MariaDB 11 second.
    for (i, url) in mysql_urls().into_iter().enumerate() {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        assert_counted(
            &url,
            kind,
            &format!("SELECT REPEAT('x', {BIG})"),
            "SELECT SLEEP(30)",
        )
        .await;
    }
}

/// TLS on the counted PostgreSQL stream (`connect_raw`): the certificate is checked
/// against the connection's host, and a TLS failure keeps its own message.
#[tokio::test]
async fn postgres_verify_full_on_the_counted_stream() {
    use tablemax_lib::driver::tls::SslMode;
    use tablemax_lib::error::ErrorKind;
    for url in pg_urls() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let (mut cfg, pw) = config(&url, DriverKind::Postgres);
        cfg.host = "localhost".into();
        cfg.ssl = common::ssl(SslMode::VerifyFull, Some("ca.pem"));
        let saved = mgr.save_connection(cfg.clone(), pw.clone(), None).await.unwrap();
        let ws = mgr.open_workspace(&saved.id, None, None, None).await.unwrap();
        let sid = mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        run(&mgr, &sid, "SELECT 1").await;
        mgr.close_workspace(&ws.workspace_id).await.unwrap();

        // The test certificate has no IP:127.0.0.1 SAN.
        cfg.id.clear();
        cfg.host = "127.0.0.1".into();
        let saved = mgr.save_connection(cfg, pw, None).await.unwrap();
        let e = mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .expect_err("wrong name");
        assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
        assert_eq!(e.message, tablemax_lib::driver::tls::CERT_WRONG_HOST);
    }
}

/// MySQL TLS through the one-shot relay: verified against the connection's host, not the
/// relay's loopback address, and a wrong name still fails with the certificate error.
#[tokio::test]
async fn mysql_verify_full_through_the_relay() {
    use tablemax_lib::driver::tls::SslMode;
    use tablemax_lib::error::ErrorKind;
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(manager(&dir));
    let (mut cfg, pw) = config(&mysql_urls()[0], DriverKind::MySql);
    cfg.host = "localhost".into();
    cfg.ssl = common::ssl(SslMode::VerifyFull, Some("ca.pem"));
    let saved = mgr.save_connection(cfg.clone(), pw.clone(), None).await.unwrap();
    let ws = mgr.open_workspace(&saved.id, None, None, None).await.unwrap();
    let sid = mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    run(&mgr, &sid, "SELECT 1").await;
    mgr.close_workspace(&ws.workspace_id).await.unwrap();

    // The test certificate has no IP:127.0.0.1 SAN: a wrong name keeps failing with the
    // certificate error through the relay (and the case above passing shows the name
    // checked is the connection's host, not the relay's 127.0.0.1).
    cfg.id.clear();
    cfg.host = "127.0.0.1".into();
    let saved = mgr.save_connection(cfg, pw, None).await.unwrap();
    let e = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .expect_err("wrong name");
    assert_eq!(e.kind, ErrorKind::CertificateUntrusted, "{}", e.message);
    assert_eq!(e.message, tablemax_lib::driver::tls::CERT_WRONG_HOST);
}
