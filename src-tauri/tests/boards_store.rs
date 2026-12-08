//! Metrics boards in `app.db` (`boards.rs`): migration, CRUD, optimistic saves (also from
//! two processes), deletion with the connection (atomic, orphans removed at open), stored
//! boards checked when loaded, validation in the connection's dialect through the manager.
//! No database server needed: connections are only saved, never opened.

use std::path::Path;
use std::sync::{Arc, Barrier};

use tablemax_lib::boards::{
    self, BOARD_VERSION, Board, BoardSaveOutcome, MAX_BOARD_JSON_BYTES, NO_SQL_BOARDS, NOT_A_READ,
    Widget, WidgetKind, WidgetLayout, WidgetOptions,
};
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{Dialect, DriverKind};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::history::{self, NewHistoryEntry};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::session_state;
use tablemax_lib::ssh::config::SshConfigFile;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{
    ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, SCHEMA_VERSION,
};

fn connection(id: &str, kind: DriverKind) -> ConnectionConfig {
    ConnectionConfig {
        id: id.into(),
        name: format!("conn {id}"),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: "localhost".into(),
        port: 5432,
        user: "u".into(),
        database: None,
        sqlite_path: (kind == DriverKind::Sqlite).then(|| "/tmp/tmx_board.db".into()),
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

/// A store in a temporary folder with one PostgreSQL connection per id.
fn store_with(dir: &tempfile::TempDir, ids: &[&str]) -> ConnectionStore {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    for id in ids {
        store.upsert(&connection(id, DriverKind::Postgres)).unwrap();
    }
    store
}

fn widget(id: &str, title: &str, sql: &str, x: u32) -> Widget {
    Widget {
        id: id.into(),
        title: title.into(),
        kind: WidgetKind::Value,
        sql: sql.into(),
        refresh_secs: Some(60),
        layout: WidgetLayout {
            x,
            y: 0,
            w: 3,
            h: 2,
        },
        options: WidgetOptions::default(),
    }
}

fn new_board(connection_id: &str, name: &str) -> Board {
    Board {
        id: String::new(),
        connection_id: connection_id.into(),
        name: name.into(),
        version: BOARD_VERSION,
        locked: false,
        widgets: vec![widget("w1", "Rows", "SELECT count(*) FROM tmx_board_1", 0)],
        updated_at: 0,
    }
}

fn saved(outcome: AppResult<BoardSaveOutcome>) -> Board {
    match outcome.unwrap() {
        BoardSaveOutcome::Saved(b) => b,
        BoardSaveOutcome::Changed(b) => panic!("unexpected Changed: {b:?}"),
    }
}

fn user_version(path: &Path) -> i64 {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn migration_adds_boards_and_keeps_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    {
        // A Plan 4 database: schema version 2, one connection and one history entry.
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "CREATE TABLE connections(id TEXT PRIMARY KEY, name TEXT NOT NULL, config_json TEXT NOT NULL);
             CREATE TABLE query_history(id INTEGER PRIMARY KEY, connection_id TEXT NOT NULL,
                 sql TEXT NOT NULL, executed_at INTEGER NOT NULL, elapsed_ms INTEGER,
                 rows INTEGER, error TEXT);
             CREATE INDEX query_history_by_connection ON query_history(connection_id, executed_at DESC);
             CREATE TABLE session_state(id INTEGER PRIMARY KEY CHECK (id = 1),
                 version INTEGER NOT NULL, json TEXT NOT NULL, saved_at INTEGER NOT NULL);
             PRAGMA user_version = 2;",
        )
        .unwrap();
        c.execute(
            "INSERT INTO connections(id, name, config_json) VALUES('c1', 'old', ?1)",
            [serde_json::to_string(&connection("c1", DriverKind::Postgres)).unwrap()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO query_history(connection_id, sql, executed_at) VALUES('c1', 'select 1', 1)",
            [],
        )
        .unwrap();
    }
    let store = ConnectionStore::open(&path).unwrap();
    assert_eq!(user_version(&path), SCHEMA_VERSION);
    let has_boards: bool = store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'boards')",
                [],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap();
    assert!(has_boards);
    // The rows are kept and the new table works.
    assert_eq!(store.get("c1").unwrap().name, "conn c1");
    assert_eq!(history::list(&store, "c1", None, 10).unwrap().len(), 1);
    let b = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    drop(store);
    // Reopening is a no-op.
    let store = ConnectionStore::open(&path).unwrap();
    assert_eq!(user_version(&path), SCHEMA_VERSION);
    assert_eq!(boards::get(&store, &b.id).unwrap(), b);
}

#[test]
fn save_list_get_delete_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1", "c2"]);
    assert!(boards::list(&store, "c1").unwrap().is_empty());

    let mut draft = new_board("c1", "  sales  ");
    draft.widgets.push(widget("w2", "Orders", "SELECT 2", 3));
    draft.locked = true;
    let before = history::now_ms();
    let sales = saved(boards::save(&store, draft.clone(), Dialect::Postgres));
    assert!(!sales.id.is_empty());
    assert!(sales.updated_at >= before);
    // Everything but the id, the time and the trimmed name is kept as sent.
    assert_eq!(
        sales,
        Board {
            id: sales.id.clone(),
            name: "sales".into(),
            updated_at: sales.updated_at,
            ..draft
        }
    );
    assert_eq!(boards::get(&store, &sales.id).unwrap(), sales);

    let alpha = saved(boards::save(
        &store,
        new_board("c1", "Alpha"),
        Dialect::Postgres,
    ));
    let zulu = saved(boards::save(
        &store,
        new_board("c1", "Zulu"),
        Dialect::Postgres,
    ));
    saved(boards::save(
        &store,
        new_board("c2", "Other"),
        Dialect::Postgres,
    ));
    // Sorted by name without regard to case; only the connection's boards.
    let list = boards::list(&store, "c1").unwrap();
    let names: Vec<&str> = list.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "sales", "Zulu"]);
    assert_eq!(list[1].id, sales.id);
    assert_eq!(list[1].widget_count, 2);
    assert_eq!(list[1].updated_at, sales.updated_at);
    assert_eq!(list[0].widget_count, 1);

    // An update keeps the id and moves the time forward.
    let mut renamed = sales.clone();
    renamed.name = "Sales".into();
    renamed.widgets.pop();
    let renamed = saved(boards::save(&store, renamed, Dialect::Postgres));
    assert_eq!(renamed.id, sales.id);
    assert!(renamed.updated_at > sales.updated_at);
    assert_eq!(boards::get(&store, &sales.id).unwrap(), renamed);
    assert_eq!(boards::list(&store, "c1").unwrap()[1].widget_count, 1);

    boards::delete(&store, &alpha.id).unwrap();
    let e = boards::get(&store, &alpha.id).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    boards::delete(&store, &alpha.id).unwrap();
    let ids: Vec<String> = boards::list(&store, "c1")
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(ids, [sales.id.clone(), zulu.id]);

    // A board deleted elsewhere is not brought back by a save.
    boards::delete(&store, &sales.id).unwrap();
    let e = boards::save(&store, renamed, Dialect::Postgres).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    // Nor can a board move to another connection, or be saved for an unknown one.
    let other = boards::list(&store, "c2").unwrap().remove(0);
    let mut moved = boards::get(&store, &other.id).unwrap();
    moved.connection_id = "c1".into();
    let e = boards::save(&store, moved, Dialect::Postgres).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    let e = boards::save(&store, new_board("c9", "X"), Dialect::Postgres).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
    // An invalid board is never written.
    let mut bad = new_board("c1", "Bad");
    bad.widgets[0].sql = "DELETE FROM tmx_board_1".into();
    let e = boards::save(&store, bad, Dialect::Postgres).unwrap_err();
    assert_eq!(e.message, format!("widget \"Rows\": {NOT_A_READ}"));
    assert_eq!(boards::list(&store, "c1").unwrap().len(), 1);
}

#[test]
fn name_unique_per_connection() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1", "c2"]);
    let first = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    let e = boards::save(&store, new_board("c1", " Main "), Dialect::Postgres).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(e.message, "a board named \"Main\" already exists");
    // Renaming another board to a taken name is refused too.
    let second = saved(boards::save(
        &store,
        new_board("c1", "Second"),
        Dialect::Postgres,
    ));
    let e = boards::save(
        &store,
        Board {
            name: "Main".into(),
            ..second.clone()
        },
        Dialect::Postgres,
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(boards::get(&store, &second.id).unwrap(), second);
    // Saving a board under its own name is fine.
    saved(boards::save(&store, first, Dialect::Postgres));
    // The same name on another connection is accepted.
    saved(boards::save(
        &store,
        new_board("c2", "Main"),
        Dialect::Postgres,
    ));
}

#[test]
fn stale_save_returns_changed() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1"]);
    let base = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));

    // Two workspaces edit the same version; the second save comes right after the first
    // (same millisecond or not).
    let mut one = base.clone();
    one.widgets.push(widget("w2", "From one", "SELECT 1", 3));
    let mut two = base.clone();
    two.name = "From two".into();
    two.locked = true;
    let first = saved(boards::save(&store, one, Dialect::Postgres));
    match boards::save(&store, two.clone(), Dialect::Postgres).unwrap() {
        BoardSaveOutcome::Changed(stored) => assert_eq!(stored, first),
        BoardSaveOutcome::Saved(b) => panic!("stale save written: {b:?}"),
    }
    // Nothing was written.
    assert_eq!(boards::get(&store, &base.id).unwrap(), first);
    assert_eq!(boards::list(&store, "c1").unwrap()[0].name, "Main");
    // Based on the stored version, the same change goes through.
    let retried = saved(boards::save(
        &store,
        Board {
            updated_at: first.updated_at,
            ..two
        },
        Dialect::Postgres,
    ));
    assert!(retried.updated_at > first.updated_at);
    assert_eq!(retried.name, "From two");
}

#[test]
fn connection_delete_removes_its_boards() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1", "c2"]);
    let gone = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    let kept = saved(boards::save(
        &store,
        new_board("c2", "Main"),
        Dialect::Postgres,
    ));
    store.delete("c1").unwrap();
    assert!(boards::list(&store, "c1").unwrap().is_empty());
    assert_eq!(
        boards::get(&store, &gone.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    // No row of it is left behind in the file (secure_delete overwrites the rest).
    let rows: i64 = store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM boards WHERE connection_id = 'c1'",
                [],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap();
    assert_eq!(rows, 0);
    assert_eq!(boards::get(&store, &kept.id).unwrap(), kept);
}

/// Runs `sql` on the store's file as a hand edit (or another build) would.
fn edit(store: &ConnectionStore, sql: &str, value: &str) {
    store
        .with_conn(|c| {
            c.execute(sql, [value]).unwrap();
            Ok(())
        })
        .unwrap();
}

#[test]
fn connection_delete_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1", "c2"]);
    let board = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    history::record(
        &store,
        NewHistoryEntry {
            connection_id: "c1".into(),
            sql: "select 'c1 text'".into(),
            executed_at: 1,
            elapsed_ms: None,
            rows: None,
            error: None,
        },
    )
    .unwrap();
    let session = r#"{"version":1,"activeWorkspaceIndex":0,"workspaces":[
        {"connectionId":"c1","tabs":[{"kind":"query","sql":"select 'c1 tab'"}]},
        {"connectionId":"c2","tabs":[]}]}"#;
    session_state::save_session(&store, session).unwrap();

    // The history refuses to go: nothing goes.
    store
        .with_conn(|c| {
            c.execute_batch(
                "CREATE TRIGGER tmx_board_block BEFORE DELETE ON query_history
                 BEGIN SELECT RAISE(ABORT, 'blocked'); END",
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    let e = store.delete("c1").unwrap_err();
    assert_eq!(e.kind, ErrorKind::Io, "{}", e.message);
    assert_eq!(store.get("c1").unwrap().id, "c1");
    assert_eq!(boards::get(&store, &board.id).unwrap(), board);
    assert_eq!(
        session_state::load_session(&store).unwrap().as_deref(),
        Some(session)
    );
    assert_eq!(history::list(&store, "c1", None, 10).unwrap().len(), 1);

    // The retry deletes everything of c1, and only of c1.
    store
        .with_conn(|c| {
            c.execute_batch("DROP TRIGGER tmx_board_block").unwrap();
            Ok(())
        })
        .unwrap();
    store.delete("c1").unwrap();
    assert_eq!(store.get("c1").unwrap_err().kind, ErrorKind::NotFound);
    assert_eq!(
        boards::get(&store, &board.id).unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert!(history::list(&store, "c1", None, 10).unwrap().is_empty());
    let left = session_state::load_session(&store).unwrap().unwrap();
    assert!(!left.contains("c1"), "{left}");
    assert!(left.contains("c2"), "{left}");
    assert_eq!(store.get("c2").unwrap().id, "c2");
}

#[test]
fn orphan_boards_are_deleted_at_open() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1", "c2"]);
    let gone = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    let kept = saved(boards::save(
        &store,
        new_board("c2", "Main"),
        Dialect::Postgres,
    ));
    // An older build deletes the connection and leaves its boards behind.
    edit(&store, "DELETE FROM connections WHERE id = ?1", "c1");
    drop(store);
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let left: i64 = store
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM boards WHERE id = ?1",
                [&gone.id],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap();
    assert_eq!(left, 0);
    assert_eq!(boards::get(&store, &kept.id).unwrap(), kept);
}

#[test]
fn stored_boards_are_checked_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_with(&dir, &["c1"]);
    let board = saved(boards::save(
        &store,
        new_board("c1", "Main"),
        Dialect::Postgres,
    ));
    let listed = |count: u32| {
        let list = boards::list(&store, "c1").unwrap();
        assert_eq!(list.len(), 1, "still listed, so it can be deleted");
        assert_eq!(list[0].widget_count, count);
    };
    let refused = |expected: &str| {
        let e = boards::get(&store, &board.id).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(e.message.starts_with(expected), "{}", e.message);
    };

    // A write put in by hand is not loaded, nor handed back by a stale save.
    edit(
        &store,
        "UPDATE boards SET json = json_replace(json, '$.widgets[0].sql', ?1)",
        "DELETE FROM tmx_board_1",
    );
    refused(&format!(
        "the saved board is invalid: widget \"Rows\": {NOT_A_READ}"
    ));
    listed(1);
    let stale = Board {
        updated_at: board.updated_at - 1,
        ..board.clone()
    };
    let e = boards::save(&store, stale, Dialect::Postgres).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);

    // Unreadable, then oversized.
    edit(&store, "UPDATE boards SET json = ?1", "{not json");
    refused("the saved board is invalid: ");
    listed(0);
    edit(
        &store,
        "UPDATE boards SET json = ?1",
        &format!("[{}]", " ".repeat(MAX_BOARD_JSON_BYTES)),
    );
    refused("the saved board is invalid: it is larger than 8 MiB");
    listed(0);

    // A valid board whose connection became MongoDB is not loaded either.
    let fine = saved(boards::save(
        &store,
        new_board("c1", "Fine"),
        Dialect::Postgres,
    ));
    store
        .upsert(&connection("c1", DriverKind::MongoDb))
        .unwrap();
    let e = boards::get(&store, &fine.id).unwrap_err();
    assert_eq!(e.message, NO_SQL_BOARDS);

    // Deleting still works.
    boards::delete(&store, &board.id).unwrap();
    boards::delete(&store, &fine.id).unwrap();
    assert!(boards::list(&store, "c1").unwrap().is_empty());
}

/// Two app processes on the same `app.db` save the same version at the same time: one
/// saves, the other gets `Changed` with what the first wrote, never an error.
#[test]
fn concurrent_saves_from_two_processes_conflict_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let a = store_with(&dir, &["c1"]);
    let b = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mut base = saved(boards::save(&a, new_board("c1", "Main"), Dialect::Postgres));
    for round in 0..10 {
        let barrier = Barrier::new(2);
        let outcomes: Vec<BoardSaveOutcome> = std::thread::scope(|s| {
            let handles: Vec<_> = [&a, &b]
                .into_iter()
                .enumerate()
                .map(|(i, store)| {
                    let draft = Board {
                        name: format!("Round {round} by {i}"),
                        ..base.clone()
                    };
                    let barrier = &barrier;
                    s.spawn(move || {
                        barrier.wait();
                        boards::save(store, draft, Dialect::Postgres)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap()
                        .unwrap_or_else(|e| panic!("round {round}: {:?} {}", e.kind, e.message))
                })
                .collect()
        });
        let won: Vec<&Board> = outcomes
            .iter()
            .filter_map(|o| match o {
                BoardSaveOutcome::Saved(b) => Some(b),
                BoardSaveOutcome::Changed(_) => None,
            })
            .collect();
        let lost: Vec<&Board> = outcomes
            .iter()
            .filter_map(|o| match o {
                BoardSaveOutcome::Changed(b) => Some(b),
                BoardSaveOutcome::Saved(_) => None,
            })
            .collect();
        assert_eq!((won.len(), lost.len()), (1, 1), "round {round}");
        assert_eq!(lost[0], won[0], "round {round}");
        base = won[0].clone();
    }
    assert_eq!(boards::get(&b, &base.id).unwrap(), base);
}

// ---- through the SessionManager ----

struct Fx {
    _dir: tempfile::TempDir,
    store: Arc<ConnectionStore>,
    mgr: SessionManager,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(ConnectionStore::open(&dir.path().join("app.db")).unwrap());
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    let mgr = SessionManager::new(
        store.clone(),
        Arc::new(MemorySecretStore::new()),
        known_hosts,
    )
    .with_ssh_config(SshConfigFile::default());
    Fx {
        _dir: dir,
        store,
        mgr,
    }
}

#[tokio::test]
async fn board_save_uses_the_connection_dialect() {
    let fx = fixture();
    fx.store
        .upsert(&connection("my", DriverKind::MySql))
        .unwrap();
    fx.store
        .upsert(&connection("lite", DriverKind::Sqlite))
        .unwrap();

    let mut status = new_board("my", "Server");
    status.widgets[0].sql = "SHOW GLOBAL STATUS LIKE 'Threads%'".into();
    let status = saved(fx.mgr.board_save(status).await);
    assert_eq!(fx.mgr.board_get(&status.id).await.unwrap(), status);
    assert_eq!(fx.mgr.boards_list("my").await.unwrap().len(), 1);

    let mut insert = new_board("lite", "Local");
    insert.widgets[0].sql = "INSERT INTO tmx_board_1 VALUES (1)".into();
    let e = fx.mgr.board_save(insert).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(e.message, format!("widget \"Rows\": {NOT_A_READ}"));
    assert!(fx.mgr.boards_list("lite").await.unwrap().is_empty());

    // `TABLE t` is a read for PostgreSQL only: the dialect is the connection's.
    fx.store
        .upsert(&connection("pg", DriverKind::Postgres))
        .unwrap();
    let table = |connection_id: &str| {
        let mut b = new_board(connection_id, "Table");
        b.widgets[0].sql = "TABLE tmx_board_1".into();
        b
    };
    saved(fx.mgr.board_save(table("pg")).await);
    let e = fx.mgr.board_save(table("my")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);

    // Unknown connection.
    let e = fx.mgr.board_save(new_board("nope", "X")).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);

    fx.mgr.board_delete(&status.id).await.unwrap();
    assert!(fx.mgr.boards_list("my").await.unwrap().is_empty());
}

#[tokio::test]
async fn board_save_on_mongo_is_invalid() {
    let fx = fixture();
    fx.store
        .upsert(&connection("mongo", DriverKind::MongoDb))
        .unwrap();
    let e = fx
        .mgr
        .board_save(new_board("mongo", "Docs"))
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(e.message, NO_SQL_BOARDS);
    assert!(fx.mgr.boards_list("mongo").await.unwrap().is_empty());
}
