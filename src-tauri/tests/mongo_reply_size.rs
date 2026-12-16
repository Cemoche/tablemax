//! A MongoDB server decides how large a reply the driver reads (#672, #770). The published
//! driver allocated a reply at the length its header announces, up to the
//! `maxMessageSizeBytes` the server itself announced in that connection's handshake (48 MiB
//! before it, up to 2 GiB after), and reserved a document at the length it claims. The
//! vendored copy (`vendor/mongodb`, #770) reads no reply over 48 MiB whatever a handshake
//! says, and lets memory grow with the bytes actually received. The fake of
//! `common/fake_mongo.rs` (no database needed) announces what a real server never does; the
//! process's peak resident memory (`VmHWM`, Linux), and in some cases its peak virtual size
//! (`VmPeak`), must stay small.
//!
//! Each case runs in a child process (this test binary again, the case's name in [`CHILD`]):
//! its peak memory is its own, and a regression fails that one test instead of the run.
//! The child runs with one malloc arena (`MALLOC_ARENA_MAX=1`): the arenas glibc reserves for
//! new threads (64 MiB of address space each) would hide what a case reserves.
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
/// How much the peak virtual size may grow where a case checks it (#770): a few thread
/// stacks and buffers; far under what the published driver reserved (48 MiB, 2 GiB).
const MAX_RESERVED_KIB: u64 = 24 * 1024;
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
        .env("MALLOC_ARENA_MAX", "1")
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
    bounded_with(None, f).await
}

/// [`bounded`], and the peak virtual size must grow by less than `max_virtual_kib` too: what
/// the driver reserves without writing to it (#770).
async fn bounded_with<T, Fut: Future<Output = T>>(max_virtual_kib: Option<u64>, f: Fut) -> T {
    let (hwm, peak) = (status_kib("VmHWM:"), status_kib("VmPeak:"));
    let out = f.await;
    if let (Some(before), Some(after)) = (hwm, status_kib("VmHWM:")) {
        // A high-water mark read lower the second time measures as no growth (seen on a CI
        // runner, #823): the bound below is an upper one.
        let grown = after.saturating_sub(before);
        let virt = peak.zip(status_kib("VmPeak:")).map_or(0, |(b, a)| a.saturating_sub(b));
        eprintln!(
            "peak: resident +{} MiB, virtual +{} MiB",
            grown / 1024,
            virt / 1024
        );
        assert!(
            grown < MAX_GROWTH_KIB,
            "the peak resident memory grew by {} MiB",
            grown / 1024
        );
        if let Some(max) = max_virtual_kib {
            assert!(virt < max, "the peak virtual size grew by {} MiB", virt / 1024);
        }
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
    connect_with(server, "", &[]).await
}

/// [`connect`] as `user` (`"name:password@"` or `""`), with more URI options.
async fn connect_with(
    server: &FakeMongo,
    user: &str,
    options: &[(&str, &str)],
) -> Result<Arc<dyn DocumentSession>, AppError> {
    let url = format!("mongodb://{user}127.0.0.1:{}/test", server.addr.port());
    let mut p = common::mongo_params(&url);
    if let Some(m) = p.mongo.as_mut() {
        m.options = vec![("serverSelectionTimeoutMS".into(), "3000".into())];
        m.options
            .extend(options.iter().map(|(k, v)| (k.to_string(), v.to_string())));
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
/// so no session opens and no read happens. Both a reply sent whole and one that never comes.
/// (The app's own `hello`, the authentication replies and the monitors' heartbeats are read
/// before this check can run: the vendored driver bounds those, #770, cases below.)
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

/// The app's own `hello` of the connect (#785): whatever the server does with it, a failed
/// connect is a connection failure (`Connection`), never a query error. The driver's own
/// handshake (`isMaster`) is answered plainly, so only the app's command goes wrong.
#[test]
fn refused_hello_at_connect_is_a_connection_failure() {
    type Reply = fn() -> Wire;
    let cases: [(&str, Reply); 3] = [
        ("refused", || {
            Wire::Body(fake_mongo::bytes_of(
                &mongodb::bson::doc! { "ok": 0.0, "errmsg": "hello refused", "code": 8000, "codeName": "AtlasError" },
            ))
        }),
        // A body that is no BSON document.
        ("malformed", || Wire::Body(vec![0xff; 24])),
        ("oversized", || huge(ANNOUNCED as usize - 16)),
    ];
    for (case, reply) in cases {
        let name = format!("refused_hello_at_connect_is_a_connection_failure_{case}");
        in_child_named("refused_hello_at_connect_is_a_connection_failure", &name, move || async move {
            let server = fake_mongo::start_wire(wire(move |name, _| (name == "hello").then(reply))).await;
            bounded(async {
                let Err(e) = connect(&server).await else {
                    panic!("a server that refuses the app's hello must fail the connect ({case})");
                };
                assert_eq!(e.kind, ErrorKind::Connection, "{case}: {}", e.message);
                assert!(!e.message.contains("127.0.0.1:"), "{case}: {}", e.message);
            })
            .await;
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

/// A small reply whose document says it is 2 GiB long: the published driver reserved that
/// much for the document (`read_document_bytes`, `Vec::with_capacity` of the claimed length)
/// before it saw there were only a few bytes: +2 GiB of address space (virtual on Linux,
/// nothing is written to it; a failed reservation aborts the process). The vendored copy
/// (#770) reserves by the bytes it reads: the peak virtual size stays flat.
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
        let read = async {
            let Some(Err(e)) = read_page(&session).await else {
                panic!("a document longer than its reply must fail the read");
            };
            assert_ne!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        };
        bounded_with(Some(MAX_RESERVED_KIB), read).await;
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

/// The driver bounds a reply by the `maxMessageSizeBytes` of the connection's OWN handshake,
/// which the app never sees. A server that announces a real size to the app's `hello` and
/// 2 GiB in the handshakes passes the check at connect; the published driver then read a
/// 256 MiB reply whole (+270 MiB). The vendored copy caps the limit at its own 48 MiB (#770):
/// the session opens, the reply is refused unread, and the session reads again.
#[test]
fn handshake_lying_about_its_limit() {
    in_child("handshake_lying_about_its_limit", || async {
        let once = Arc::new(AtomicBool::new(true));
        let server = fake_mongo::start_wire(wire(move |name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "find" if once.swap(false, SeqCst) => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        let (session, first) = bounded(async {
            let session = match connect(&server).await {
                Ok(session) => session,
                Err(e) => panic!("the app's own hello is plain: the session opens: {e:?}"),
            };
            let first = read_page(&session).await;
            (session, first)
        })
        .await;
        let Some(Err(e)) = first else {
            panic!("a 256 MiB reply must fail the read");
        };
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
        assert_eq!(read_page(&session).await.unwrap().unwrap(), 1);
    });
}

/// The handshakes announce 2 GiB and the oversized reply is the one to the app's own
/// `hello`, the exchange meant to vet the server (#770): refused unread, the connection fails.
#[test]
fn huge_reply_to_the_apps_hello() {
    in_child("huge_reply_to_the_apps_hello", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "hello" => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        let Err(e) = bounded(connect(&server)).await else {
            panic!("a 256 MiB reply to the app's hello must fail the connection");
        };
        // The app's `hello` is a command: its refusal is mapped like any reply's (`Query`).
        assert_ne!(e.kind, ErrorKind::Cancelled, "{}", e.message);
        assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
    });
}

/// The handshakes announce 2 GiB and the first SCRAM step (`saslStart`) gets the oversized
/// reply: authentication reads under the same limit (#770). Refused unread.
#[test]
fn huge_reply_during_authentication() {
    in_child("huge_reply_during_authentication", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "saslStart" => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        // `tablemax`: the documented fake test password.
        let Err(e) = bounded(connect_with(&server, "reader:tablemax@", &[])).await else {
            panic!("a 256 MiB authentication reply must fail the connection");
        };
        assert_ne!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    });
}

/// The handshakes announce 2 GiB and, once the session is open, every heartbeat of the
/// monitor (`hello` every 500 ms, polled: the fake sends no `topologyVersion`) gets the
/// oversized reply (#770). Monitors read under the same limit: refused unread each time.
#[test]
fn huge_heartbeat_reply() {
    in_child("huge_heartbeat_reply", || async {
        let armed = Arc::new(AtomicBool::new(false));
        let on = armed.clone();
        let server = fake_mongo::start_wire(wire(move |name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "hello" if on.load(SeqCst) => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        let Ok(_session) = connect_with(&server, "", &[("heartbeatFrequencyMS", "500")]).await
        else {
            panic!("the fake answers plainly until armed");
        };
        let hellos = || server.seen().iter().filter(|c| *c == "hello").count();
        let before = hellos();
        bounded(async {
            armed.store(true, SeqCst);
            // Several heartbeats.
            tokio::time::sleep(Duration::from_millis(2500)).await;
        })
        .await;
        // Not vacuous: heartbeats did get the oversized reply meanwhile.
        assert!(hellos() > before, "no heartbeat in 2.5 s: {:?}", server.seen());
    });
}

/// The handshakes announce 2 GiB, `find` returns one document and an open cursor, and the
/// `getMore` that follows gets the oversized reply (#770): refused unread.
#[test]
fn huge_get_more_reply() {
    in_child("huge_get_more_reply", || async {
        let server = fake_mongo::start_wire(wire(|name, _| match name {
            "isMaster" => Some(hello_announcing(i32::MAX)),
            "find" => Some(Wire::Body(fake_mongo::bytes_of(&mongodb::bson::doc! {
                "cursor": { "id": 42_i64, "ns": "test.c", "firstBatch": [{ "_id": 1 }] },
                "ok": 1.0,
            }))),
            "getMore" => Some(huge(ANNOUNCED as usize - 16)),
            _ => None,
        }))
        .await;
        let Ok(session) = connect(&server).await else {
            panic!("the app's own hello is plain: the session opens");
        };
        let Some(Err(e)) = bounded(read_page(&session)).await else {
            panic!("a 256 MiB getMore reply must fail the read");
        };
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    });
}

/// A real handshake (48,000,000 bytes), then a reply that announces 48,000,000 bytes, sends
/// a few and stalls. The published driver set the whole length aside at once (+46 MiB of
/// address space before a byte of the body came); the vendored copy grows with the bytes
/// received (#770): flat. Nothing in the driver ends such a read (it has no socket timeout,
/// `maxTimeMS` is the server's own): the read waits until it is cancelled, here by the
/// test's 3 s, in the app by the user's cancel or the connection closing.
#[test]
fn stalled_reply_sets_nothing_aside() {
    in_child("stalled_reply_sets_nothing_aside", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "find").then(|| Wire::Announce {
                length: 48_000_000,
                op: OP_MSG,
                then: Vec::new(),
                zeros: 100,
            })
        })
        .await;
        bounded_with(Some(MAX_RESERVED_KIB), async {
            assert!(read_page(&session).await.is_none(), "the read must still be waiting");
        })
        .await;
    });
}
