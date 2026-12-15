//! A MongoDB server that answers with a reply nested a million levels deep (#619): every
//! read gets a clean error, and the process lives on. The server is the fake of
//! `common/fake_mongo.rs` (no database needed).
//!
//! A stack overflow aborts the whole process, so each case runs in a child process (this
//! test binary again, the case's name in [`CHILD`]): a regression fails that one test,
//! with the child's "has overflowed its stack" in the message, instead of killing the run.
//! The child drives the session on the runtime the app uses (tokio, multi-thread): the
//! handshake and heartbeats run on its 2 MiB workers, while command replies are decoded where
//! the future is polled, here the libtest thread inside `block_on` (2 MiB as well).
mod common;
#[path = "common/fake_mongo.rs"]
mod fake_mongo;

use std::future::Future;
use std::process::Command;
use std::sync::Arc;

use fake_mongo::{Answer, FakeMongo};
use mongodb::bson::{Document, RawArrayBuf, RawDocumentBuf, Timestamp, doc};
use tablemax_lib::driver::mongo::connect_mongo;
use tablemax_lib::driver::mongo::query::DocumentQuery;
use tablemax_lib::driver::{DocumentSession, ObjectRef};
use tablemax_lib::error::{AppError, ErrorKind};

/// Names the case a child process runs.
const CHILD: &str = "TABLEMAX_DEEP_REPLY_CASE";
/// A million levels: 8 MB of reply, under the 16 MiB of a BSON document.
const LEVELS: usize = 1_000_000;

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
        // The child of another case of the same test.
        Ok(_) => return,
        Err(_) => {}
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the case {name} failed ({}):\n{stdout}\n{stderr}",
        out.status
    );
}

fn answer(f: impl Fn(&str, &Document) -> Option<Vec<u8>> + Send + Sync + 'static) -> Answer {
    Arc::new(f)
}

/// The fake's own reply to `name` with a deep field added.
fn deep_reply(base: Document) -> Vec<u8> {
    fake_mongo::with_deep(&base, "deep", LEVELS)
}

async fn connect(server: &FakeMongo) -> Result<Arc<dyn DocumentSession>, AppError> {
    let mut p = common::mongo_params(&format!("mongodb://127.0.0.1:{}/test", server.addr.port()));
    if let Some(m) = p.mongo.as_mut() {
        m.options = vec![("serverSelectionTimeoutMS".into(), "3000".into())];
    }
    Ok(connect_mongo(&p).await?.documents()?.clone())
}

/// [`connect`] with a user and a (fake) password: the driver authenticates each connection.
async fn connect_with_auth(server: &FakeMongo) -> Result<Arc<dyn DocumentSession>, AppError> {
    let url = format!("mongodb://u:fixture-pass@127.0.0.1:{}/test", server.addr.port());
    let mut p = common::mongo_params(&url);
    if let Some(m) = p.mongo.as_mut() {
        m.options = vec![("serverSelectionTimeoutMS".into(), "3000".into())];
    }
    Ok(connect_mongo(&p).await?.documents()?.clone())
}

/// An authentication failure (`ok: 0`) with a field `levels` documents deep: the driver
/// reads it again through serde's `from_bson` (flattened, buffered) for its error.
fn auth_failure(levels: usize) -> Vec<u8> {
    fake_mongo::with_deep(
        &doc! { "ok": 0.0, "errmsg": "Authentication failed.", "code": 18, "codeName": "AuthenticationFailed" },
        "deep",
        levels,
    )
}

/// A failed connection attempt: an error of the connection or of the authentication, the
/// process alive. At the limit the reply is decoded and the driver reports the server's own
/// message (it read the reply again through `from_bson` to get there).
fn assert_connect_failed(r: Result<Arc<dyn DocumentSession>, AppError>, at_limit: bool) {
    let Err(e) = r else {
        panic!("a failed authentication must fail the connection");
    };
    assert!(matches!(e.kind, ErrorKind::Auth | ErrorKind::Connection), "{:?}: {}", e.kind, e.message);
    if at_limit {
        assert_eq!(e.kind, ErrorKind::Auth, "{}", e.message);
        assert!(e.message.contains("Authentication failed."), "{}", e.message);
    }
}

fn obj() -> ObjectRef {
    ObjectRef {
        schema: Some("test".into()),
        name: "c".into(),
    }
}

/// The error of a deep reply: says so, never a crash.
fn assert_refused<T>(r: Result<T, AppError>) {
    let Err(e) = r else {
        panic!("a deep reply must fail");
    };
    assert!(
        e.message.contains("nested too deeply") || e.message.contains("nested deeper than"),
        "unexpected error: {:?} {}",
        e.kind,
        e.message
    );
    assert_ne!(e.kind, ErrorKind::Cancelled);
}

/// A cursor reply whose first document holds a deep field (built from bytes: no recursion).
fn cursor_with_deep_document(ns: &str) -> Vec<u8> {
    let mut d = RawDocumentBuf::new();
    d.append("_id", 1);
    d.append(
        "deep",
        RawDocumentBuf::from_bytes(fake_mongo::nested(LEVELS)).unwrap(),
    );
    let mut batch = RawArrayBuf::new();
    batch.push(d);
    let mut cursor = RawDocumentBuf::new();
    cursor.append("id", 0_i64);
    cursor.append("ns", ns);
    cursor.append("firstBatch", batch);
    let mut reply = RawDocumentBuf::new();
    reply.append("cursor", cursor);
    reply.append("ok", 1.0);
    reply.into_bytes()
}

// --- Connecting: the driver's handshake, then `hello` and `buildInfo` ---

#[test]
fn deep_handshake_reply() {
    in_child("deep_handshake_reply", || async {
        let server = fake_mongo::start(answer(|name, _| {
            (name == "isMaster").then(|| deep_reply(fake_mongo::hello()))
        }))
        .await;
        // The driver reads the handshake itself and keeps only "invalid server response"
        // of why it failed (`into_hello_reply`): a connection error, not a crash.
        let Err(e) = connect(&server).await else {
            panic!("a deep handshake reply must fail");
        };
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(
            e.message.contains("invalid server response")
                || e.message.contains("nested too deeply"),
            "{}",
            e.message
        );
    });
}

/// `saslStart` refused (`ok: 0`) with a deep body: at the limit the driver decodes it, then
/// reads it again through `from_bson` (`sasl.rs`, `validate_command_success`); a million
/// levels deep, the decoding refuses it.
#[test]
fn deep_sasl_error_reply() {
    use mongodb::bson::nesting::MAX_NESTING;
    for (case, levels) in [("at_limit", MAX_NESTING - 1), ("million", LEVELS)] {
        let name = format!("deep_sasl_error_reply_{case}");
        in_child_named("deep_sasl_error_reply", &name, move || async move {
            let server = fake_mongo::start(answer(move |name, _| {
                (name == "saslStart").then(|| auth_failure(levels))
            }))
            .await;
            assert_connect_failed(connect_with_auth(&server).await, levels < LEVELS);
        });
    }
}

/// The same failure as the handshake's `speculativeAuthenticate` (`hello` reply, top level
/// and that document: two levels fewer for the body).
#[test]
fn deep_speculative_authenticate_reply() {
    use mongodb::bson::nesting::MAX_NESTING;
    for (case, levels) in [("at_limit", MAX_NESTING - 2), ("million", LEVELS)] {
        let name = format!("deep_speculative_authenticate_reply_{case}");
        in_child_named("deep_speculative_authenticate_reply", &name, move || async move {
            let server = fake_mongo::start(answer(move |name, _| {
                matches!(name, "isMaster" | "hello").then(|| {
                    let mut reply = RawDocumentBuf::from_document(&fake_mongo::hello()).unwrap();
                    reply.append(
                        "speculativeAuthenticate",
                        RawDocumentBuf::from_bytes(auth_failure(levels)).unwrap(),
                    );
                    reply.into_bytes()
                })
            }))
            .await;
            assert_connect_failed(connect_with_auth(&server).await, levels < LEVELS);
        });
    }
}

#[test]
fn deep_hello_reply() {
    in_child("deep_hello_reply", || async {
        let server = fake_mongo::start(answer(|name, _| {
            (name == "hello").then(|| deep_reply(fake_mongo::hello()))
        }))
        .await;
        assert_refused(connect(&server).await);
    });
}

#[test]
fn deep_build_info_reply() {
    in_child("deep_build_info_reply", || async {
        let server = fake_mongo::start(answer(|name, _| {
            (name == "buildInfo").then(|| deep_reply(doc! { "version": "7.0.0", "ok": 1.0 }))
        }))
        .await;
        assert_refused(connect(&server).await);
    });
}

/// `$clusterTime` comes with every reply of a replica set; the driver keeps its signature.
#[test]
fn deep_cluster_time_signature() {
    in_child("deep_cluster_time_signature", || async {
        let server = fake_mongo::start(answer(|name, _| {
            (name == "buildInfo").then(|| {
                let base = doc! { "version": "7.0.0", "ok": 1.0 };
                let mut ct = RawDocumentBuf::new();
                ct.append(
                    "clusterTime",
                    Timestamp {
                        time: 1,
                        increment: 1,
                    },
                );
                ct.append(
                    "signature",
                    RawDocumentBuf::from_bytes(fake_mongo::nested(LEVELS)).unwrap(),
                );
                let mut reply = RawDocumentBuf::from_document(&base).unwrap();
                reply.append("$clusterTime", ct);
                reply.into_bytes()
            })
        }))
        .await;
        assert_refused(connect(&server).await);
    });
}

#[test]
fn deep_error_reply() {
    in_child("deep_error_reply", || async {
        let server = fake_mongo::start(answer(|name, _| {
            (name == "buildInfo").then(|| {
                deep_reply(doc! { "ok": 0.0, "errmsg": "no", "code": 8000, "codeName": "X" })
            })
        }))
        .await;
        assert_refused(connect(&server).await);
    });
}

// --- Reads of an open session ---

/// Connects with the fake's own answers, then lets `f` answer the reads.
async fn session_with(
    f: impl Fn(&str, &Document) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (FakeMongo, Arc<dyn DocumentSession>) {
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let on = armed.clone();
    let server = fake_mongo::start(answer(move |name, cmd| {
        if on.load(std::sync::atomic::Ordering::SeqCst) {
            f(name, cmd)
        } else {
            None
        }
    }))
    .await;
    let Ok(session) = connect(&server).await else {
        panic!("the fake answers plainly until armed");
    };
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    (server, session)
}

#[test]
fn deep_db_stats_reply() {
    in_child("deep_db_stats_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "dbStats").then(|| deep_reply(doc! { "db": "test", "ok": 1.0 }))
        })
        .await;
        assert_refused(session.database_stats("test").await);
    });
}

/// A code with scope recurses through its own serde path (`$code`, then the scope): a chain
/// of them in a reply the driver decodes whole.
#[test]
fn deep_code_with_scope_reply() {
    in_child("deep_code_with_scope_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "dbStats").then(|| {
                let mut reply = RawDocumentBuf::new();
                reply.append("db", "test");
                reply.append(
                    "deep",
                    RawDocumentBuf::from_bytes(fake_mongo::nested_code(LEVELS)).unwrap(),
                );
                reply.append("ok", 1.0);
                reply.into_bytes()
            })
        })
        .await;
        assert_refused(session.database_stats("test").await);
    });
}

#[test]
fn deep_explain_reply() {
    in_child("deep_explain_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "explain").then(|| {
                deep_reply(doc! {
                    "queryPlanner": { "winningPlan": { "stage": "COLLSCAN" } }, "ok": 1.0,
                })
            })
        })
        .await;
        assert_refused(
            session
                .explain(&obj(), &DocumentQuery::default(), 0, 10)
                .await,
        );
    });
}

#[test]
fn deep_list_collections_reply() {
    in_child("deep_list_collections_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "listCollections").then(|| deep_reply(fake_mongo::cursor("test.$cmd", vec![])))
        })
        .await;
        // A field beside the cursor is not data: skipped by the driver, or refused.
        match session.list_objects(Some("test")).await {
            Ok(objects) => assert!(objects.is_empty(), "{objects:?}"),
            Err(e) => assert_refused::<()>(Err(e)),
        }
    });
}

#[test]
fn deep_collection_in_list_collections() {
    in_child("deep_collection_in_list_collections", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "listCollections").then(|| cursor_with_deep_document("test.$cmd"))
        })
        .await;
        assert_refused(session.list_objects(Some("test")).await);
    });
}

#[test]
fn deep_list_databases_reply() {
    in_child("deep_list_databases_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "listDatabases").then(|| {
                deep_reply(doc! { "databases": [{ "name": "test" }], "totalSize": 1, "ok": 1.0 })
            })
        })
        .await;
        // Listing databases may be refused to an account: the connection's own database
        // is then the list (`list_schemas`), as here.
        match session.list_databases().await {
            Ok(names) => assert_eq!(names, vec!["test".to_string()]),
            Err(e) => assert_refused::<()>(Err(e)),
        }
    });
}

#[test]
fn deep_find_reply() {
    in_child("deep_find_reply", || async {
        let (_s, session) = session_with(|name, _| {
            (name == "find")
                .then(|| deep_reply(fake_mongo::cursor("test.c", vec![doc! {"_id": 1}])))
        })
        .await;
        // A field beside the cursor is not data: skipped by the driver, or refused.
        match session
            .find_page(&obj(), &DocumentQuery::default(), 0, 10, &[])
            .await
        {
            Ok(page) => assert_eq!(page.rows.len(), 1),
            Err(e) => assert_refused::<()>(Err(e)),
        }
    });
}

#[test]
fn deep_document_in_find() {
    in_child("deep_document_in_find", || async {
        let (_s, session) =
            session_with(|name, _| (name == "find").then(|| cursor_with_deep_document("test.c")))
                .await;
        assert_refused(
            session
                .find_page(&obj(), &DocumentQuery::default(), 0, 10, &[])
                .await,
        );
    });
}

#[test]
fn deep_count_reply() {
    in_child("deep_count_reply", || async {
        let (_s, session) = session_with(|name, _| {
            matches!(name, "count" | "aggregate")
                .then(|| deep_reply(doc! { "n": 1, "cursor": { "id": 0_i64, "ns": "test.c", "firstBatch": [{"n": 1}] }, "ok": 1.0 }))
        })
        .await;
        let q = DocumentQuery {
            filter: "{\"a\": 1}".into(),
            ..Default::default()
        };
        assert_refused(session.count(&obj(), &q, 1000).await);
        assert_refused(session.count(&obj(), &DocumentQuery::default(), 1000).await);
    });
}

#[test]
fn deep_collection_info_replies() {
    in_child("deep_collection_info_replies", || async {
        let (_s, session) = session_with(|name, _| {
            matches!(name, "listIndexes" | "aggregate").then(|| cursor_with_deep_document("test.c"))
        })
        .await;
        // A part that cannot be read is listed as unavailable, never shown as empty.
        let info = session.collection_info(&obj()).await.unwrap();
        assert_eq!(info.unavailable.len(), 3, "{info:?}");
        for part in &info.unavailable {
            assert!(part.message.contains("nested"), "{}", part.message);
        }
    });
}

#[test]
fn a_plain_server_still_reads() {
    in_child("a_plain_server_still_reads", || async {
        let (_s, session) = session_with(|_, _| None).await;
        let page = session
            .find_page(&obj(), &DocumentQuery::default(), 0, 10, &[])
            .await
            .unwrap();
        assert_eq!(page.rows.len(), 1);
        let objects = session.list_objects(Some("test")).await.unwrap();
        assert_eq!(objects.len(), 1);
    });
}
