//! A MongoDB server decides how much work the client does to authenticate (#783): the SCRAM
//! iteration count of its first message. The published driver checked a minimum (4096) and no
//! maximum, so `i=4294967295` meant about 40 minutes of PBKDF2 on one core, synchronously in
//! the pool's connection task, out of reach of the user's cancel and of the connect time
//! bound. The vendored copy (`vendor/mongodb`, `TableMax (#783)`) refuses a count over
//! 1,000,000 before any work. The fake of `common/fake_mongo.rs` (no database needed) answers
//! `saslStart` with such a first message.
//!
//! Each case runs in a child process that the parent kills after [`HARD_LIMIT`]: a regression
//! fails that one test in seconds instead of hanging the suite or burning 40 minutes of CI.
mod common;
#[path = "common/fake_mongo.rs"]
mod fake_mongo;

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use fake_mongo::{FakeMongo, Wire, WireAnswer};
use mongodb::bson::{Binary, Document, doc, spec::BinarySubtype};
use tablemax_lib::driver::mongo::connect_mongo;

const CHILD: &str = "TABLEMAX_SCRAM_CASE";
/// The parent kills a child that has not ended after this long.
const HARD_LIMIT: Duration = Duration::from_secs(60);
/// A refusal must come back within this long (a refused count costs no PBKDF2 at all).
const REFUSAL_WITHIN: Duration = Duration::from_secs(5);
/// The largest count the driver accepts.
const MAX_COUNT: u64 = 1_000_000;

/// Runs `case` in a child process, killed after [`HARD_LIMIT`].
fn in_child<F, Fut>(name: &str, case: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    match std::env::var(CHILD) {
        Ok(child) if child == name => {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(case());
            return;
        }
        Ok(_) => return,
        Err(_) => {}
    }
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if start.elapsed() > HARD_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the case {name} did not end within {HARD_LIMIT:?}: the client is stuck");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut err = String::new();
    if let Some(mut s) = child.stderr.take() {
        std::io::Read::read_to_string(&mut s, &mut err).unwrap();
    }
    for line in err.lines().filter(|l| l.starts_with("i=")) {
        eprintln!("{name}: {line}");
    }
    eprintln!("{name}: {:?}", start.elapsed());
    assert!(status.success(), "the case {name} failed ({status}):\n{err}");
}

/// The client nonce of a `saslStart` command (`n,,n=<user>,r=<nonce>`).
fn client_nonce(command: &Document) -> String {
    let payload = command.get_binary_generic("payload").unwrap();
    let text = std::str::from_utf8(payload).unwrap();
    text.split(',').find_map(|p| p.strip_prefix("r=")).unwrap().to_string()
}

/// A fake whose `saslStart` answers a server-first message announcing `count` iterations.
async fn server_with_count(count: u64) -> FakeMongo {
    let answer: WireAnswer = Arc::new(move |name, command| match name {
        "saslStart" => {
            let first = format!("r={}srv,s=c2FsdHNhbHRzYWx0,i={count}", client_nonce(command));
            let reply = doc! {
                "conversationId": 1,
                "done": false,
                "payload": Binary { subtype: BinarySubtype::Generic, bytes: first.into_bytes() },
                "ok": 1.0,
            };
            Some(Wire::Body(fake_mongo::bytes_of(&reply)))
        }
        _ => None,
    });
    fake_mongo::start_wire(answer).await
}

async fn connect(server: &FakeMongo) -> Result<(), tablemax_lib::error::AppError> {
    connect_within(server, 3_000).await
}

/// [`connect`] with another server selection time: the PBKDF2 of a count at the bound runs
/// inside it, and a debug build on a loaded machine can spend more than 3 s on it.
async fn connect_within(
    server: &FakeMongo,
    selection_ms: u64,
) -> Result<(), tablemax_lib::error::AppError> {
    // `tablemax`: the documented fake test password.
    let url = format!("mongodb://reader:tablemax@127.0.0.1:{}/test", server.addr.port());
    let mut p = common::mongo_params(&url);
    if let Some(m) = p.mongo.as_mut() {
        m.options = vec![("serverSelectionTimeoutMS".into(), selection_ms.to_string())];
    }
    connect_mongo(&p).await.map(|_| ())
}

/// A count the driver must refuse: an error within [`REFUSAL_WITHIN`], no `saslContinue`.
async fn refused(count: u64) {
    let server = server_with_count(count).await;
    let start = Instant::now();
    let Err(e) = connect(&server).await else {
        panic!("a server-first message with i={count} must fail the connection");
    };
    let took = start.elapsed();
    eprintln!("i={count}: {:?} {:?}: {}", took, e.kind, e.message);
    assert!(took < REFUSAL_WITHIN, "the refusal took {took:?}");
    assert!(!server.seen().iter().any(|c| c == "saslContinue"), "{:?}", server.seen());
    assert!(!e.message.contains("tablemax"), "{}", e.message);
    assert_ne!(e.message, "password required");
}

#[test]
fn a_huge_iteration_count_is_refused() {
    in_child("a_huge_iteration_count_is_refused", || refused(u32::MAX as u64));
}

#[test]
fn a_count_just_above_the_bound_is_refused() {
    in_child("a_count_just_above_the_bound_is_refused", || refused(MAX_COUNT + 1));
}

/// A count a real deployment uses authenticates up to the client's second message.
#[test]
fn a_normal_count_is_computed() {
    in_child("a_normal_count_is_computed", || async {
        let server = server_with_count(15_000).await;
        // The fake cannot finish the conversation: the connection fails, after `saslContinue`.
        assert!(connect(&server).await.is_err());
        assert!(server.seen().iter().any(|c| c == "saslContinue"), "{:?}", server.seen());
    });
}

/// The bound itself is accepted: the client computes (a second or so of PBKDF2 in a release
/// build, about ten in a debug one), so the selection time is wide: within [`HARD_LIMIT`].
#[test]
fn a_count_at_the_bound_is_computed() {
    in_child("a_count_at_the_bound_is_computed", || async {
        let server = server_with_count(MAX_COUNT).await;
        let start = Instant::now();
        assert!(connect_within(&server, 45_000).await.is_err());
        eprintln!("i={MAX_COUNT}: {:?}", start.elapsed());
        assert!(server.seen().iter().any(|c| c == "saslContinue"), "{:?}", server.seen());
    });
}

