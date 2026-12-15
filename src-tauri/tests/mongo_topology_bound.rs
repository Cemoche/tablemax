//! A replica-set member decides which hosts the driver connects to (#784, #761). In discovery
//! mode (an SRV address, several hosts, or a `replicaSet` option) the published driver adds
//! every host a member lists in its `hello` reply (`hosts`, `passives`, `arbiters`) to the
//! topology, with no maximum: one monitor task, one pool and connections per host, and a reply
//! may be 48 MiB long. The vendored copy (`vendor/mongodb`, `TableMax (#784)`, see
//! `src/tablemax.rs`) refuses a reply that lists more members than a MongoDB replica set can
//! have (50) and a topology that would hold more than 100 servers.
//!
//! The fake of `common/fake_mongo.rs` (no database needed) is a replica-set member reached
//! with a `replicaSet` option. Every host it lists is `127.x.y.z:9`: an address of the
//! loopback network (`127.0.0.0/8`, never routed off the machine; the test asserts it on
//! every host it sends) whose port 9 nothing listens on, so a connection attempt is refused
//! at once and costs nothing. No name is listed, so no DNS lookup either.
//!
//! Each case runs in a child process (this test binary again, the case's name in [`CHILD`]),
//! as in `mongo_reply_size.rs`; a watchdog thread of the child ends it at once (exit 3) if its
//! resident memory passes [`WATCHDOG_KIB`] or the case passes [`HARD_LIMIT`], so that the case
//! running against the published driver cannot load the machine.
mod common;
#[path = "common/fake_mongo.rs"]
mod fake_mongo;

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

use fake_mongo::{FakeMongo, Wire, WireAnswer};
use mongodb::bson::{Document, doc};
use tablemax_lib::driver::mongo::connect_mongo;
use tablemax_lib::error::AppError;

const CHILD: &str = "TABLEMAX_TOPOLOGY_BOUND_CASE";
/// The hosts a hostile member lists.
const HOSTILE: usize = 100_000;
/// How much the peak resident memory may grow in a case.
const MAX_GROWTH_KIB: u64 = 96 * 1024;
/// A child above this resident size is ended (a regression must not eat the machine).
const WATCHDOG_KIB: u64 = 768 * 1024;
/// A child still running after this is ended.
const HARD_LIMIT: Duration = Duration::from_secs(60);
/// Tasks a case may keep alive (measured: about 130 for 50 servers), 100 servers at
/// most, plus the fake and the runtime's own. A server per listed host would be 100,000 times
/// more.
const MAX_TASKS: usize = 400;

fn in_child<F, Fut>(name: &str, case: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    match std::env::var(CHILD) {
        Ok(child) if child == name => {
            watchdog();
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(case());
            return;
        }
        Ok(_) => return,
        Err(_) => {}
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1", "--include-ignored"])
        .env(CHILD, name)
        .env("MALLOC_ARENA_MAX", "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for line in stderr.lines().filter(|l| l.starts_with("measured:")) {
        eprintln!("{name}: {line}");
    }
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the case {name} failed ({}):\n{stdout}\n{stderr}",
        out.status
    );
}

/// Ends the process when it grows too much or runs too long.
fn watchdog() {
    let started = Instant::now();
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let rss = status_kib("VmRSS:").unwrap_or(0);
            if rss > WATCHDOG_KIB || started.elapsed() > HARD_LIMIT {
                eprintln!("WATCHDOG: {} MiB resident after {:?}", rss / 1024, started.elapsed());
                std::process::exit(3);
            }
        }
    });
}

fn status_kib(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(field))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// A loopback address nothing listens on: the `n`th of `127.0.0.0/8` (never `127.0.0.1`,
/// which the fake listens on).
fn dead_host(n: usize) -> String {
    let n = n + 2;
    let host = format!("127.{}.{}.{}:9", (n >> 16) & 255, (n >> 8) & 255, n & 255);
    assert!(host.starts_with("127."), "{host}");
    host
}

/// What the member says: a replica set `rs0` of which it is the primary (or a secondary),
/// listing `hosts`.
fn member_hello(me: &str, primary: bool, hosts: Vec<String>) -> Document {
    let mut hello = fake_mongo::hello();
    hello.insert("setName", "rs0");
    hello.insert("setVersion", 1);
    hello.insert("isWritablePrimary", primary);
    hello.insert("ismaster", primary);
    hello.insert("secondary", !primary);
    hello.insert("me", me);
    hello.insert("primary", if primary { me.to_string() } else { dead_host(0) });
    hello.insert("hosts", hosts);
    hello
}

/// A fake member whose `hello` is made by `reply(me, call_number)`.
async fn member(
    reply: impl Fn(&str, usize) -> Document + Send + Sync + 'static,
) -> (FakeMongo, Arc<AtomicUsize>) {
    let port = Arc::new(AtomicU16::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let (p, c) = (port.clone(), calls.clone());
    let answer: WireAnswer = Arc::new(move |name: &str, _: &Document| match name {
        "isMaster" | "hello" => {
            let me = format!("127.0.0.1:{}", p.load(SeqCst));
            let doc = reply(&me, c.fetch_add(1, SeqCst));
            Some(Wire::Body(fake_mongo::bytes_of(&doc)))
        }
        _ => None,
    });
    let server = fake_mongo::start_wire(answer).await;
    port.store(server.addr.port(), SeqCst);
    (server, calls)
}

/// Connects with `replicaSet=rs0` (discovery mode); `timeout_ms`: server selection.
async fn connect(server: &FakeMongo, timeout_ms: u64, heartbeat_ms: u64) -> Result<(), AppError> {
    let url = format!("mongodb://127.0.0.1:{}/test", server.addr.port());
    let mut p = common::mongo_params(&url);
    let m = p.mongo.as_mut().unwrap();
    m.replica_set = Some("rs0".into());
    m.options = vec![
        ("serverSelectionTimeoutMS".into(), timeout_ms.to_string()),
        ("heartbeatFrequencyMS".into(), heartbeat_ms.to_string()),
    ];
    connect_mongo(&p).await?.documents().map(|_| ())
}

/// Runs `f` while sampling the tasks alive (the client, and with it its servers' tasks, is
/// gone once `connect` has failed); then checks tasks and memory stayed flat.
async fn flat<T>(f: impl std::future::Future<Output = T>) -> T {
    let hwm = status_kib("VmHWM:");
    let top = Arc::new(AtomicUsize::new(0));
    let t = top.clone();
    let sampler = tokio::spawn(async move {
        loop {
            let n = tokio::runtime::Handle::current().metrics().num_alive_tasks();
            t.fetch_max(n, SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let out = f.await;
    sampler.abort();
    let tasks = top.load(SeqCst);
    let grown = hwm.zip(status_kib("VmHWM:")).map_or(0, |(b, a)| a - b);
    eprintln!("measured: resident +{} MiB, at most {tasks} tasks alive", grown / 1024);
    assert!(tasks < MAX_TASKS, "{tasks} tasks alive");
    assert!(grown < MAX_GROWTH_KIB, "the peak resident memory grew by {} MiB", grown / 1024);
    out
}

/// A primary listing 100,000 hosts: refused, the topology keeps the one server (with the
/// reason in its description, which the connect error shows), and connect fails promptly.
#[test]
fn primary_listing_100000_hosts_is_refused() {
    in_child("primary_listing_100000_hosts_is_refused", || async {
        let hosts: Vec<String> = (0..HOSTILE).map(dead_host).collect();
        let (server, _) = member(move |me, _| member_hello(me, true, hosts.clone())).await;
        let started = Instant::now();
        let r = flat(connect(&server, 3000, 10_000)).await;
        let elapsed = started.elapsed();
        eprintln!("measured: connect failed in {elapsed:?}");
        let Err(e) = r else {
            panic!("a member listing {HOSTILE} hosts must not be used");
        };
        assert!(
            e.message.contains("lists more members than a MongoDB replica set can have"),
            "{}",
            e.message
        );
        assert!(elapsed < Duration::from_secs(8), "the connect took {elapsed:?}");
    });
}

/// A secondary listing 100,000 hosts (the topology has no primary yet): same.
#[test]
fn secondary_listing_100000_hosts_is_refused() {
    in_child("secondary_listing_100000_hosts_is_refused", || async {
        let hosts: Vec<String> = (0..HOSTILE).map(dead_host).collect();
        let (server, _) = member(move |me, _| member_hello(me, false, hosts.clone())).await;
        let Err(e) = flat(connect(&server, 3000, 10_000)).await else {
            panic!("a member listing {HOSTILE} hosts must not be used");
        };
        assert!(
            e.message.contains("lists more members than a MongoDB replica set can have"),
            "{}",
            e.message
        );
    });
}

/// A secondary that lists 50 other hosts each time it is asked, new ones every time (each
/// reply alone is a legitimate size): the topology stops growing at its bound (100 servers).
#[test]
fn drifting_member_cannot_grow_the_topology_past_its_bound() {
    in_child("drifting_member_cannot_grow_the_topology_past_its_bound", || async {
        let (server, calls) = member(|me, n| {
            let hosts = (0..50).map(|i| dead_host(1 + n * 50 + i)).collect();
            member_hello(me, false, hosts)
        })
        .await;
        // Heartbeats every 500 ms (the driver's minimum) for the 8 s of the selection.
        let Err(e) = flat(connect(&server, 8000, 500)).await else {
            panic!("a secondary alone cannot serve a primary read");
        };
        let calls = calls.load(SeqCst);
        eprintln!("measured: {calls} hello replies, {}", e.message);
        // Not vacuous: the member was asked often enough to list well over the bound.
        assert!(calls * 50 > 300, "only {calls} replies");
    });
}

/// A legitimate 50-member set (this member and 49 others, all listed): connects, nothing refused.
#[test]
fn a_set_of_50_members_connects() {
    in_child("a_set_of_50_members_connects", || async {
        let (server, _) = member(|me, _| {
            let mut hosts = vec![me.to_string()];
            hosts.extend((0..49).map(dead_host));
            member_hello(me, true, hosts)
        })
        .await;
        flat(connect(&server, 8000, 10_000))
            .await
            .unwrap_or_else(|e| panic!("{}", e.message));
        let _ = doc! {};
    });
}
