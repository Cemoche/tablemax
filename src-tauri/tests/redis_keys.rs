//! The key browser of the Redis driver against the test server (`TABLEMAX_TEST_REDIS_URLS`,
//! user `default`; `TABLEMAX_TEST_REDIS_READER_URL`, ACL user `reader`): logical
//! databases, `SCAN` pages (never `KEYS`), key headers, the key delete and its safe mode.
//!
//! Each test makes its keys under `tmx:<uuid>:` and deletes them; the big volumes
//! (200,000 keys) go to databases of their own (9, 10), emptied by their test, and the
//! keyspace counts are read in database 12, used by that test only.
mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{redis_params, redis_reader_url, redis_urls};
use redis::aio::MultiplexedConnection;
use tablemax_lib::driver::keyvalue::{KeyEntry, KeyScan, KeyValueSession};
use tablemax_lib::driver::redis::key::{escape, unescape};
use tablemax_lib::driver::redis::keys::{SCAN_COUNT, SCAN_WANT};
use tablemax_lib::driver::{self, AnySession, ConnectParams, ObjectRef};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::flags::AppFlags;
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{
    ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, RedisSettings,
};

fn flags() -> AppFlags {
    AppFlags {
        redis: true,
        ..AppFlags::default()
    }
}

async fn connect(p: &ConnectParams) -> AppResult<Arc<dyn KeyValueSession>> {
    let s = driver::connect_with(p, flags()).await?;
    assert!(matches!(s, AnySession::KeyValue(_)));
    Ok(s.key_value()?.clone())
}

/// A connection of the test itself (redis-rs), on database `db`.
async fn admin(db: u32) -> MultiplexedConnection {
    let config = redis::AsyncConnectionConfig::new()
        .set_response_timeout(None)
        .set_connection_timeout(None);
    let mut con = redis::Client::open(redis_urls()[0].as_str())
        .unwrap()
        .get_multiplexed_async_connection_with_config(&config)
        .await
        .unwrap();
    run(&mut con, &[b"SELECT", db.to_string().as_bytes()]).await;
    con
}

async fn run(con: &mut MultiplexedConnection, args: &[&[u8]]) -> redis::Value {
    let mut c = redis::cmd(std::str::from_utf8(args[0]).unwrap());
    for a in &args[1..] {
        c.arg(*a);
    }
    c.query_async(con).await.unwrap()
}

/// A unique key prefix for one test (`tmx:<uuid>:`) and its uuid.
fn prefix() -> (String, String) {
    let id = uuid::Uuid::new_v4().simple().to_string();
    (format!("tmx:{id}:"), id)
}

fn object(db: u32, escaped: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(format!("db{db}")),
        name: escaped.into(),
    }
}

fn scan(cursor: &str, search: &str, kind: Option<&str>) -> KeyScan {
    KeyScan {
        cursor: cursor.into(),
        search: search.into(),
        kind: kind.map(String::from),
    }
}

/// Every page of a scan until the cursor `"0"`, duplicates removed, and the number of
/// pages.
async fn scan_all(
    s: &dyn KeyValueSession,
    db: u32,
    search: &str,
    kind: Option<&str>,
) -> (Vec<KeyEntry>, usize) {
    let mut cursor = "0".to_string();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut pages = 0;
    loop {
        let page = s.scan_keys(db, &scan(&cursor, search, kind)).await.unwrap();
        pages += 1;
        for k in page.keys {
            if seen.insert(k.key.clone()) {
                out.push(k);
            }
        }
        if page.cursor == "0" {
            return (out, pages);
        }
        cursor = page.cursor;
    }
}

/// `n` string keys `<p><i>` in the admin connection's database, by `MSET`s of 10,000.
async fn fill(con: &mut MultiplexedConnection, p: &str, n: usize) {
    for start in (0..n).step_by(10_000) {
        let mut c = redis::cmd("MSET");
        for i in start..(start + 10_000).min(n) {
            c.arg(format!("{p}{i}")).arg("v");
        }
        let _: () = c.query_async(con).await.unwrap();
    }
}

fn names(keys: &[KeyEntry]) -> Vec<String> {
    let mut out: Vec<String> = keys.iter().map(|k| k.key.clone()).collect();
    out.sort();
    out
}

#[tokio::test]
async fn keyspace_counts_per_database() {
    for url in redis_urls() {
        let s = connect(&redis_params(&url)).await.unwrap();
        let before = s.keyspace().await.unwrap();
        assert_eq!(before.len(), 16, "one entry per database, empty ones too");
        assert_eq!(before[12].schema, "db12");
        let mut con = admin(12).await;
        let (p, _) = prefix();
        let (a, b, c) = (format!("{p}a"), format!("{p}b"), format!("{p}c"));
        run(&mut con, &[b"SET", a.as_bytes(), b"1"]).await;
        run(&mut con, &[b"SET", b.as_bytes(), b"1"]).await;
        run(&mut con, &[b"SET", c.as_bytes(), b"1", b"PX", b"600000"]).await;
        let after = s.keyspace().await.unwrap();
        assert_eq!(after[12].keys, before[12].keys + 3);
        assert_eq!(after[12].expires, before[12].expires + 1);
        run(&mut con, &[b"DEL", a.as_bytes(), b.as_bytes(), c.as_bytes()]).await;
        // The reader may not run INFO: DBSIZE per database instead.
        let reader = connect(&redis_params(&redis_reader_url())).await.unwrap();
        let listed = reader.keyspace().await.unwrap();
        assert_eq!(listed.len(), 16);
        assert_eq!(listed[12].keys, before[12].keys);
        s.close().await.unwrap();
        reader.close().await.unwrap();
    }
}

#[tokio::test]
async fn scan_pages_cover_every_key_once_after_dedup() {
    for url in redis_urls() {
        let mut con = admin(9).await;
        run(&mut con, &[b"FLUSHDB"]).await;
        fill(&mut con, "tmx:big:", 200_000).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let (keys, pages) = scan_all(s.as_ref(), 9, "", None).await;
        assert_eq!(keys.len(), 200_000);
        let expected: HashSet<String> = (0..200_000).map(|i| format!("tmx:big:{i}")).collect();
        let got: HashSet<String> = keys.iter().map(|k| k.key.clone()).collect();
        assert_eq!(got, expected);
        assert!(keys.iter().all(|k| k.kind == "string" && k.ttl_ms.is_none()));
        assert!(pages >= 100, "{pages} pages");
        run(&mut con, &[b"FLUSHDB"]).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn scan_respects_want_and_budget() {
    for url in redis_urls() {
        let mut con = admin(10).await;
        run(&mut con, &[b"FLUSHDB"]).await;
        fill(&mut con, "tmx:many:", 200_000).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        // What a call guarantees: at most the cap (SCAN_WANT, plus what the last round
        // brought), a cursor to resume from while the scan is not over, and resuming
        // reaches every key. (How many keys one call holds depends on the time budget.)
        let cap = SCAN_WANT + SCAN_COUNT as usize * 2;
        let mut cursor = "0".to_string();
        let mut all = HashSet::new();
        let mut first = true;
        loop {
            let page = s.scan_keys(10, &scan(&cursor, "", None)).await.unwrap();
            assert!(page.keys.len() <= cap, "{}", page.keys.len());
            if first {
                assert_ne!(page.cursor, "0", "a partial page says where to go on");
                first = false;
            }
            all.extend(page.keys.into_iter().map(|k| k.key));
            if page.cursor == "0" {
                break;
            }
            cursor = page.cursor;
        }
        assert_eq!(all.len(), 200_000);
        // A pattern nothing matches: each call gives the hand back quickly, finished or
        // with a cursor to go on from.
        let mut cursor = "0".to_string();
        loop {
            let start = Instant::now();
            let page = s
                .scan_keys(10, &scan(&cursor, "no-such-key-anywhere", None))
                .await
                .unwrap();
            assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
            assert!(page.keys.is_empty());
            if page.cursor == "0" {
                break;
            }
            cursor = page.cursor;
        }
        run(&mut con, &[b"FLUSHDB"]).await;
        s.close().await.unwrap();
    }
}

/// `calls` of `cmdstat_keys` in `INFO commandstats` (0 when never run).
async fn keys_calls(con: &mut MultiplexedConnection) -> u64 {
    let info = match run(con, &[b"INFO", b"commandstats"]).await {
        redis::Value::BulkString(b) => String::from_utf8(b).unwrap(),
        redis::Value::VerbatimString { text, .. } => text,
        other => panic!("{other:?}"),
    };
    info.lines()
        .find_map(|l| l.strip_prefix("cmdstat_keys:calls="))
        .and_then(|rest| rest.split(',').next())
        .map_or(0, |n| n.parse().unwrap())
}

#[tokio::test]
async fn scan_never_sends_keys() {
    for url in redis_urls() {
        let mut con = admin(0).await;
        let (p, _) = prefix();
        let k = format!("{p}k");
        run(&mut con, &[b"SET", k.as_bytes(), b"1"]).await;
        let before = keys_calls(&mut con).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let (all, _) = scan_all(s.as_ref(), 0, "", None).await;
        assert!(all.iter().any(|e| e.key == k));
        scan_all(s.as_ref(), 0, &format!("{p}*"), Some("string")).await;
        s.key_info(0, k.as_bytes()).await.unwrap();
        s.keyspace().await.unwrap();
        assert_eq!(keys_calls(&mut con).await, before);
        run(&mut con, &[b"DEL", k.as_bytes()]).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn pattern_and_type_filters() {
    for url in redis_urls() {
        let mut con = admin(0).await;
        let (p, _) = prefix();
        let (a1, a2, b1) = (format!("{p}a:1"), format!("{p}a:2"), format!("{p}b:1"));
        run(&mut con, &[b"SET", a1.as_bytes(), b"x"]).await;
        run(&mut con, &[b"HSET", a2.as_bytes(), b"f", b"v"]).await;
        run(&mut con, &[b"SET", b1.as_bytes(), b"x"]).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let glob = format!("{p}a:*");
        let (keys, _) = scan_all(s.as_ref(), 0, &glob, None).await;
        assert_eq!(names(&keys), [a1.clone(), a2.clone()]);
        let (keys, _) = scan_all(s.as_ref(), 0, &glob, Some("hash")).await;
        assert_eq!(names(&keys), [a2.as_str()]);
        assert_eq!(keys[0].kind, "hash");
        let (keys, _) = scan_all(s.as_ref(), 0, &format!("{p}*"), Some("string")).await;
        assert_eq!(names(&keys), [a1.clone(), b1.clone()]);
        let e = s
            .scan_keys(0, &scan("x", "", None))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        run(&mut con, &[b"DEL", a1.as_bytes(), a2.as_bytes(), b1.as_bytes()]).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn contains_search_ignores_case() {
    for url in redis_urls() {
        let mut con = admin(0).await;
        let (p, id) = prefix();
        let (hit, miss) = (format!("{p}MyUser:1"), format!("{p}other"));
        run(&mut con, &[b"SET", hit.as_bytes(), b"x"]).await;
        run(&mut con, &[b"SET", miss.as_bytes(), b"x"]).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let (keys, _) = scan_all(s.as_ref(), 0, &format!("{id}:myUSER"), None).await;
        assert_eq!(names(&keys), [hit.as_str()]);
        run(&mut con, &[b"DEL", hit.as_bytes(), miss.as_bytes()]).await;
        s.close().await.unwrap();
    }
}

/// Keys of any bytes are listed, opened and deleted exactly: invalid UTF-8, NUL, a line
/// break, spaces, a backslash, a very long name; a key that differs by one byte is left.
#[tokio::test]
async fn binary_keys_round_trip() {
    for url in redis_urls() {
        let mut con = admin(0).await;
        let (p, _) = prefix();
        let mut long = p.as_bytes().to_vec();
        long.extend(std::iter::repeat_n(b'L', 10_000));
        let make = |tail: &[u8]| {
            let mut k = p.as_bytes().to_vec();
            k.extend_from_slice(tail);
            k
        };
        let keys = [
            make(b"\x00\xff:a\\b"),
            make(b"line\nbreak and spaces "),
            make(b"\\x41"),
            long,
        ];
        let sibling = make(b"\x00\xfe:a\\b");
        for k in keys.iter().chain([&sibling]) {
            run(&mut con, &[b"SET", k, b"v"]).await;
        }
        let s = connect(&redis_params(&url)).await.unwrap();
        let (found, _) = scan_all(s.as_ref(), 0, &format!("{p}*"), None).await;
        assert_eq!(found.len(), 5);
        for k in &keys {
            let escaped = escape(k);
            let entry = found.iter().find(|e| e.key == escaped).expect("listed");
            assert!(!entry.key.chars().any(|c| c.is_control()), "{:?}", entry.key);
            let bytes = unescape(&entry.key).unwrap();
            assert_eq!(&bytes, k);
            let info = s.key_info(0, &bytes).await.unwrap();
            assert_eq!((info.key.as_str(), info.length), (escaped.as_str(), Some(1)));
            assert!(s.delete_key(0, &bytes).await.unwrap());
            assert!(!s.delete_key(0, &bytes).await.unwrap(), "gone already");
        }
        let left = run(&mut con, &[b"EXISTS", &sibling]).await;
        assert_eq!(left, redis::Value::Int(1), "the sibling key is untouched");
        run(&mut con, &[b"DEL", &sibling]).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn type_and_ttl_in_pages() {
    for url in redis_urls() {
        let mut con = admin(0).await;
        let (p, _) = prefix();
        let (ttl, plain) = (format!("{p}ttl"), format!("{p}plain"));
        run(&mut con, &[b"SET", ttl.as_bytes(), b"v", b"PX", b"100000"]).await;
        run(&mut con, &[b"RPUSH", plain.as_bytes(), b"a"]).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let (keys, _) = scan_all(s.as_ref(), 0, &format!("{p}*"), None).await;
        let of = |k: &str| keys.iter().find(|e| e.key == k).unwrap().clone();
        let t = of(&ttl);
        assert_eq!(t.kind, "string");
        assert!(t.ttl_ms.is_some_and(|ms| ms > 0 && ms <= 100_000), "{t:?}");
        let l = of(&plain);
        assert_eq!((l.kind.as_str(), l.ttl_ms), ("list", None));
        run(&mut con, &[b"DEL", ttl.as_bytes(), plain.as_bytes()]).await;
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn key_info_fields() {
    for url in redis_urls() {
        let mut con = admin(3).await;
        let (p, _) = prefix();
        let k = |n: &str| format!("{p}{n}");
        run(&mut con, &[b"SET", k("s").as_bytes(), b"hello"]).await;
        run(&mut con, &[b"HSET", k("h").as_bytes(), b"a", b"1", b"b", b"2", b"c", b"3"]).await;
        run(&mut con, &[b"RPUSH", k("l").as_bytes(), b"1", b"2"]).await;
        run(&mut con, &[b"SADD", k("set").as_bytes(), b"a", b"b", b"c", b"d"]).await;
        run(&mut con, &[b"ZADD", k("z").as_bytes(), b"1", b"a"]).await;
        run(&mut con, &[b"XADD", k("x").as_bytes(), b"*", b"f", b"v"]).await;
        run(&mut con, &[b"PEXPIRE", k("s").as_bytes(), b"100000"]).await;
        let s = connect(&redis_params(&url)).await.unwrap();
        let cases = [
            ("s", "string", 5),
            ("h", "hash", 3),
            ("l", "list", 2),
            ("set", "set", 4),
            ("z", "zset", 1),
            ("x", "stream", 1),
        ];
        for (name, kind, length) in cases {
            let info = s.key_info(3, k(name).as_bytes()).await.unwrap();
            assert_eq!(info.key, k(name));
            assert_eq!(info.kind, kind);
            assert_eq!(info.length, Some(length), "{name}");
            assert!(info.encoding.as_deref().is_some_and(|e| !e.is_empty()), "{info:?}");
            assert!(info.memory_bytes.is_some_and(|m| m > 0), "{info:?}");
            if name == "s" {
                assert!(info.ttl_ms.is_some_and(|t| t > 0), "{info:?}");
                assert_eq!(info.encoding.as_deref(), Some("embstr"));
            } else {
                assert_eq!(info.ttl_ms, None);
            }
        }
        // The ACL user `reader`: whatever it is refused is unknown (never 0) and the
        // rest is still read.
        let reader = connect(&redis_params(&redis_reader_url())).await.unwrap();
        let info = reader.key_info(3, k("h").as_bytes()).await.unwrap();
        assert_eq!((info.kind.as_str(), info.length), ("hash", Some(3)));
        assert_ne!(info.memory_bytes, Some(0));
        for n in ["s", "h", "l", "set", "z", "x"] {
            run(&mut con, &[b"DEL", k(n).as_bytes()]).await;
        }
        s.close().await.unwrap();
        reader.close().await.unwrap();
    }
}

#[tokio::test]
async fn missing_key_is_not_found() {
    for url in redis_urls() {
        let s = connect(&redis_params(&url)).await.unwrap();
        let (p, _) = prefix();
        let e = s.key_info(0, format!("{p}none").as_bytes()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        assert!(!s.delete_key(0, format!("{p}none").as_bytes()).await.unwrap());
        let e = s.key_info(99, b"k").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        s.close().await.unwrap();
    }
}

/// Two scans at once on databases 1 and 2 of one session: each gets its own keys.
#[tokio::test]
async fn pipelines_select_their_db() {
    for url in redis_urls() {
        let (p, _) = prefix();
        let mut one = admin(1).await;
        let mut two = admin(2).await;
        for i in 0..50 {
            run(&mut one, &[b"SET", format!("{p}one:{i}").as_bytes(), b"1"]).await;
            run(&mut two, &[b"SET", format!("{p}two:{i}").as_bytes(), b"2"]).await;
        }
        let s = connect(&redis_params(&url)).await.unwrap();
        let search = format!("{p}*");
        for _ in 0..5 {
            let (a, b) = tokio::join!(
                scan_all(s.as_ref(), 1, &search, None),
                scan_all(s.as_ref(), 2, &search, None)
            );
            assert_eq!(a.0.len(), 50);
            assert_eq!(b.0.len(), 50);
            assert!(a.0.iter().all(|k| k.key.starts_with(&format!("{p}one:"))));
            assert!(b.0.iter().all(|k| k.key.starts_with(&format!("{p}two:"))));
        }
        for i in 0..50 {
            run(&mut one, &[b"DEL", format!("{p}one:{i}").as_bytes()]).await;
            run(&mut two, &[b"DEL", format!("{p}two:{i}").as_bytes()]).await;
        }
        s.close().await.unwrap();
    }
}

#[tokio::test]
async fn reader_can_scan_but_not_delete() {
    let mut con = admin(0).await;
    let (p, _) = prefix();
    let k = format!("{p}kept");
    run(&mut con, &[b"SET", k.as_bytes(), b"1"]).await;
    let reader = connect(&redis_params(&redis_reader_url())).await.unwrap();
    let (keys, _) = scan_all(reader.as_ref(), 0, &format!("{p}*"), None).await;
    assert_eq!(names(&keys), [k.as_str()]);
    let e = reader.delete_key(0, k.as_bytes()).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
    assert!(e.message.starts_with("NOPERM"), "{}", e.message);
    assert!(!e.message.contains("tablemax"), "no password: {}", e.message);
    assert_eq!(run(&mut con, &[b"EXISTS", k.as_bytes()]).await, redis::Value::Int(1));
    assert!(!reader.is_lost(), "a refusal keeps the connection");
    run(&mut con, &[b"DEL", k.as_bytes()]).await;
    reader.close().await.unwrap();
}

/// A manager with one workspace on the first Redis server, its connection tagged `env`.
async fn workspace(env: EnvTag) -> (Arc<SessionManager>, String, String, tempfile::TempDir) {
    let p = redis_params(&redis_urls()[0]);
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = Arc::new(
        SessionManager::new(
            Arc::new(store),
            Arc::new(MemorySecretStore::new()),
            KnownHosts {
                system: None,
                app: dir.path().join("known_hosts"),
            },
        )
        .with_flags(flags()),
    );
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "redis keys".into(),
        color: "#888".into(),
        env_tag: env,
        kind: p.kind,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database: Some("4".into()),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: p.ssl.clone(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: Some(RedisSettings::default()),
    };
    let saved = mgr
        .save_connection(cfg, p.password.clone(), None)
        .await
        .unwrap();
    let ws = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id;
    (mgr, ws, saved.id, dir)
}

#[tokio::test]
async fn delete_on_prod_needs_confirmation() {
    let (mgr, ws, conn, _dir) = workspace(EnvTag::Prod).await;
    let mut con = admin(4).await;
    let (p, _) = prefix();
    let raw = format!("{p}cart 42\x00").into_bytes();
    run(&mut con, &[b"SET", &raw, b"1"]).await;
    let key = object(4, &escape(&raw));
    // Listed and read through the manager.
    let page = mgr
        .keys_scan(&ws, "db4", &scan("0", &format!("{p}*"), None))
        .await
        .unwrap();
    let mut cursor = page.cursor.clone();
    let mut listed = page.keys;
    while cursor != "0" {
        let next = mgr
            .keys_scan(&ws, "db4", &scan(&cursor, &format!("{p}*"), None))
            .await
            .unwrap();
        listed.extend(next.keys);
        cursor = next.cursor;
    }
    assert!(listed.iter().any(|k| k.key == key.name));
    assert_eq!(mgr.key_info(&ws, &key).await.unwrap().kind, "string");
    assert_eq!(mgr.keyspace_list(&ws).await.unwrap().len(), 16);
    // Not confirmed: refused before anything is sent.
    let e = mgr.key_delete(&ws, &key, false).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::ConfirmationRequired, "0"));
    assert_eq!(run(&mut con, &[b"EXISTS", &raw]).await, redis::Value::Int(1));
    // Confirmed: deleted, once; a second delete finds nothing.
    assert!(mgr.key_delete(&ws, &key, true).await.unwrap());
    assert_eq!(run(&mut con, &[b"EXISTS", &raw]).await, redis::Value::Int(0));
    assert!(!mgr.key_delete(&ws, &key, true).await.unwrap());
    // The history holds the command as redis-cli would read it back.
    let expected = format!("UNLINK \"{p}cart 42\\x00\"");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let history = mgr.history_list(&conn, None, 100).await.unwrap();
        if history.iter().filter(|h| h.sql == expected).count() == 2 {
            break;
        }
        assert!(Instant::now() < deadline, "{history:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    mgr.close_workspace(&ws).await.unwrap();
}
