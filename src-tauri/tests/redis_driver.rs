//! Redis driver integration tests: against the test server (`TABLEMAX_TEST_REDIS_URLS`,
//! user `default`; `TABLEMAX_TEST_REDIS_READER_URL`, ACL user `reader`;
//! `TABLEMAX_TEST_REDIS_TLS_URL`, its TLS port), which the test sshd reaches as
//! `redis7:6379` (plain) and `redis7:6380` (TLS); and against fake servers on loopback
//! (another protocol, hostile replies, silence), which need no stack. The driver is called
//! with the `redis` flag on, whatever `TABLEMAX_EXPERIMENTAL` says.
mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{redis_params, redis_reader_url, redis_tls_url, redis_urls, ssl};
use redis::aio::MultiplexedConnection;
use tablemax_lib::driver::keyvalue::KeyValueSession;
use tablemax_lib::driver::redis::RedisSession;
use tablemax_lib::driver::redis::stream::{CLOSED_ON_PLAIN, NO_TLS_ANSWER, RESP_LIMITS, Violation};
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{
    self, AnySession, ConnectParams, DriverKind, ObjectRef, RowCount, SessionBase,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::flags::AppFlags;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn connect(p: &ConnectParams) -> AppResult<Arc<dyn KeyValueSession>> {
    let flags = AppFlags {
        redis: true,
        ..AppFlags::default()
    };
    let s = driver::connect_with(p, flags).await?;
    assert!(matches!(s, AnySession::KeyValue(_)));
    Ok(s.key_value()?.clone())
}

/// A connection of the test itself (redis-rs, no response timeout: another test may
/// pause the server for a while).
async fn admin() -> MultiplexedConnection {
    let config = redis::AsyncConnectionConfig::new()
        .set_response_timeout(None)
        .set_connection_timeout(None);
    redis::Client::open(redis_urls()[0].as_str())
        .unwrap()
        .get_multiplexed_async_connection_with_config(&config)
        .await
        .unwrap()
}

async fn run(con: &mut MultiplexedConnection, args: &[&[u8]]) -> redis::Value {
    let mut c = redis::cmd(std::str::from_utf8(args[0]).unwrap());
    for a in &args[1..] {
        c.arg(*a);
    }
    c.query_async(con).await.unwrap()
}

/// A unique key prefix for one test (`tmx:<uuid>:`).
fn prefix() -> String {
    format!("tmx:{}:", uuid::Uuid::new_v4().simple())
}

fn key(schema: &str, name: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(schema.into()),
        name: name.into(),
    }
}

fn schemas(n: u32) -> Vec<String> {
    (0..n).map(|i| format!("db{i}")).collect()
}

#[tokio::test]
async fn connects_and_reports_version() {
    for url in redis_urls() {
        let s = connect(&redis_params(&url)).await.unwrap();
        assert!(
            s.server_version().starts_with("Redis 7."),
            "{}",
            s.server_version()
        );
        assert!(!s.is_lost());
        s.close().await.unwrap();
        assert!(s.is_lost());
    }
}

#[tokio::test]
async fn lists_databases_as_schemas() {
    for url in redis_urls() {
        let s = connect(&redis_params(&url)).await.unwrap();
        assert_eq!(s.list_schemas().await.unwrap(), schemas(16));
        assert_eq!(s.list_databases().await.unwrap(), schemas(16));
        assert!(s.list_objects(Some("db3")).await.unwrap().is_empty());
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn count_rows_per_type() {
    for url in redis_urls() {
        let mut con = admin().await;
        let p = prefix();
        let k = |name: &str| format!("{p}{name}");
        let (string, hash, list, set, zset, stream) =
            (k("s"), k("h"), k("l"), k("set"), k("z"), k("x"));
        // In database 2, so the SELECT of each call matters.
        run(&mut con, &[b"SELECT", b"2"]).await;
        run(&mut con, &[b"SET", string.as_bytes(), b"hello"]).await;
        run(
            &mut con,
            &[b"HSET", hash.as_bytes(), b"a", b"1", b"b", b"2", b"c", b"3"],
        )
        .await;
        run(
            &mut con,
            &[b"RPUSH", list.as_bytes(), b"1", b"2", b"3", b"4"],
        )
        .await;
        run(&mut con, &[b"SADD", set.as_bytes(), b"a", b"b"]).await;
        run(
            &mut con,
            &[b"ZADD", zset.as_bytes(), b"1", b"a", b"2", b"b", b"3", b"c"],
        )
        .await;
        run(&mut con, &[b"XADD", stream.as_bytes(), b"*", b"f", b"v"]).await;
        run(&mut con, &[b"XADD", stream.as_bytes(), b"*", b"f", b"w"]).await;

        let s = connect(&redis_params(&url)).await.unwrap();
        for (name, n) in [
            (&string, 5),
            (&hash, 3),
            (&list, 4),
            (&set, 2),
            (&zset, 3),
            (&stream, 2),
        ] {
            let count = s.count_rows(&key("db2", name), 0).await.unwrap();
            assert_eq!(count, RowCount::Exact(n), "{name}");
        }
        let missing = s
            .count_rows(&key("db2", &k("missing")), 0)
            .await
            .unwrap_err();
        assert_eq!(missing.kind, ErrorKind::NotFound);
        // The same key in another database is not there.
        let elsewhere = s.count_rows(&key("db0", &string), 0).await.unwrap_err();
        assert_eq!(elsewhere.kind, ErrorKind::NotFound);
        let out_of_range = s.count_rows(&key("db16", &string), 0).await.unwrap_err();
        assert_eq!(
            out_of_range.kind,
            ErrorKind::Invalid,
            "{}",
            out_of_range.message
        );
        assert!(!s.is_lost());
        s.close().await.unwrap();

        let keys = [&string, &hash, &list, &set, &zset, &stream];
        let mut del: Vec<&[u8]> = vec![b"DEL".as_slice()];
        del.extend(keys.iter().map(|k| k.as_bytes()));
        run(&mut con, &del).await;
    }
}

#[tokio::test]
async fn wrong_password_is_auth_error() {
    for url in redis_urls() {
        let mut p = redis_params(&url);
        p.password = Some("not-the-password-x9".into());
        let e = connect(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(!e.message.contains("not-the-password-x9"), "{}", e.message);
        assert!(!e.message.contains("AUTH"), "{}", e.message);
        // With an ACL user name too.
        p.user = "reader".into();
        let e = connect(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(!e.message.contains("not-the-password-x9"), "{}", e.message);
    }
}

#[tokio::test]
async fn no_password_when_required_is_auth_error() {
    for url in redis_urls() {
        let mut p = redis_params(&url);
        p.password = None;
        let e = connect(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(e.message.contains("requires a password"), "{}", e.message);
        // The same on another database: the refused SELECT says it.
        p.database = Some("3".into());
        let e = connect(&p).await.err().unwrap();
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
    }
}

/// `reader` may not run `CONFIG` nor `INFO` (`-@dangerous`): the version comes from
/// `HELLO`, the databases are the default 16, and reading keys works.
#[tokio::test]
async fn acl_reader_connects_and_degrades() {
    let mut con = admin().await;
    let k = format!("{}r", prefix());
    run(&mut con, &[b"RPUSH", k.as_bytes(), b"a", b"b"]).await;
    let s = connect(&redis_params(&redis_reader_url())).await.unwrap();
    assert!(
        s.server_version().starts_with("Redis 7."),
        "{}",
        s.server_version()
    );
    assert_eq!(s.list_schemas().await.unwrap(), schemas(16));
    assert_eq!(
        s.count_rows(&key("db0", &k), 0).await.unwrap(),
        RowCount::Exact(2)
    );
    s.close().await.unwrap();
    run(&mut con, &[b"DEL", k.as_bytes()]).await;
}

fn tls_params(host: &str, mode: SslMode, ca: Option<&str>) -> ConnectParams {
    let mut p = redis_params(&redis_tls_url());
    p.host = host.into();
    p.ssl = ssl(mode, ca);
    p
}

#[tokio::test]
async fn tls_verify_full_with_ca_file() {
    let s = connect(&tls_params(
        "localhost",
        SslMode::VerifyFull,
        Some("ca.pem"),
    ))
    .await
    .unwrap();
    assert!(s.server_version().starts_with("Redis 7."));
    assert_eq!(s.list_schemas().await.unwrap().len(), 16);
    s.close().await.unwrap();
}

#[tokio::test]
async fn tls_verify_full_without_ca_fails() {
    let e = connect(&tls_params("localhost", SslMode::VerifyFull, None))
        .await
        .err()
        .unwrap();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(e.message.contains("certificate"), "{}", e.message);
    // A CA that did not sign the server's certificate either.
    let e = connect(&tls_params(
        "localhost",
        SslMode::VerifyFull,
        Some("foreign-ca.pem"),
    ))
    .await
    .err()
    .unwrap();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
}

#[tokio::test]
async fn tls_require_accepts_unknown_ca() {
    let s = connect(&tls_params("127.0.0.1", SslMode::Require, None))
        .await
        .unwrap();
    assert!(s.server_version().starts_with("Redis 7."));
    s.close().await.unwrap();
}

/// `127.0.0.1` is not in the certificate's names: `VerifyCa` checks the chain only,
/// `VerifyFull` the name too.
#[tokio::test]
async fn tls_verify_ca_ignores_the_name() {
    let s = connect(&tls_params("127.0.0.1", SslMode::VerifyCa, Some("ca.pem")))
        .await
        .unwrap();
    s.close().await.unwrap();
    let e = connect(&tls_params(
        "127.0.0.1",
        SslMode::VerifyFull,
        Some("ca.pem"),
    ))
    .await
    .err()
    .unwrap();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    let e = connect(&tls_params(
        "127.0.0.1",
        SslMode::VerifyCa,
        Some("foreign-ca.pem"),
    ))
    .await
    .err()
    .unwrap();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
}

#[tokio::test]
async fn tls_client_to_plain_port_is_explained() {
    for url in redis_urls() {
        let mut p = redis_params(&url);
        p.ssl = ssl(SslMode::Require, None);
        let start = Instant::now();
        let e = connect(&p).await.err().unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, NO_TLS_ANSWER)
        );
        assert!(start.elapsed() < Duration::from_secs(12));
    }
}

#[tokio::test]
async fn plain_client_to_tls_port_is_explained() {
    let mut p = redis_params(&redis_tls_url());
    p.ssl = ssl(SslMode::Disable, None);
    let e = connect(&p).await.err().unwrap();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Connection, CLOSED_ON_PLAIN)
    );
}

/// A call on a database the server refuses never runs on the database the connection
/// used last: the reviewer's repro (`UNLINK` sent after a refused `SELECT 99` deleted the
/// key of database 0).
#[tokio::test]
async fn a_refused_select_never_runs_the_call_elsewhere() {
    let url = redis_urls().remove(0);
    let mut con = admin().await;
    let victim = format!("{}victim", prefix());
    run(&mut con, &[b"SET", victim.as_bytes(), b"keep me"]).await;
    let s = RedisSession::connect(&redis_params(&url)).await.unwrap();
    // The connection is on database 0.
    let mut exists = redis::cmd("EXISTS");
    exists.arg(victim.as_bytes());
    assert_eq!(
        s.pipeline(0, &[exists]).await.unwrap(),
        [redis::Value::Int(1)]
    );
    let mut unlink = redis::cmd("UNLINK");
    unlink.arg(victim.as_bytes());
    for _ in 0..2 {
        let e = s
            .pipeline(99, std::slice::from_ref(&unlink))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(
            e.message.contains("database 99 does not exist"),
            "{}",
            e.message
        );
    }
    let still = run(&mut con, &[b"EXISTS", victim.as_bytes()]).await;
    assert_eq!(
        still,
        redis::Value::Int(1),
        "the key of database 0 is still there"
    );
    assert!(!s.is_lost());
    s.close().await.unwrap();
    run(&mut con, &[b"DEL", victim.as_bytes()]).await;
}

#[tokio::test]
async fn lib_name_is_tablemax() {
    let s = connect(&redis_params(&redis_urls()[0])).await.unwrap();
    let mut con = admin().await;
    let list = match run(&mut con, &[b"CLIENT", b"LIST"]).await {
        redis::Value::BulkString(b) => String::from_utf8(b).unwrap(),
        redis::Value::VerbatimString { text, .. } => text,
        other => panic!("{other:?}"),
    };
    assert!(list.contains("lib-name=TableMax"), "{list}");
    s.close().await.unwrap();
}

/// Redis cannot interrupt a command: a cancel closes the connection. A server paused by
/// `CLIENT PAUSE` holds the session's call; the cancel returns it at once.
#[tokio::test]
async fn cancel_returns_and_marks_lost() {
    let url = redis_urls().remove(0);
    let s = connect(&redis_params(&url)).await.unwrap();
    let mut con = admin().await;
    run(&mut con, &[b"CLIENT", b"PAUSE", b"3000", b"ALL"]).await;
    let paused = Instant::now();
    let busy = {
        let s = s.clone();
        tokio::spawn(async move { s.count_rows(&key("db0", "tmx:paused"), 0).await })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!busy.is_finished(), "the server is paused");
    let start = Instant::now();
    s.canceller().cancel().await.unwrap();
    let e = busy.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    assert!(
        start.elapsed() < Duration::from_millis(500),
        "{:?}",
        start.elapsed()
    );
    assert!(s.is_lost());
    // After the pause a new session works.
    tokio::time::sleep(Duration::from_millis(3200).saturating_sub(paused.elapsed())).await;
    let again = connect(&redis_params(&url)).await.unwrap();
    assert!(again.server_version().starts_with("Redis 7."));
    again.close().await.unwrap();
}

/// The SSH tunnel test runs alone in a child process of this test binary: the fake
/// servers of the other tests listen on loopback, and it proves that nothing does.
#[cfg(target_os = "linux")]
#[test]
fn through_ssh_tunnel() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "through_ssh_tunnel_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "through_ssh_tunnel_child failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "run by through_ssh_tunnel in a child process of its own"]
async fn through_ssh_tunnel_child() {
    use common::ssh_addr;
    use tablemax_lib::ssh::known_hosts::KnownHosts;
    use tablemax_lib::ssh::tunnel::{HostKeyPolicy, SshAuthMaterial, SshTarget, open_tunnel};
    let pid = std::process::id();
    let none: [u16; 0] = [];
    assert_eq!(common::listening_ports_of(pid), none);
    let (host, port) = ssh_addr();
    let target = SshTarget {
        host,
        port,
        user: "tunnel".into(),
        auth: SshAuthMaterial::Password("tunnel-pass".into()),
        host_keys: Default::default(),
    };
    let dir = tempfile::tempdir().unwrap();
    let policy = |accept| HostKeyPolicy {
        known_hosts: KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
        accept_fingerprint: accept,
    };
    let trusted = |redis_port: u16| {
        let policy = &policy;
        let target = &target;
        async move {
            match open_tunnel(target, "redis7", redis_port, &policy(None)).await {
                Err(e) if e.kind == ErrorKind::HostKeyUnknown => {
                    open_tunnel(target, "redis7", redis_port, &policy(Some(e.message)))
                        .await
                        .unwrap()
                }
                other => other.unwrap(),
            }
        }
    };
    let plain = trusted(6379).await;
    let tls = trusted(6380).await;
    assert_eq!(
        common::listening_ports_of(pid),
        none,
        "an open tunnel listens nowhere"
    );

    // Plain, through the tunnel.
    let mut p = redis_params(&redis_urls()[0]);
    p.host = "redis7".into();
    p.port = 6379;
    p.tunnel = Some(plain.clone());
    let s = connect(&p).await.unwrap();
    assert_eq!(s.list_schemas().await.unwrap().len(), 16);
    // TLS, VerifyFull on the name the SSH server sees.
    let mut p = redis_params(&redis_tls_url());
    p.host = "redis7".into();
    p.port = 6380;
    p.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
    p.tunnel = Some(tls.clone());
    let t = connect(&p).await.unwrap();
    assert!(t.server_version().starts_with("Redis 7."));
    assert_eq!(common::listening_ports_of(pid), none, "sessions are up");
    assert!(
        plain.traffic().totals().read > 0,
        "the bytes went through the tunnel"
    );

    // A cancel and a new session on the same tunnel.
    s.canceller().cancel().await.unwrap();
    assert!(s.is_lost());
    let mut p = redis_params(&redis_urls()[0]);
    p.host = "redis7".into();
    p.port = 6379;
    p.tunnel = Some(plain.clone());
    let again = connect(&p).await.unwrap();
    assert_eq!(again.list_databases().await.unwrap().len(), 16);
    assert_eq!(
        common::listening_ports_of(pid),
        none,
        "after a cancel and a reconnect"
    );

    for session in [again, t] {
        session.close().await.unwrap();
    }
    plain.close().await;
    tls.close().await;
    assert_eq!(common::listening_ports_of(pid), none);
}

// ---------------------------------------------------------------------------------------
// Fake servers: no Redis needed.
// ---------------------------------------------------------------------------------------

/// What a fake server does with its one connection.
#[derive(Clone, Copy, Debug)]
enum Fake {
    /// Sends these bytes as soon as it accepts (a banner), then reads on.
    Banner(&'static [u8]),
    /// Answers the first bytes it reads with these, then reads on.
    Reply(&'static [u8]),
    /// Reads and never answers.
    Silent,
    /// Answers `HELLO` like a Redis Cluster node, every other command `+OK`.
    ClusterNode,
}

/// A fake server on loopback for one connection. Returns the params to reach it (user
/// `default`, password `pw-fake`, database 0, TLS off) and what it received.
async fn fake(script: Fake) -> (ConnectParams, tokio::task::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut got = Vec::new();
        if let Fake::Banner(b) = script {
            let _ = socket.write_all(b).await;
        }
        let mut buf = [0u8; 4096];
        let (mut answered, mut handshake, mut hello) = (false, false, false);
        loop {
            match tokio::time::timeout(Duration::from_secs(15), socket.read(&mut buf)).await {
                Ok(Ok(n)) if n > 0 => got.extend_from_slice(&buf[..n]),
                _ => return got,
            }
            let out: Vec<u8> = match script {
                Fake::Reply(b) if !answered => {
                    answered = true;
                    b.to_vec()
                }
                Fake::ClusterNode => {
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let mut out = Vec::new();
                    // The handshake pipeline (`AUTH`, two `CLIENT SETINFO`) is whole once
                    // the value after `LIB-VER` has arrived.
                    let ver = text
                        .find("LIB-VER")
                        .map(|at| text[at..].matches("\r\n").count());
                    if !handshake && ver.is_some_and(|lines| lines >= 3) {
                        handshake = true;
                        out.extend_from_slice(b"+OK\r\n+OK\r\n+OK\r\n");
                    }
                    if !hello && text.contains("HELLO\r\n") {
                        hello = true;
                        out.extend_from_slice(
                            b"*4\r\n$7\r\nversion\r\n$5\r\n7.4.1\r\n$4\r\nmode\r\n$7\r\ncluster\r\n",
                        );
                    }
                    out
                }
                _ => Vec::new(),
            };
            if !out.is_empty() {
                let _ = socket.write_all(&out).await;
            }
        }
    });
    let url = format!("redis://default:pw-fake@127.0.0.1:{port}/0");
    (redis_params(&url), received)
}

/// Another protocol on the port, or a reply that breaks RESP or its bounds: a fixed
/// message at once, with nothing of the announced size allocated; silence, or a reply
/// that never ends: an error at the handshake bound (10 s), never a hang. All at once.
#[tokio::test]
async fn hostile_servers_end_in_bounded_errors() {
    let deep: &'static [u8] = b"*1\r\n".repeat(10_000).leak();
    let mysql: &'static [u8] = b"\x4a\x00\x00\x00\x0a8.4.0\x00\x08\x00\x00\x00";
    let mut zeros = b":".to_vec();
    zeros.extend([b'0'; 4096]);
    let digits: &'static [u8] = zeros.leak();
    let immediate: [(Fake, String); 12] = [
        (
            Fake::Banner(b"SSH-2.0-OpenSSH_9.6\r\n"),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
        (
            Fake::Banner(mysql),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"HTTP/1.1 400 Bad Request\r\n\r\n"),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"\x00\xff\xfe garbage"),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"$-7\r\n"),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"$9223372036854775807\r\n"),
            Violation::BulkTooLarge.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"$536870913\r\n"),
            Violation::BulkTooLarge.message(&RESP_LIMITS),
        ),
        (
            Fake::Reply(b"*2147483648\r\n"),
            Violation::TooManyElements.message(&RESP_LIMITS),
        ),
        (Fake::Reply(deep), Violation::TooDeep.message(&RESP_LIMITS)),
        (
            Fake::Reply(b"\x15\x03\x03\x00\x02\x02\x46"),
            CLOSED_ON_PLAIN.to_string(),
        ),
        // 512 MiB announced: more than a reply of the browser may hold (64 MiB).
        (
            Fake::Reply(b"$536870912\r\nabc"),
            Violation::ReplyTooLarge.message(&RESP_LIMITS),
        ),
        // A number that never ends.
        (
            Fake::Reply(digits),
            Violation::NotRedis.message(&RESP_LIMITS),
        ),
    ];
    let slow: [Fake; 3] = [
        Fake::Silent,
        // 1000 bytes announced, three sent.
        Fake::Reply(b"$1000\r\nabc"),
        // A status line that never ends.
        Fake::Reply(b"+OK and on and on"),
    ];
    let mut runs = Vec::new();
    for (script, message) in immediate {
        runs.push(tokio::spawn(async move {
            let (p, received) = fake(script).await;
            let start = Instant::now();
            let e = connect(&p).await.err().unwrap();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Connection, message.as_str()),
                "{script:?}"
            );
            assert!(start.elapsed() < Duration::from_secs(3), "{script:?}");
            received.abort();
        }));
    }
    for script in slow {
        runs.push(tokio::spawn(async move {
            let (p, received) = fake(script).await;
            let start = Instant::now();
            let e = connect(&p).await.err().unwrap();
            assert_eq!(e.kind, ErrorKind::Connection, "{script:?}: {}", e.message);
            assert!(
                e.message.contains("did not answer in time"),
                "{script:?}: {}",
                e.message
            );
            let took = start.elapsed();
            assert!(
                took >= Duration::from_secs(9) && took < Duration::from_secs(12),
                "{script:?}: {took:?}"
            );
            received.abort();
        }));
    }
    for run in runs {
        run.await.unwrap();
    }
}

/// TLS asked: the first bytes on the wire are a ClientHello, and nothing of the AUTH
/// command (nor the password) is sent when the port is not TLS.
#[tokio::test]
async fn tls_required_never_sends_auth_in_clear() {
    let (mut p, received) = fake(Fake::Reply(b"-ERR Protocol error: unbalanced quotes\r\n")).await;
    p.ssl = ssl(SslMode::Require, None);
    p.password = Some("s3cret-tls-only".into());
    let e = connect(&p).await.err().unwrap();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Connection, NO_TLS_ANSWER)
    );
    let sent = received.await.unwrap();
    assert_eq!(sent.first(), Some(&0x16), "a TLS handshake record first");
    let text = String::from_utf8_lossy(&sent);
    assert!(
        !text.contains("s3cret-tls-only") && !text.contains("AUTH"),
        "{text:?}"
    );
}

/// The mode `HELLO` reports is checked by `connect_redis` itself: a cluster node is
/// refused at connect.
#[tokio::test]
async fn server_mode_check_runs_at_connect() {
    let (p, received) = fake(Fake::ClusterNode).await;
    let e = connect(&p).await.err().unwrap();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(e.message.contains("Redis Cluster"), "{}", e.message);
    received.abort();
}

#[test]
fn params_need_a_redis_kind() {
    let p = redis_params("redis://default:x@127.0.0.1:6379/2");
    assert_eq!(p.kind, DriverKind::Redis);
    assert_eq!((p.user.as_str(), p.database.as_deref()), ("", Some("2")));
    assert_eq!(p.ssl.mode, SslMode::Disable);
    assert_eq!(
        redis_params("rediss://u:x@h:1/0").ssl.mode,
        SslMode::VerifyFull
    );
}
