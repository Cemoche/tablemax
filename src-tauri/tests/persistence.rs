//! Query history, saved queries and session state (SQLite store + queries folder).
//! No database server needed: the manager tests run against a SQLite file.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::history::{self, HISTORY_CAP, NewHistoryEntry};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::saved_queries;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::session_state;
use tablemax_lib::ssh::config::SshConfigFile;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{
    ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, SCHEMA_VERSION,
};

fn entry(conn: &str, sql: &str, at: i64) -> NewHistoryEntry {
    NewHistoryEntry {
        connection_id: conn.into(),
        sql: sql.into(),
        executed_at: at,
        elapsed_ms: Some(3),
        rows: Some(1),
        error: None,
    }
}

fn open_store(dir: &tempfile::TempDir) -> ConnectionStore {
    ConnectionStore::open(&dir.path().join("app.db")).unwrap()
}

fn user_version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn migration_v1_to_v2_keeps_connections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    {
        // A Plan 1/2 database: schema version 1, one saved connection.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE connections(id TEXT PRIMARY KEY, name TEXT NOT NULL, config_json TEXT NOT NULL);
             PRAGMA user_version = 1;",
        )
        .unwrap();
        c.execute(
            "INSERT INTO connections(id, name, config_json) VALUES('c1', 'old', ?1)",
            [
                r##"{"id":"c1","name":"old","color":"#888","envTag":"dev","kind":"postgres",
              "host":"localhost","port":5432,"user":"u","database":null,"sqlitePath":null,
              "passwordMode":"keyring","group":null}"##,
            ],
        )
        .unwrap();
    }
    assert_eq!(user_version(&path), 1);
    let store = ConnectionStore::open(&path).unwrap();
    assert_eq!(user_version(&path), SCHEMA_VERSION);
    assert_eq!(store.list().unwrap().len(), 1);
    assert_eq!(store.get("c1").unwrap().name, "old");
    // The new tables work, and reopening is a no-op.
    history::record(&store, entry("c1", "select 1", 1)).unwrap();
    drop(store);
    let store = ConnectionStore::open(&path).unwrap();
    assert_eq!(history::list(&store, "c1", None, 10).unwrap().len(), 1);
    assert_eq!(session_state::load_session(&store).unwrap(), None);
}

#[test]
fn history_cap_prunes_oldest() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    for i in 0..1005 {
        history::record(&store, entry("c1", &format!("select {i}"), i)).unwrap();
    }
    history::record(&store, entry("other", "select 'keep'", 0)).unwrap();
    let all = history::list(&store, "c1", None, 5000).unwrap();
    assert_eq!(HISTORY_CAP, 1000);
    assert_eq!(all.len(), 1000);
    assert_eq!(all.first().unwrap().sql, "select 1004");
    assert_eq!(all.last().unwrap().sql, "select 5", "the 5 oldest are gone");
    // The cap is per connection.
    assert_eq!(history::list(&store, "other", None, 10).unwrap().len(), 1);
}

#[test]
fn history_search_and_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    history::record(&store, entry("c1", "SELECT * FROM Orders", 10)).unwrap();
    history::record(&store, entry("c1", "update users set x = 1", 20)).unwrap();
    history::record(&store, entry("c1", "select * from orders where id = 1", 30)).unwrap();
    history::record(&store, entry("c2", "select * from orders", 40)).unwrap();
    let all = history::list(&store, "c1", None, 10).unwrap();
    let ats: Vec<i64> = all.iter().map(|e| e.executed_at).collect();
    assert_eq!(ats, [30, 20, 10], "most recent first");
    let found = history::list(&store, "c1", Some("ORDERS"), 10).unwrap();
    assert_eq!(found.len(), 2, "case-insensitive substring");
    assert_eq!(found[0].executed_at, 30);
    // LIKE wildcards are literal.
    assert!(
        history::list(&store, "c1", Some("%"), 10)
            .unwrap()
            .is_empty()
    );
    assert_eq!(history::list(&store, "c1", None, 2).unwrap().len(), 2);
    assert_eq!(
        history::list(&store, "c1", Some("orders"), 1)
            .unwrap()
            .len(),
        1
    );
    history::clear(&store, "c1").unwrap();
    assert!(history::list(&store, "c1", None, 10).unwrap().is_empty());
    assert_eq!(history::list(&store, "c2", None, 10).unwrap().len(), 1);
}

#[test]
fn history_limit_zero_lists_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    history::record(&store, entry("c1", "select * from orders", 10)).unwrap();
    history::record(&store, entry("c1", "select * from orders o", 20)).unwrap();
    assert!(history::list(&store, "c1", None, 0).unwrap().is_empty());
    assert!(
        history::list(&store, "c1", Some("orders"), 0)
            .unwrap()
            .is_empty(),
        "a search must not return one entry past a zero limit"
    );
}

#[test]
fn history_record_many_only_existing_skips_a_deleted_connection() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let mut kept = ConnectionConfig {
        id: "kept".into(),
        name: "kept".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: DriverKind::Sqlite,
        host: "localhost".into(),
        port: 0,
        user: String::new(),
        database: None,
        sqlite_path: Some("/tmp/kept.db".into()),
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    store.upsert(&kept).unwrap();
    kept.id = "gone".into();
    store.upsert(&kept).unwrap();
    store.delete("gone").unwrap();

    // A batch that finishes after its connection was deleted: the deleted one's
    // entries are skipped, the others are written, in the same call.
    history::record_many(
        &store,
        vec![
            entry("gone", "select 1", 10),
            entry("kept", "select 2", 20),
            entry("gone", "select 3", 30),
        ],
        true,
    )
    .unwrap();
    assert!(history::list(&store, "gone", None, 10).unwrap().is_empty());
    let kept = history::list(&store, "kept", None, 10).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].sql, "select 2");
    // Without the flag (single `record`), nothing is checked.
    history::record_many(&store, vec![entry("gone", "select 4", 40)], false).unwrap();
    assert_eq!(history::list(&store, "gone", None, 10).unwrap().len(), 1);
}

#[test]
fn history_delete_removes_one_entry_of_its_connection() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    history::record(&store, entry("c1", "select 1", 10)).unwrap();
    history::record(&store, entry("c1", "select 2", 20)).unwrap();
    history::record(&store, entry("c2", "select 3", 30)).unwrap();
    let c1 = history::list(&store, "c1", None, 10).unwrap();
    let c2 = history::list(&store, "c2", None, 10).unwrap();
    // An id of another connection is left alone.
    history::delete(&store, "c1", c2[0].id).unwrap();
    assert_eq!(history::list(&store, "c2", None, 10).unwrap().len(), 1);
    history::delete(&store, "c1", c1[0].id).unwrap();
    let left = history::list(&store, "c1", None, 10).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].sql, "select 1");
    // Deleting an entry already gone is not an error.
    history::delete(&store, "c1", c1[0].id).unwrap();
}

#[test]
fn session_too_large() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let big = "x".repeat(5 * 1024 * 1024 + 1);
    let err = session_state::save_session(&store, &big).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Invalid);
    assert_eq!(err.message, "session too large");
    assert_eq!(session_state::load_session(&store).unwrap(), None);
    let max = "x".repeat(5 * 1024 * 1024);
    session_state::save_session(&store, &max).unwrap();
    assert_eq!(
        session_state::load_session(&store).unwrap().unwrap().len(),
        max.len()
    );
}

#[test]
fn corrupt_session_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    // The backend never interprets the JSON: it returns the stored text as is.
    session_state::save_session(&store, "{not json").unwrap();
    assert_eq!(
        session_state::load_session(&store).unwrap().as_deref(),
        Some("{not json")
    );
    session_state::save_session(&store, r#"{"version":1}"#).unwrap();
    assert_eq!(
        session_state::load_session(&store).unwrap().as_deref(),
        Some(r#"{"version":1}"#)
    );
    // A missing table reads as "no session", not as an error.
    drop(store);
    let c = rusqlite::Connection::open(dir.path().join("app.db")).unwrap();
    c.execute_batch("DROP TABLE session_state").unwrap();
    drop(c);
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    assert_eq!(session_state::load_session(&store).unwrap(), None);
}

#[test]
fn saved_query_names_are_confined() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("queries");
    let long = "a".repeat(121);
    let hostile = [
        "",
        "../../etc/passwd",
        "..",
        "a..b",
        "a/b",
        "a\\b",
        "a\0b",
        "con",
        "CON",
        "Prn",
        "aux",
        "NUL",
        "com1",
        "COM9",
        "lpt1",
        "LPT9",
        "con.txt",
        "trailing ",
        "trailing.",
        "name:stream",
        "c:evil",
        "q*",
        "a\nb",
        &long,
        // Windows device names: any extension, trailing spaces, digit 0 and the
        // superscript digits, the console names.
        "nul .x",
        "con ",
        "com0",
        "LPT0",
        "com¹",
        "lpt²",
        "COM³.txt",
        "conin$",
        "CONOUT$",
        "conout$.sql",
    ];
    for name in hostile {
        let err = saved_queries::write(&base, "c1", name, "select 1")
            .expect_err(&format!("{name:?} must be refused"));
        assert_eq!(err.kind, ErrorKind::Invalid, "{name:?}");
        assert_eq!(err.message, "invalid query name", "{name:?}");
        assert!(saved_queries::read(&base, "c1", name).is_err(), "{name:?}");
        assert!(
            saved_queries::delete(&base, "c1", name).is_err(),
            "{name:?}"
        );
        assert!(saved_queries::rename(&base, "c1", name, "ok").is_err());
        assert!(saved_queries::rename(&base, "c1", "ok", name).is_err());
    }
    // Hostile connection ids are refused too.
    for id in ["", "..", "../x", "a/b", ".", "a\\b"] {
        assert!(
            saved_queries::write(&base, id, "ok", "x").is_err(),
            "{id:?}"
        );
        assert!(saved_queries::list(&base, id).is_err(), "{id:?}");
    }
    // Nothing was created anywhere under the tempdir.
    let mut created = Vec::new();
    fn walk(p: &Path, out: &mut Vec<String>) {
        if let Ok(rd) = std::fs::read_dir(p) {
            for e in rd.flatten() {
                out.push(e.path().display().to_string());
                walk(&e.path(), out);
            }
        }
    }
    walk(dir.path(), &mut created);
    assert!(created.is_empty(), "stray files: {created:?}");
    // The longest legal name and an inner dot are fine, and stay in the folder.
    let max = "b".repeat(120);
    saved_queries::write(&base, "c1", &max, "select 1").unwrap();
    saved_queries::write(&base, "c1", "v1.2 report", "select 2").unwrap();
    let mut files = Vec::new();
    walk(dir.path(), &mut files);
    assert!(
        files.iter().all(|f| f.starts_with(base.to_str().unwrap())),
        "{files:?}"
    );
    assert_eq!(saved_queries::list(&base, "c1").unwrap().len(), 2);
}

/// The file name (`<name>.sql`) must fit the 255-byte name limit of ext4 / APFS: a
/// name of 120 multi-byte characters is refused as Invalid, never an Io error.
#[test]
fn saved_query_names_fit_the_file_name_limit() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("queries");
    for name in [
        "日".repeat(120),
        "😀".repeat(120),
        "日".repeat(84), // 252 bytes + ".sql" = 256
        "😀".repeat(63), // 252 bytes
    ] {
        let err = saved_queries::write(&base, "c1", &name, "select 1")
            .expect_err(&format!("{} bytes must be refused", name.len()));
        assert_eq!(err.kind, ErrorKind::Invalid, "{} bytes", name.len());
        assert_eq!(err.message, "invalid query name");
    }
    // The longest names that fit: 251 bytes + ".sql" = 255.
    for name in ["日".repeat(83) + "ab", "😀".repeat(62) + "abc"] {
        assert_eq!(name.len(), 251);
        saved_queries::write(&base, "c1", &name, "select 1").unwrap();
        assert_eq!(saved_queries::read(&base, "c1", &name).unwrap(), "select 1");
    }
    assert_eq!(saved_queries::list(&base, "c1").unwrap().len(), 2);
}

/// A connection delete the app did not live to finish leaves the folder moved aside: the
/// startup pass puts it back when the connection is still saved (nothing overwritten),
/// and removes it when the connection is gone.
#[test]
fn parked_queries_are_recovered_at_startup() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("queries");
    for id in ["kept", "gone", "busy"] {
        saved_queries::write(&base, id, "q", &format!("select '{id}'")).unwrap();
        // The crash: the folder was moved aside, nothing else happened.
        drop(saved_queries::park_connection_dir(&base, id).unwrap());
        assert!(saved_queries::list(&base, id).unwrap().is_empty());
    }
    // Meanwhile a query of the same name was saved again for "busy".
    saved_queries::write(&base, "busy", "q", "select 'new'").unwrap();

    let problems = saved_queries::recover_parked(&base, |id| Ok(id != "gone"));
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(
        saved_queries::read(&base, "kept", "q").unwrap(),
        "select 'kept'"
    );
    let busy: Vec<String> = saved_queries::list(&base, "busy")
        .unwrap()
        .into_iter()
        .map(|q| q.name)
        .collect();
    assert_eq!(busy, ["q", "q (recovered)"]);
    assert_eq!(
        saved_queries::read(&base, "busy", "q").unwrap(),
        "select 'new'"
    );
    assert_eq!(
        saved_queries::read(&base, "busy", "q (recovered)").unwrap(),
        "select 'busy'"
    );
    let mut left: Vec<String> = std::fs::read_dir(&base)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(
        left,
        ["busy", "kept"],
        "the deleted connection's folder is gone"
    );

    // When the store cannot tell, the folder stays where it is, for the next start.
    saved_queries::write(&base, "unsure", "q", "select 1").unwrap();
    drop(saved_queries::park_connection_dir(&base, "unsure").unwrap());
    let problems = saved_queries::recover_parked(&base, |_| {
        Err(AppError::new(ErrorKind::Io, "store unavailable"))
    });
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(base.join(".deleting-unsure").exists());
    // No queries folder at all: nothing to do.
    assert!(saved_queries::recover_parked(&dir.path().join("none"), |_| Ok(true)).is_empty());
}

#[test]
fn saved_query_write_is_atomic_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("queries");
    let sql = "-- été ✓ 日本語\r\nselect 'é';\r\nselect 2;\r\n";
    saved_queries::write(&base, "c1", "Été 日本", sql).unwrap();
    assert_eq!(saved_queries::read(&base, "c1", "Été 日本").unwrap(), sql);
    // The extension is added by the backend, the content stored byte for byte.
    let on_disk = std::fs::read(base.join("c1").join("Été 日本.sql")).unwrap();
    assert_eq!(on_disk, sql.as_bytes());
    // Overwrite replaces the content and leaves no temporary file behind.
    saved_queries::write(&base, "c1", "Été 日本", "select 3").unwrap();
    assert_eq!(
        saved_queries::read(&base, "c1", "Été 日本").unwrap(),
        "select 3"
    );
    let names: Vec<String> = std::fs::read_dir(base.join("c1"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["Été 日本.sql"]);
    // List: sorted by name, with size and modification time.
    saved_queries::write(&base, "c1", "b", "12345").unwrap();
    saved_queries::write(&base, "c1", "a", "").unwrap();
    std::fs::write(base.join("c1").join("notes.txt"), "ignored").unwrap();
    let list = saved_queries::list(&base, "c1").unwrap();
    let got: Vec<&str> = list.iter().map(|q| q.name.as_str()).collect();
    assert_eq!(got, ["a", "b", "Été 日本"]);
    assert_eq!(list[1].size, 5);
    assert!(list[1].modified_at > 1_000_000_000_000);
    // Rename and delete.
    saved_queries::rename(&base, "c1", "b", "c").unwrap();
    assert_eq!(saved_queries::read(&base, "c1", "c").unwrap(), "12345");
    assert_eq!(
        saved_queries::read(&base, "c1", "b").unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        saved_queries::rename(&base, "c1", "a", "c")
            .unwrap_err()
            .kind,
        ErrorKind::Invalid,
        "no silent overwrite"
    );
    // Names that differ only by case. Whether `x` and `X` are one file or two is the file
    // system's answer, not the OS's (ext4: two; APFS and NTFS as installed: one), so the
    // test asks the folder it writes to and checks that answer's rules.
    saved_queries::write(&base, "c1", "x", "lower").unwrap();
    let spellings_of_x = || -> Vec<String> {
        saved_queries::list(&base, "c1")
            .unwrap()
            .into_iter()
            .map(|q| q.name)
            .filter(|n| n.eq_ignore_ascii_case("x"))
            .collect()
    };
    if base.join("c1").join("X.sql").exists() {
        // One file: a rename to the other spelling respells the query, nothing is lost.
        saved_queries::rename(&base, "c1", "x", "X").unwrap();
        assert_eq!(spellings_of_x(), ["X"]);
        assert_eq!(saved_queries::read(&base, "c1", "X").unwrap(), "lower");
        // Another query cannot take a name that differs from it only by case.
        saved_queries::write(&base, "c1", "z", "other").unwrap();
        let err = saved_queries::rename(&base, "c1", "z", "x").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "no silent overwrite");
        assert_eq!(saved_queries::read(&base, "c1", "X").unwrap(), "lower");
        assert_eq!(saved_queries::read(&base, "c1", "z").unwrap(), "other");
        // Saving under the other spelling saves that same query (the frontend asks before
        // it replaces one): still one file, with the new text.
        saved_queries::write(&base, "c1", "x", "again").unwrap();
        assert_eq!(spellings_of_x().len(), 1);
        assert_eq!(saved_queries::read(&base, "c1", "X").unwrap(), "again");
    } else {
        // Two files: case-variants are never clobbered.
        saved_queries::write(&base, "c1", "X", "upper").unwrap();
        let err = saved_queries::rename(&base, "c1", "x", "X").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(saved_queries::read(&base, "c1", "X").unwrap(), "upper");
        assert_eq!(saved_queries::read(&base, "c1", "x").unwrap(), "lower");
        // A case-only rename onto a free name still works.
        saved_queries::rename(&base, "c1", "x", "Y").unwrap();
        assert_eq!(saved_queries::read(&base, "c1", "Y").unwrap(), "lower");
    }
    saved_queries::delete(&base, "c1", "c").unwrap();
    assert_eq!(
        saved_queries::delete(&base, "c1", "c").unwrap_err().kind,
        ErrorKind::NotFound
    );
    // A connection without a folder lists nothing.
    assert!(saved_queries::list(&base, "never").unwrap().is_empty());
}

// ---- through the SessionManager ----

struct Fx {
    dir: tempfile::TempDir,
    db_path: std::path::PathBuf,
    mgr: Arc<SessionManager>,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO items(name) VALUES ('a'), ('b');")
        .unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        known_hosts,
    )
    .with_ssh_config(SshConfigFile::default())
    .with_queries_dir(dir.path().join("queries"));
    Fx {
        dir,
        db_path,
        mgr: Arc::new(mgr),
    }
}

fn sqlite_cfg(fx: &Fx) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: "test".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: DriverKind::Sqlite,
        host: "localhost".into(),
        port: 0,
        user: String::new(),
        database: None,
        sqlite_path: Some(fx.db_path.to_string_lossy().into_owned()),
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

fn sql(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

/// History is written off the batch's path: poll until `n` entries are there.
async fn wait_history(fx: &Fx, conn: &str, n: usize) -> Vec<history::HistoryEntry> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = fx.mgr.history_list(conn, None, 100).await.unwrap();
        if list.len() >= n || Instant::now() > deadline {
            return list;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn execute_batch_records_history() {
    let fx = fixture();
    let saved = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let ws = fx
        .mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap();
    let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    fx.mgr
        .execute_batch(
            &sid,
            sql(&[
                "select * from items",
                "insert into items(name) values ('c')",
                "select * from nope",
                "select 99",
            ]),
            true,
            |_| {},
        )
        .await
        .unwrap();
    // The failing statement stops the batch: three entries, newest first.
    let list = wait_history(&fx, &saved.id, 3).await;
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(list[0].sql, "select * from nope");
    assert!(list[0].error.as_deref().is_some_and(|m| !m.is_empty()));
    assert_eq!(list[0].rows, None);
    assert_eq!(list[1].sql, "insert into items(name) values ('c')");
    assert_eq!(list[1].rows, Some(1), "rows touched");
    assert_eq!(list[1].error, None);
    assert!(list[1].elapsed_ms.is_some());
    assert_eq!(list[2].sql, "select * from items");
    assert_eq!(list[2].rows, Some(2), "rows returned");
    assert!(list.iter().all(|e| e.connection_id == saved.id));
    // Search and clear go through the manager.
    let found = fx
        .mgr
        .history_list(&saved.id, Some("INSERT".into()), 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    fx.mgr.history_clear(&saved.id).await.unwrap();
    assert!(
        fx.mgr
            .history_list(&saved.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn deleting_connection_removes_history_and_queries() {
    let fx = fixture();
    let a = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let b = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    for id in [&a.id, &b.id] {
        fx.mgr.saved_query_write(id, "q", "select 1").await.unwrap();
    }
    let ws = fx
        .mgr
        .open_workspace(&a.id, None, None, None)
        .await
        .unwrap();
    let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    fx.mgr
        .execute_batch(&sid, sql(&["select 1"]), true, |_| {})
        .await
        .unwrap();
    wait_history(&fx, &a.id, 1).await;
    fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();

    fx.mgr.delete_connection(&a.id).await.unwrap();
    assert!(
        fx.mgr
            .history_list(&a.id, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!fx.dir.path().join("queries").join(&a.id).exists());
    // The other connection keeps its queries.
    assert!(
        fx.dir
            .path()
            .join("queries")
            .join(&b.id)
            .join("q.sql")
            .exists()
    );
    assert_eq!(fx.mgr.saved_queries_list(&b.id).await.unwrap().len(), 1);
    // Deleting a connection that has no folder is fine.
    let c = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    fx.mgr.delete_connection(&c.id).await.unwrap();
}

#[tokio::test]
async fn deleting_connection_removes_its_session_tabs() {
    let fx = fixture();
    let a = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let b = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let session = format!(
        r#"{{"version":1,"activeWorkspaceIndex":1,"workspaces":[
            {{"connectionId":"{a}","currentSchema":null,"database":null,"activeTabIndex":0,
              "tabs":[{{"kind":"query","title":"Query 1","sql":"select 'typed in a'"}}]}},
            {{"connectionId":"{b}","currentSchema":null,"database":null,"activeTabIndex":0,
              "tabs":[{{"kind":"query","title":"Query 1","sql":"select 'typed in b'"}}]}}]}}"#,
        a = a.id,
        b = b.id
    );
    fx.mgr.session_save(session).await.unwrap();

    fx.mgr.delete_connection(&a.id).await.unwrap();
    let left: serde_json::Value =
        serde_json::from_str(&fx.mgr.session_load().await.unwrap().unwrap()).unwrap();
    let text = left.to_string();
    assert!(!text.contains("typed in a"), "{text}");
    assert!(!text.contains(&a.id), "{text}");
    assert!(text.contains("typed in b"), "{text}");
    assert_eq!(left["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(left["activeWorkspaceIndex"], 0);

    // The last one: an empty session, still a valid document.
    fx.mgr.delete_connection(&b.id).await.unwrap();
    let left: serde_json::Value =
        serde_json::from_str(&fx.mgr.session_load().await.unwrap().unwrap()).unwrap();
    assert_eq!(left["workspaces"], serde_json::json!([]));
    assert_eq!(left["activeWorkspaceIndex"], serde_json::Value::Null);
}

#[tokio::test]
async fn saved_queries_require_an_existing_connection() {
    let fx = fixture();
    let err = fx
        .mgr
        .saved_query_write("ghost", "q", "select 1")
        .await
        .unwrap_err();
    assert_eq!(err.kind, ErrorKind::NotFound);
    assert!(!fx.dir.path().join("queries").join("ghost").exists());
    let err = fx.mgr.saved_queries_list("../x").await.unwrap_err();
    assert!(matches!(err.kind, ErrorKind::Invalid | ErrorKind::NotFound));
}

#[tokio::test]
async fn session_round_trip_through_the_manager() {
    let fx = fixture();
    assert_eq!(fx.mgr.session_load().await.unwrap(), None);
    fx.mgr
        .session_save(r#"{"version":1,"tabs":[]}"#.into())
        .await
        .unwrap();
    assert_eq!(
        fx.mgr.session_load().await.unwrap().as_deref(),
        Some(r#"{"version":1,"tabs":[]}"#)
    );
}

#[test]
fn wire_shapes_are_camel_case() {
    let h = history::HistoryEntry {
        id: 1,
        connection_id: "c".into(),
        sql: "select 1".into(),
        executed_at: 5,
        elapsed_ms: Some(3),
        rows: None,
        error: None,
    };
    assert_eq!(
        serde_json::to_string(&h).unwrap(),
        r#"{"id":1,"connectionId":"c","sql":"select 1","executedAt":5,"elapsedMs":3,"rows":null,"error":null}"#
    );
    let q = saved_queries::SavedQuery {
        name: "n".into(),
        modified_at: 7,
        size: 2,
    };
    assert_eq!(
        serde_json::to_string(&q).unwrap(),
        r#"{"name":"n","modifiedAt":7,"size":2}"#
    );
}

// Unix only: the folder is made undeletable with a read-only mode, which Windows does not
// have. The Windows variant below holds a file of the folder open instead.
#[cfg(unix)]
#[tokio::test]
async fn failed_queries_cleanup_keeps_the_connection() {
    let fx = fixture();
    let a = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    fx.mgr
        .saved_query_write(&a.id, "q", "select 1")
        .await
        .unwrap();
    // Make the folder undeletable: a read-only parent (skipped when running as root).
    use std::os::unix::fs::PermissionsExt;
    let queries = fx.dir.path().join("queries");
    std::fs::set_permissions(&queries, std::fs::Permissions::from_mode(0o555)).unwrap();
    let denied = std::fs::create_dir(queries.join("probe")).is_err();
    let res = fx.mgr.delete_connection(&a.id).await;
    std::fs::set_permissions(&queries, std::fs::Permissions::from_mode(0o755)).unwrap();
    if denied {
        assert!(res.is_err());
        assert_eq!(
            fx.mgr
                .list_connections()
                .await
                .unwrap()
                .into_iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            std::slice::from_ref(&a.id)
        );
        fx.mgr.delete_connection(&a.id).await.unwrap();
    }
    assert!(!queries.join(&a.id).exists());
}

// Windows variant of the test above: a saved query file held open without any sharing
// (as another program can) cannot be deleted, so the folder cannot be removed.
#[cfg(windows)]
#[tokio::test]
async fn failed_queries_cleanup_keeps_the_connection() {
    let fx = fixture();
    let a = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    fx.mgr
        .saved_query_write(&a.id, "q", "select 1")
        .await
        .unwrap();
    use std::os::windows::fs::OpenOptionsExt;
    let queries = fx.dir.path().join("queries");
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(queries.join(&a.id).join("q.sql"))
        .unwrap();
    let res = fx.mgr.delete_connection(&a.id).await;
    drop(held);
    assert!(res.is_err());
    assert_eq!(
        fx.mgr
            .list_connections()
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.id)
            .collect::<Vec<_>>(),
        std::slice::from_ref(&a.id)
    );
    fx.mgr.delete_connection(&a.id).await.unwrap();
    assert!(!queries.join(&a.id).exists());
}

/// Statements that carry a password (CREATE/ALTER USER … IDENTIFIED BY, SET PASSWORD,
/// PostgreSQL … PASSWORD '…') are never written to the history.
#[test]
fn history_skips_statements_with_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let secret = [
        "CREATE USER 'bob'@'%' IDENTIFIED BY 's3cret'",
        "alter user bob identified with mysql_native_password by 'x'",
        "SET PASSWORD FOR 'bob'@'%' = 'x'",
        "ALTER ROLE app WITH PASSWORD 'x'",
        "create role app login password 'x'",
        "select 1 -- Password: x",
    ];
    let kept = [
        "select password_hash from users",
        "select old_password from t",
        "select 1",
    ];
    let entries = secret
        .iter()
        .chain(kept.iter())
        .enumerate()
        .map(|(i, s)| entry("c1", s, i as i64))
        .collect();
    history::record_many(&store, entries, false).unwrap();
    history::record(&store, entry("c1", "SET PASSWORD = 'y'", 100)).unwrap();
    let mut got: Vec<String> = history::list(&store, "c1", None, 100)
        .unwrap()
        .into_iter()
        .map(|e| e.sql)
        .collect();
    got.sort();
    let mut want: Vec<String> = kept.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
}

/// Clear history really erases: deleted rows are overwritten in app.db.
#[test]
fn app_db_uses_secure_delete() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let on: i64 = store
        .with_conn(|c| {
            Ok(c.query_row("PRAGMA secure_delete", [], |r| r.get(0))
                .unwrap())
        })
        .unwrap();
    assert_eq!(on, 1);
}

/// app.db runs on the bundled SQLite, 3.54.0 or later (RUSTSEC-2026-0459), and stays in
/// rollback-journal mode: no `-wal` file beside it to hold deleted rows.
#[test]
fn app_db_runs_the_bundled_sqlite_in_rollback_journal_mode() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(&dir);
    let (version, source_id, journal): (String, String, String) = store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT sqlite_version(), sqlite_source_id(), journal_mode FROM pragma_journal_mode",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap())
        })
        .unwrap();
    let parts: Vec<u32> = version.split('.').map(|p| p.parse().unwrap()).collect();
    assert!(
        parts[..2] >= [3, 54][..],
        "SQLite {version} is older than 3.54.0"
    );
    assert_eq!(source_id, rusqlite::ffi::SQLITE_SOURCE_ID.to_str().unwrap());
    assert_eq!(journal, "delete");
}

/// app.db, its folder and the saved queries are readable by their owner only.
// Unix only: file modes. On Windows the files live in the user's profile, whose ACLs keep
// them private; the app sets no ACL (spec distribution §5, decision 5).
#[cfg(unix)]
#[test]
fn app_files_are_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let dir = tempfile::tempdir().unwrap();
    let app_dir = dir.path().join("data").join("tablemax");
    let db = app_dir.join("app.db");
    let store = ConnectionStore::open(&db).unwrap();
    assert_eq!(mode(&app_dir), 0o700);
    assert_eq!(mode(&db), 0o600);
    drop(store);
    // An app.db created by an older version with the default mode is tightened.
    std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
    drop(ConnectionStore::open(&db).unwrap());
    assert_eq!(mode(&db), 0o600);

    let queries = app_dir.join("queries");
    saved_queries::write(&queries, "c1", "report", "select 1").unwrap();
    assert_eq!(mode(&queries), 0o700);
    assert_eq!(mode(&queries.join("c1")), 0o700);
    assert_eq!(mode(&queries.join("c1").join("report.sql")), 0o600);
}
