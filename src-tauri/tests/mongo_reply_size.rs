//! A MongoDB server decides how large a reply the driver reads (#672): the driver allocates
//! a reply at the length its header announces, up to the `maxMessageSizeBytes` the server
//! itself announced in its handshake (48 MiB before it, up to 2 GiB after). The fake of
//! `common/fake_mongo.rs` (no database needed) announces what a real server never does; the
//! process's peak resident memory (`VmHWM`, Linux) must stay small.
//!
//! Each case runs in a child process (this test binary again, the case's name in [`CHILD`]):
//! its peak memory is its own, and a regression fails that one test instead of the run.
//! The sizes announced stay at [`ANNOUNCED`] so that the test itself never takes much memory.
mod common;
#[path = "common/fake_mongo.rs"]
mod fake_mongo;

use std::future::Future;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use fake_mongo::{FakeMongo, Wire, WireAnswer};
use mongodb::bson::Document;
use tablemax_lib::driver::mongo::connect_mongo;
use tablemax_lib::driver::mongo::query::DocumentQuery;
use tablemax_lib::driver::{DocumentSession, ObjectRef};
use tablemax_lib::error::{AppError, ErrorKind};

/// Names the case a child process runs.
const CHILD: &str = "TABLEMAX_REPLY_SIZE_CASE";
/// What the fake announces (and, in the cases that send it, sends): 256 MiB, enough to see
/// it in the peak, bounded so that a regression costs this much and no more.
const ANNOUNCED: i32 = 256 * 1024 * 1024;
/// How much the peak may grow in a case: the replies the session reads normally, the
/// runtime's threads; far under [`ANNOUNCED`].
const MAX_GROWTH_KIB: u64 = 64 * 1024;
const OP_MSG: i32 = 2013;
const OP_COMPRESSED: i32 = 2012;

/// Runs `case` in a child process (see the module's documentation).
fn in_child<F, Fut>(name: &str, case: F)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    in_child_named(name, name, case)
}

/// [`in_child`] for one of several cases of the test `test`, each its own child (`name`).
fn in_child_named<F, Fut>(test: &str, name: &str, case: F)
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = ()>,
{
    match std::env::var(CHILD) {
        Ok(child) if child == name => {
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
        .args([test, "--exact", "--nocapture", "--test-threads=1", "--include-ignored"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // The measured peak, for the run's log.
    for line in stderr.lines().filter(|l| l.starts_with("peak:") || l.starts_with("seen:")) {
        eprintln!("{name}: {line}");
    }
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the case {name} failed ({}):\n{stdout}\n{stderr}",
        out.status
    );
}

/// A field of `/proc/self/status` in KiB (`VmHWM`: peak resident; `VmPeak`: peak virtual).
/// `None` off Linux: the cases then check the errors only.
fn status_kib(field: &str) -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(field))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// Measures how much `f` raised the peak resident memory, prints it (with the peak virtual
/// size) and checks it stays under [`MAX_GROWTH_KIB`].
async fn bounded<T, Fut: Future<Output = T>>(f: Fut) -> T {
    let (hwm, peak) = (status_kib("VmHWM:"), status_kib("VmPeak:"));
    let out = f.await;
    if let (Some(before), Some(after)) = (hwm, status_kib("VmHWM:")) {
        let virt = peak.zip(status_kib("VmPeak:")).map_or(0, |(b, a)| a - b);
        eprintln!(
            "peak: resident +{} MiB, virtual +{} MiB",
            (after - before) / 1024,
            virt / 1024
        );
        assert!(
            after - before < MAX_GROWTH_KIB,
            "the peak resident memory grew by {} MiB",
            (after - before) / 1024
        );
    }
    out
}

fn wire(f: impl Fn(&str, &Document) -> Option<Wire> + Send + Sync + 'static) -> WireAnswer {
    Arc::new(f)
}

/// A handshake or `hello` reply announcing `max` as the largest message.
fn hello_announcing(max: i32) -> Wire {
    let mut hello = fake_mongo::hello();
    hello.insert("maxMessageSizeBytes", max);
    Wire::Body(fake_mongo::bytes_of(&hello))
}

/// A reply header that announces [`ANNOUNCED`] bytes; `sent` of them follow.
fn huge(sent: usize) -> Wire {
    Wire::Announce {
        length: ANNOUNCED,
        op: OP_MSG,
        then: Vec::new(),
        zeros: sent,
    }
}

/// A reply header that announces 100 bytes and then nothing: the server never answers.
fn silent() -> Wire {
    Wire::Announce {
        length: 100,
        op: OP_MSG,
        then: Vec::new(),
        zeros: 0,
    }
}

async fn connect(server: &FakeMongo) -> Result<Arc<dyn DocumentSession>, AppError> {
    let mut p = common::mongo_params(&format!("mongodb://127.0.0.1:{}/test", server.addr.port()));
    if let Some(m) = p.mongo.as_mut() {
        m.options = vec![("serverSelectionTimeoutMS".into(), "3000".into())];
    }
    Ok(connect_mongo(&p).await?.documents()?.clone())
}

fn obj() -> ObjectRef {
    ObjectRef {
        schema: Some("test".into()),
        name: "c".into(),
    }
}

/// A page of `test.c`, given up after a few seconds (a reply that never comes).
async fn read_page(session: &Arc<dyn DocumentSession>) -> Option<Result<usize, AppError>> {
    let (obj, query) = (obj(), DocumentQuery::default());
    let page = session.find_page(&obj, &query, 0, 10, &[]);
    tokio::time::timeout(Duration::from_secs(3), page)
        .await
        .ok()
        .map(|r| r.map(|p| p.rows.len()))
}

/// The server announces 2 GiB messages in every `hello`: the app refuses to go on using it,
/// so no session opens and no read happens (a partial measure, #770: the app's own `hello`,
/// the authentication replies and the monitors' heartbeats are read under the limit the
/// server's handshake announced, before this check can run). Both a reply sent whole and
/// one that never comes.
#[test]
fn server_announcing_huge_messages_is_refused() {
    for (case, sent) in [("sent", ANNOUNCED as usize - 16), ("withheld", 0)] {
        let name = format!("server_announcing_huge_messages_is_refused_{case}");
        in_child_named("server_announcing_huge_messages_is_refused", &name, move || async move {
            let server = fake_mongo::start_wire(wire(move |name, _| match name {
                "isMaster" | "hello" => Some(hello_announcing(i32::MAX)),
                "find" => Some(huge(sent)),
                _ => None,
            }))
            .await;
            let r = bounded(async {
                let r = connect(&server).await;
                // On a session that opened, the read allocates what the server announced.
                let read = match &r {
                    Ok(session) => Some(read_page(session).await),
                    Err(_) => None,
                };
                (r, read)
            })
            .await;
            let (Err(e), None) = r else {
                panic!("a server announcing 2 GiB messages must be refused: read {:?}", r.1);
            };
            assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
            assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
        });
    }
}

/// Before the handshake the driver's own limit (48 MiB) applies: a handshake reply
/// announcing more is refused before it is read, as a connection failure.
#[test]
fn huge_handshake_reply_is_refused() {
    in_child("huge_handshake_reply_is_refused", || async {
        let server = fake_mongo::start_wire(wire(|name, _| {
            (name == "isMaster").then(|| huge(ANNOUNCED as usize - 16))
        }))
        .await;
        bounded(async {
            let Err(e) = connect(&server).await else {
                panic!("a 256 MiB handshake reply must fail the connection");
            };
            assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        })
        .await;
    });
}

/// Connects with the fake's own answers, then lets `f` answer the reads.
async fn session_with(
    f: impl Fn(&str, &Document) -> Option<Wire> + Send + Sync + 'static,
) -> (FakeMongo, Arc<dyn DocumentSession>) {
    let armed = Arc::new(AtomicBool::new(false));
    let on = armed.clone();
    let server = fake_mongo::start_wire(wire(move |name, cmd| {
        if on.load(SeqCst) { f(name, cmd) } else { None }
    }))
    .await;
    let Ok(session) = connect(&server).await else {
        panic!("the fake answers plainly until armed");
    };
    armed.store(true, SeqCst);
    (server, session)
}

/// After a real handshake (48,000,000 bytes), a reply announcing more is refused unread,
/// with its own message; the session reads again on a new connection.
#[test]
fn huge_reply_after_handshake_is_refused() {
    in_child("huge_reply_after_handshake_is_refused", || async {
        let once = Arc::new(AtomicBool::new(true));
        let (_s, session) = session_with(move |name, _| {
            (name == "find" && once.swap(false, SeqCst)).then(|| huge(ANNOUNCED as usize - 16))
        })
        .await;
        bounded(async {
            let Some(Err(e)) = read_page(&session).await else {
                panic!("a 256 MiB reply must fail the read");
            };
            assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
            assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
            assert_eq!(read_page(&session).await.unwrap().unwrap(), 1);
        })
        .await;
    });
}

/// `OP_COMPRESSED` with a tiny body announcing 256 MiB once uncompressed: no compressor is
/// compiled in (`zstd`, `zlib`, `snappy` are features this app leaves off), so the only one
/// the driver accepts is "none" (id 0), which copies the body as it is. No bomb either way.
#[test]
fn compressed_reply_cannot_inflate() {
    in_child("compressed_reply_cannot_inflate", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "find").then(|| {
                // The compressor id of this request: 2 (zlib) then 0 (none), per call.
                static CALLS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
                let id = if CALLS.fetch_add(1, SeqCst) == 0 { 2 } else { 0 };
                let body = [0_u8; 64];
                let mut then = Vec::new();
                then.extend_from_slice(&OP_MSG.to_le_bytes());
                then.extend_from_slice(&ANNOUNCED.to_le_bytes());
                then.push(id);
                then.extend_from_slice(&body);
                Wire::Announce {
                    length: 16 + then.len() as i32,
                    op: OP_COMPRESSED,
                    then,
                    zeros: 0,
                }
            })
        })
        .await;
        bounded(async {
            for _ in 0..2 {
                let Some(Err(e)) = read_page(&session).await else {
                    panic!("a compressed reply of the wrong size must fail the read");
                };
                assert_ne!(e.kind, ErrorKind::Cancelled, "{}", e.message);
            }
        })
        .await;
    });
}

/// A small reply whose document says it is 2 GiB long: the driver reserves that much for
/// the document (`read_document_bytes`, `Vec::with_capacity` of the announced length)
/// before it sees there are only a few bytes. Not bounded by `maxMessageSizeBytes`, and
/// not from outside the driver either (#672): the reservation is virtual on Linux (nothing
/// is written to it), which this checks, and printed as the peak virtual size.
#[test]
fn document_announcing_2_gib_in_a_small_reply() {
    in_child("document_announcing_2_gib_in_a_small_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "find").then(|| {
                let mut then = Vec::new();
                then.extend_from_slice(&0_u32.to_le_bytes());
                then.push(0);
                then.extend_from_slice(&i32::MAX.to_le_bytes());
                then.extend_from_slice(&[0_u8; 8]);
                Wire::Announce {
                    length: 16 + then.len() as i32,
                    op: OP_MSG,
                    then,
                    zeros: 0,
                }
            })
        })
        .await;
        bounded(async {
            let Some(Err(e)) = read_page(&session).await else {
                panic!("a document longer than its reply must fail the read");
            };
            assert_ne!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        })
        .await;
    });
}

/// A refused server gets no further command (#672): it announces 2 GiB in its `hello` and
/// never answers anything else (it would, if asked, read the reply under that limit). The
/// connect returns the refusal promptly, closing the client sends no `endSessions` (the
/// session of the connect is kept out of the pool until then), and the fake sees only the
/// handshakes and heartbeats (`isMaster`, `hello`).
#[test]
fn refused_server_gets_no_further_command() {
    in_child("refused_server_gets_no_further_command", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" | "hello" => Some(hello_announcing(i32::MAX)),
            // Never answered: the header comes, the body never does.
            _ => Some(silent()),
        }))
        .await;
        let started = std::time::Instant::now();
        let r = connect(&server).await;
        let elapsed = started.elapsed();
        let Err(e) = r else {
            panic!("a server announcing 2 GiB messages must be refused");
        };
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
        // Well under the selection timeout (3 s) the connect is given here.
        assert!(elapsed < Duration::from_secs(3), "the refusal took {elapsed:?}");
        let seen = server.seen();
        eprintln!("seen: {seen:?} in {elapsed:?}");
        assert!(seen.iter().all(|c| c == "isMaster" || c == "hello"), "{seen:?}");
    });
}

/// A server that accepts the connection, answers `hello` and then never answers `buildInfo`
/// is given up on within the bound (the driver has no socket timeout).
#[test]
fn silent_server_is_given_up_on() {
    in_child("silent_server_is_given_up_on", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" | "hello" => None,
            _ => Some(silent()),
        }))
        .await;
        let started = std::time::Instant::now();
        let r = connect(&server).await;
        let elapsed = started.elapsed();
        let Err(e) = r else {
            panic!("a server that never answers buildInfo must fail the connection");
        };
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        // Selection timeout of `connect` (3 s) plus the grace for the commands (5 s).
        assert!(elapsed < Duration::from_secs(10), "the connect took {elapsed:?}");
        eprintln!("seen: {:?} in {elapsed:?}", server.seen());
    });
}

/// A server with no logical sessions (no `logicalSessionTimeoutMinutes` in its `hello`)
/// refuses the explicit session of the connect: the connect goes on without it.
#[test]
fn server_without_sessions_still_connects() {
    in_child("server_without_sessions_still_connects", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" | "hello" => {
                let mut hello = fake_mongo::hello();
                hello.remove("logicalSessionTimeoutMinutes");
                Some(Wire::Body(fake_mongo::bytes_of(&hello)))
            }
            _ => None,
        }))
        .await;
        connect(&server).await.unwrap_or_else(|e| panic!("{}", e.message));
    });
}

/// What stays open (#672, #770): the driver bounds a reply by the `maxMessageSizeBytes` of the
/// connection's OWN handshake, which the app never sees. A server that announces a real
/// size to the app's `hello` and 2 GiB in the handshakes passes the check at connect, and
/// a 256 MiB reply is then read whole. Only a change in the driver's read path closes it.
#[test]
#[ignore = "open (#770): the driver's read path is bounded by each connection's own handshake"]
fn handshake_lying_about_its_limit() {
    in_child("handshake_lying_about_its_limit", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "find" => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        bounded(async {
            // Vacuous if the connection failed: the session must have opened, or this
            // measures nothing (#770).
            let session = connect(&server)
                .await
                .unwrap_or_else(|e| panic!("the session must open: {}", e.message));
            let _ = read_page(&session).await;
        })
        .await;
    });
}
