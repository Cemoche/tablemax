//! Windows own their workspaces (multi-window plan, Task 2): one window per connection,
//! a window's workspaces closed with it and never another's. SQLite files in a temporary
//! folder and stub sessions: no server needed.

use super::*;
use crate::driver::dml::{EditValue, RowChange, RowKey};
use crate::transfer::jobs::JobKind;
use crate::windows::MAIN;

/// A second window, labelled as `WindowRegistry::next_label` does.
const OTHER: &str = "window-1";

/// Saves a SQLite connection on a file of its own (table `t`, one row).
async fn saved_sqlite(fx: &Fx, file: &str) -> ConnectionConfig {
    let path = fx._dir.path().join(file);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE t(id INTEGER PRIMARY KEY, name TEXT); INSERT INTO t(name) VALUES ('x');",
        )
        .unwrap();
    let mut c = cfg(DriverKind::Sqlite, PasswordMode::None);
    c.name = file.into();
    c.sqlite_path = Some(path.to_string_lossy().into_owned());
    fx.mgr.save_connection(c, None, None).await.unwrap()
}

async fn open_for(fx: &Fx, label: &str, connection: &ConnectionConfig) -> AppResult<WorkspaceInfo> {
    fx.mgr
        .open_workspace_for(label, &connection.id, None, None, None)
        .await
}

fn assert_open_elsewhere(e: &AppError) {
    assert_eq!(
        (e.kind, e.message.as_str(), e.host.as_deref()),
        (ErrorKind::OpenInOtherWindow, OPEN_IN_OTHER_WINDOW, None)
    );
}

fn kind_of<T>(result: AppResult<T>) -> ErrorKind {
    result.err().expect("an error").kind
}

/// A transfer job of the workspace that ends once its driver cancel arrived, as a running
/// export does; returns the job and its runner.
fn running_job(
    fx: &Fx,
    workspace_id: &str,
) -> (Arc<crate::transfer::jobs::Job>, tokio::task::JoinHandle<()>) {
    let guard = fx
        .mgr
        .transfers()
        .begin(workspace_id, JobKind::Export)
        .unwrap();
    let job = Arc::clone(&guard);
    let cancels = Arc::new(AtomicUsize::new(0));
    guard.set_canceller(Arc::new(CountingCanceller(cancels.clone(), Duration::ZERO)));
    let runner = tokio::spawn(async move {
        while cancels.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(guard);
    });
    (job, runner)
}

#[tokio::test]
async fn open_in_other_window_is_refused() {
    let fx = fixture();
    let saved = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let first = open_for(&fx, MAIN, &saved).await.unwrap();
    assert_open_elsewhere(&open_for(&fx, OTHER, &saved).await.unwrap_err());
    // Nothing was opened, and nothing stays held, for the refused window.
    assert_eq!(fx.mgr.state().workspaces.len(), 1);
    assert!(fx.mgr.state().opening.is_empty());
    assert_eq!(fx.mgr.owner_of_connection(&saved.id).as_deref(), Some(MAIN));

    // The window that holds it may open it again, as before; without a window named, the
    // workspace is the first window's.
    let second = open_for(&fx, MAIN, &saved).await.unwrap();
    let third = fx
        .mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap();
    assert_eq!(fx.mgr.state().owner_of(&third.workspace_id), Some(MAIN));
    // Held until its last workspace there is closed.
    fx.mgr.close_workspace(&first.workspace_id).await.unwrap();
    fx.mgr.close_workspace(&second.workspace_id).await.unwrap();
    assert_open_elsewhere(&open_for(&fx, OTHER, &saved).await.unwrap_err());
    fx.mgr.close_workspace(&third.workspace_id).await.unwrap();
    assert_eq!(fx.mgr.owner_of_connection(&saved.id), None);

    // Then it is the other window's, and the first one is refused in turn.
    let theirs = open_for(&fx, OTHER, &saved).await.unwrap();
    assert_eq!(fx.mgr.state().owner_of(&theirs.workspace_id), Some(OTHER));
    assert_open_elsewhere(&open_for(&fx, MAIN, &saved).await.unwrap_err());
    assert_open_elsewhere(
        &fx.mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap_err(),
    );
}

/// The refusal comes before everything: the saved connection is not read, the keyring is
/// not read, nothing is dialled.
#[tokio::test]
async fn a_refused_open_reads_no_secret_and_no_connection() {
    let secrets = counting_secrets();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir, secrets.clone());
    // Nothing listens on port 1: reaching the driver gives a Connection error.
    let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
    c.host = "127.0.0.1".into();
    c.port = 1;
    let saved = mgr
        .save_connection(c, Some("pw".into()), None)
        .await
        .unwrap();
    // The first window holds it.
    insert_stub_workspace(&mgr, "w-main", Arc::new(CatalogSession(Arc::default())));
    mgr.state().owners.insert("w-main".into(), MAIN.into());
    mgr.state().workspaces.get_mut("w-main").unwrap().config = saved.clone();
    let reads = secrets.gets.load(Ordering::SeqCst);

    let e = mgr
        .open_workspace_for(OTHER, &saved.id, None, None, None)
        .await
        .unwrap_err();
    assert_open_elsewhere(&e);
    assert_eq!(secrets.gets.load(Ordering::SeqCst), reads, "keyring not read");

    // Not even the saved connection: an id the store does not know is refused the same
    // way, while its holder gets the store's answer.
    mgr.state().workspaces.get_mut("w-main").unwrap().config.id = "ghost".into();
    let e = mgr
        .open_workspace_for(OTHER, "ghost", None, None, None)
        .await
        .unwrap_err();
    assert_open_elsewhere(&e);
    let e = mgr
        .open_workspace_for(MAIN, "ghost", None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);

    // What the refusal skipped: the holder's own open reads the keyring, then dials.
    mgr.state().workspaces.get_mut("w-main").unwrap().config = saved.clone();
    let e = mgr
        .open_workspace_for(MAIN, &saved.id, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
    assert!(secrets.gets.load(Ordering::SeqCst) > reads);
    assert!(mgr.state().opening.is_empty(), "a failed open holds nothing");
}

/// Two windows opening one connection at the same time: it is held from the first check
/// on, not from the moment the workspace exists.
#[tokio::test]
async fn a_connection_being_opened_is_already_held() {
    let fx = fixture();
    let saved = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let opening = fx.mgr.claim_connection(&saved.id, OTHER).unwrap();
    assert_eq!(fx.mgr.owner_of_connection(&saved.id).as_deref(), Some(OTHER));
    assert_open_elsewhere(&open_for(&fx, MAIN, &saved).await.unwrap_err());
    assert!(fx.mgr.state().workspaces.is_empty());
    // The same window is not in its own way.
    let own = open_for(&fx, OTHER, &saved).await.unwrap();
    drop(opening);
    assert_eq!(fx.mgr.owner_of_connection(&saved.id).as_deref(), Some(OTHER));
    fx.mgr.close_workspace(&own.workspace_id).await.unwrap();
    assert_eq!(fx.mgr.owner_of_connection(&saved.id), None);

    // An open that fails gives the connection back.
    let e = fx
        .mgr
        .open_workspace_for(OTHER, "no-such-connection", None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(fx.mgr.state().opening.is_empty());
    assert_eq!(fx.mgr.owner_of_connection("no-such-connection"), None);
    open_for(&fx, MAIN, &saved).await.unwrap();
}

#[tokio::test]
async fn owner_of_connection() {
    let fx = fixture();
    let a = saved_sqlite(&fx, "a.db").await;
    let b = saved_sqlite(&fx, "b.db").await;
    assert_eq!(fx.mgr.owner_of_connection(&a.id), None);
    let ours = open_for(&fx, MAIN, &a).await.unwrap();
    let theirs = open_for(&fx, OTHER, &b).await.unwrap();
    assert_eq!(fx.mgr.owner_of_connection(&a.id).as_deref(), Some(MAIN));
    assert_eq!(fx.mgr.owner_of_connection(&b.id).as_deref(), Some(OTHER));
    // An id is only ever looked up: a workspace id, an empty or an odd one names no
    // connection, and none panics.
    let long = "c".repeat(10_000);
    let workspace = ours.workspace_id.as_str();
    for unknown in ["", " ", "nope", "*", "%", "main", OTHER, workspace, long.as_str()] {
        assert_eq!(fx.mgr.owner_of_connection(unknown), None, "{unknown:?}");
    }
    fx.mgr.close_workspace(&theirs.workspace_id).await.unwrap();
    assert_eq!(fx.mgr.owner_of_connection(&b.id), None);
    assert_eq!(fx.mgr.owner_of_connection(&a.id).as_deref(), Some(MAIN));
}

/// With one window, nothing changes: nothing it opened is foreign to it. Seen from another
/// window, all of it is: the workspace, its SQL session, its transfer job.
#[tokio::test]
async fn one_window_owns_everything_it_opens() {
    let fx = fixture();
    let ws = sqlite_ws(&fx).await;
    let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    let job = fx
        .mgr
        .transfers()
        .begin(&ws.workspace_id, JobKind::Import)
        .unwrap();
    assert_eq!(fx.mgr.state().owner_of(&ws.workspace_id), Some(MAIN));
    assert!(fx.mgr.ids_of_other_windows(MAIN).is_empty());
    let mut foreign: Vec<String> = fx.mgr.ids_of_other_windows(OTHER).into_iter().collect();
    foreign.sort();
    let mut all = vec![ws.workspace_id.clone(), sid.clone(), job.id.clone()];
    all.sort();
    assert_eq!(foreign, all);

    // Once the job ended and the session is closed, they are no longer anybody's.
    drop(job);
    fx.mgr.close_sql_session(&sid).await.unwrap();
    assert_eq!(
        fx.mgr.ids_of_other_windows(OTHER),
        HashSet::from([ws.workspace_id.clone()])
    );
    fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
    assert!(fx.mgr.ids_of_other_windows(OTHER).is_empty());
}

/// A workspace always has an owner: it is inserted in one place, with its owner, under one
/// lock. One that had none (only a test can make it) is nobody's: every window is refused
/// it and its connection, and no window's close takes it.
#[tokio::test]
async fn a_workspace_is_inserted_with_its_owner_only() {
    let source = include_str!("../../manager.rs");
    let production = &source[..source.find("#[cfg(test)]\nmod tests {").unwrap()];
    assert_eq!(production.matches("workspaces.insert(").count(), 1);
    assert_eq!(production.matches("owners.insert(").count(), 1);
    let settle = &production[production.find("fn settle(").unwrap()..];
    let settle = &settle[..settle.find("\n    }\n").unwrap()];
    assert!(settle.contains("st.owners.insert(workspace_id.to_string(), owner);"), "{settle}");
    assert!(settle.contains("st.workspaces.insert(workspace_id.to_string(), ws);"), "{settle}");
    assert_eq!(production.matches("owners.remove(").count(), 1, "removed with its workspace");

    let fx = fixture();
    let saved = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    insert_stub_workspace(&fx.mgr, "w-nobody", Arc::new(CatalogSession(Arc::default())));
    fx.mgr.state().workspaces.get_mut("w-nobody").unwrap().config = saved.clone();
    for label in [MAIN, OTHER, ""] {
        assert!(fx.mgr.ids_of_other_windows(label).contains("w-nobody"), "{label:?}");
        assert_open_elsewhere(&open_for(&fx, label, &saved).await.unwrap_err());
        fx.mgr.close_owned_by(label).await.unwrap();
        assert!(fx.mgr.state().workspaces.contains_key("w-nobody"), "{label:?}");
    }
    assert_eq!(fx.mgr.owner_of_connection(&saved.id), None);
}

#[tokio::test]
async fn close_owned_by_closes_only_that_window() {
    let fx = fixture();
    let a = saved_sqlite(&fx, "a.db").await;
    let b = saved_sqlite(&fx, "b.db").await;
    let ours = open_for(&fx, MAIN, &a).await.unwrap().workspace_id;
    // The other window holds two workspaces, each with a SQL session and a transfer.
    let theirs = [
        open_for(&fx, OTHER, &b).await.unwrap().workspace_id,
        open_for(&fx, OTHER, &b).await.unwrap().workspace_id,
    ];
    let our_sid = fx.mgr.open_sql_session(&ours).await.unwrap();
    let our_job = fx.mgr.transfers().begin(&ours, JobKind::Export).unwrap();
    let mut their_connections = Vec::new();
    let mut their_sids = Vec::new();
    let mut their_jobs = Vec::new();
    for ws in &theirs {
        let sid = fx.mgr.open_sql_session(ws).await.unwrap();
        their_connections.push(fx.mgr.browse(ws).await.unwrap());
        their_connections.push(fx.mgr.sql_entry(&sid).unwrap().session.clone());
        their_sids.push(sid);
        their_jobs.push(running_job(&fx, ws));
    }

    fx.mgr.close_owned_by(OTHER).await.unwrap();

    // Everything of that window is gone: workspaces, SQL sessions, transfers, and the
    // connections themselves are closed.
    for ws in &theirs {
        assert_eq!(kind_of(fx.mgr.browse(ws).await), ErrorKind::NotFound);
        assert_eq!(kind_of(fx.mgr.open_sql_session(ws).await), ErrorKind::NotFound);
    }
    for sid in &their_sids {
        assert_eq!(kind_of(fx.mgr.cancel(sid).await), ErrorKind::NotFound);
    }
    for connection in &their_connections {
        assert!(connection.is_lost(), "closed, not only forgotten");
    }
    for (job, runner) in their_jobs {
        assert!(job.is_cancelled());
        assert!(job.is_finished(), "the close waited for the transfer");
        runner.await.unwrap();
    }
    assert_eq!(fx.mgr.owner_of_connection(&b.id), None);
    {
        let st = fx.mgr.state();
        assert_eq!(st.workspaces.keys().collect::<Vec<_>>(), [&ours]);
        assert_eq!(st.owners.keys().collect::<Vec<_>>(), [&ours]);
        assert_eq!(st.sessions.keys().collect::<Vec<_>>(), [&our_sid]);
    }

    // Nothing of the first window was touched: it browses, runs a batch, keeps its job.
    let objs = fx
        .mgr
        .browse(&ours)
        .await
        .unwrap()
        .list_objects(None)
        .await
        .unwrap();
    assert!(objs.iter().any(|o| o.name == "t"), "{objs:?}");
    let c = Collector::new();
    fx.mgr
        .execute_batch(&our_sid, sql(&["SELECT 1"]), false, c.sink())
        .await
        .unwrap();
    assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
    assert!(!our_job.is_cancelled());
    assert_eq!(fx.mgr.owner_of_connection(&a.id).as_deref(), Some(MAIN));

    // A window that holds nothing, or a label that never was a window: nothing to close.
    let long = "w".repeat(10_000);
    for label in [OTHER, "window-2", "", "Main", " main", "main\0", "*", "window-*", long.as_str()] {
        fx.mgr.close_owned_by(label).await.unwrap();
    }
    assert_eq!(fx.mgr.state().workspaces.len(), 1);
    assert!(fx.mgr.ids_of_other_windows(MAIN).is_empty());

    // The connection the closed window held can be opened elsewhere again.
    open_for(&fx, "window-2", &b).await.unwrap();
    drop(our_job);
}

/// A page that loads again (`window_ready`) knows nothing of what the page before it
/// opened: the backend closes it all, and the window starts over under the same label.
#[tokio::test]
async fn window_ready_closes_orphans() {
    let fx = fixture();
    let a = saved_sqlite(&fx, "a.db").await;
    let b = saved_sqlite(&fx, "b.db").await;
    let ours = open_for(&fx, MAIN, &a).await.unwrap().workspace_id;
    let orphan = open_for(&fx, OTHER, &b).await.unwrap().workspace_id;
    let orphan_sid = fx.mgr.open_sql_session(&orphan).await.unwrap();
    let orphan_browse = fx.mgr.browse(&orphan).await.unwrap();
    let orphan_session = fx.mgr.sql_entry(&orphan_sid).unwrap().session.clone();
    // The page before also left an open in flight.
    let in_flight = fx.mgr.claim_connection(&b.id, OTHER).unwrap();

    // What the command does first, with the label of the calling window.
    fx.mgr.close_owned_by(OTHER).await.unwrap();

    assert_eq!(kind_of(fx.mgr.browse(&orphan).await), ErrorKind::NotFound);
    assert_eq!(kind_of(fx.mgr.cancel(&orphan_sid).await), ErrorKind::NotFound);
    assert!(orphan_browse.is_lost() && orphan_session.is_lost());
    assert_eq!(fx.mgr.owner_of_connection(&b.id), None);
    fx.mgr.browse(&ours).await.unwrap();

    // The open of the page that is gone completes: its workspace is closed, not kept.
    let e = fx
        .mgr
        .open_claimed(in_flight, &b.id, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Cancelled, WINDOW_CLOSED)
    );
    assert_eq!(fx.mgr.state().workspaces.keys().collect::<Vec<_>>(), [&ours]);
    assert!(fx.mgr.state().opening.is_empty());
    assert_eq!(fx.mgr.owner_of_connection(&b.id), None);

    // The new page opens the connection again, in the same window.
    let again = open_for(&fx, OTHER, &b).await.unwrap().workspace_id;
    assert_ne!(again, orphan);
    assert_eq!(fx.mgr.state().owner_of(&again), Some(OTHER));
    // A second load with nothing in between closes that too (each load starts from nothing).
    fx.mgr.close_owned_by(OTHER).await.unwrap();
    assert_eq!(fx.mgr.state().workspaces.keys().collect::<Vec<_>>(), [&ours]);
}

/// A new page started in a window (`lib.rs`, `on_page_load`): what the page before it held
/// is taken at once, synchronously, so the new page can open the same connection before
/// the old workspace has finished closing, and that close never touches what the new page
/// opened. Another window keeps everything. A window that holds nothing (the first load)
/// takes nothing, as many times as it loads.
#[tokio::test]
async fn a_new_page_takes_the_window_at_once() {
    let fx = fixture();
    let a = saved_sqlite(&fx, "a.db").await;
    let b = saved_sqlite(&fx, "b.db").await;
    let old = open_for(&fx, MAIN, &a).await.unwrap().workspace_id;
    let old_sid = fx.mgr.open_sql_session(&old).await.unwrap();
    let old_session = fx.mgr.sql_entry(&old_sid).unwrap().session.clone();
    let (old_job, old_runner) = running_job(&fx, &old);
    let theirs = open_for(&fx, OTHER, &b).await.unwrap().workspace_id;
    let their_sid = fx.mgr.open_sql_session(&theirs).await.unwrap();

    let taken = fx.mgr.take_owned_by(MAIN);
    assert!(!taken.is_empty());
    // Gone before anything is awaited: not found, the connection free again.
    assert_eq!(kind_of(fx.mgr.browse(&old).await), ErrorKind::NotFound);
    assert_eq!(kind_of(fx.mgr.cancel(&old_sid).await), ErrorKind::NotFound);
    assert_eq!(fx.mgr.owner_of_connection(&a.id), None);
    // The new page opens it again while the old one is still to be closed.
    let new = open_for(&fx, MAIN, &a).await.unwrap().workspace_id;
    assert_ne!(new, old);

    fx.mgr.close_taken_window(taken).await.unwrap();
    assert!(old_session.is_lost());
    old_runner.await.unwrap();
    assert!(old_job.is_cancelled());
    fx.mgr.browse(&new).await.unwrap();
    assert_eq!(fx.mgr.state().owner_of(&new), Some(MAIN));
    assert_eq!(fx.mgr.owner_of_connection(&a.id).as_deref(), Some(MAIN));
    // The other window is untouched.
    fx.mgr.browse(&theirs).await.unwrap();
    fx.mgr.sql_entry(&their_sid).unwrap();

    // Nothing to take: a window that never held anything, the first load of a page.
    for label in ["window-2", ""] {
        let none = fx.mgr.take_owned_by(label);
        assert!(none.is_empty());
        fx.mgr.close_taken_window(none).await.unwrap();
    }
    assert_eq!(fx.mgr.state().workspaces.len(), 2);
}

/// A window destroyed while one of its workspaces commits: the workspace and its commit
/// slot go with it at once, and the commit that was running ends without bringing
/// anything back.
#[tokio::test]
async fn a_window_destroyed_mid_commit_leaves_no_workspace_and_no_commit_slot() {
    let fx = fixture();
    let gate = Arc::new(tokio::sync::Mutex::new(()));
    let calls = meta_workspace_held(&fx, "w", gate.clone());
    fx.mgr.state().owners.insert("w".into(), OTHER.into());
    let changes = vec![RowChange::Update {
        key: RowKey(vec![("id".into(), CellValue::Int(1))]),
        set: vec![("name".into(), EditValue::Text("z".into()))],
    }];
    // A real commit, held while it reads the table's metadata: its slot is taken.
    let held = gate.lock().await;
    let (m, o, ch) = (fx.mgr.clone(), obj(None, "a"), changes.clone());
    let commit = tokio::spawn(async move { m.changes_apply("w", &o, &ch, true).await });
    while calls.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    assert!(fx.mgr.state().workspaces["w"].applying.is_some());

    fx.mgr.close_owned_by(OTHER).await.unwrap();
    {
        let st = fx.mgr.state();
        assert!(st.workspaces.is_empty() && st.owners.is_empty() && st.sessions.is_empty());
    }
    drop(held);
    assert!(commit.await.expect("the commit ends, it does not panic").is_err());
    assert!(fx.mgr.state().workspaces.is_empty(), "its end brings nothing back");
    assert_eq!(kind_of(fx.mgr.changes_cancel("w").await), ErrorKind::NotFound);

    // The same on a real connection: the window goes while a commit of its workspace is
    // marked running; the connection is free at once and the next window commits on it.
    let saved = fx
        .mgr
        .save_connection(sqlite_cfg(&fx), None, None)
        .await
        .unwrap();
    let theirs = open_for(&fx, OTHER, &saved).await.unwrap().workspace_id;
    fx.mgr.state().workspaces.get_mut(&theirs).unwrap().applying = Some(Arc::default());
    assert_open_elsewhere(&open_for(&fx, MAIN, &saved).await.unwrap_err());
    fx.mgr.close_owned_by(OTHER).await.unwrap();
    let ours = open_for(&fx, MAIN, &saved).await.unwrap().workspace_id;
    let outcome = fx
        .mgr
        .changes_apply(&ours, &obj(Some("main"), "items"), &changes, true)
        .await
        .unwrap();
    assert!(outcome.applied, "{outcome:?}");
}

/// A window destroyed while the browse connection of one of its workspaces is being
/// rebuilt: the workspace leaves the map at once, the rebuild finds it gone and connects
/// nothing, and the close ends once the rebuild let go of the workspace's reconnect lock.
#[tokio::test(start_paused = true)]
async fn a_window_destroyed_mid_reconnect_leaks_no_connection() {
    let fx = fixture();
    insert_stub_workspace(&fx.mgr, "w", Arc::new(CatalogSession(Arc::default())));
    let slot = {
        let mut st = fx.mgr.state();
        st.owners.insert("w".into(), OTHER.into());
        let ws = st.workspaces.get_mut("w").unwrap();
        ws.browse_lost = true;
        ws.tunnel.clone()
    };
    let rebuilding = slot.lock().await;
    let m = fx.mgr.clone();
    let reconnect = tokio::spawn(async move { m.browse_any("w").await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!reconnect.is_finished(), "it waits for the reconnect lock");

    let m = fx.mgr.clone();
    let close = tokio::spawn(async move { m.close_owned_by(OTHER).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(fx.mgr.state().workspaces.is_empty(), "out of the map at once");
    assert!(!close.is_finished(), "the tunnel slot is still held");

    drop(rebuilding);
    close.await.unwrap().unwrap();
    assert_eq!(kind_of(reconnect.await.unwrap()), ErrorKind::NotFound);
    let st = fx.mgr.state();
    assert!(st.workspaces.is_empty() && st.owners.is_empty() && st.sessions.is_empty());
}

/// The same while the user's Reconnect of one of its workspaces runs
/// (`reconnect_workspace`): the SQL sessions the reconnect took are closed by it, the
/// workspace goes at once with its `reconnecting` flag, and the reconnect ends `NotFound`
/// without opening anything.
#[tokio::test(start_paused = true)]
async fn a_window_destroyed_mid_user_reconnect_leaks_no_connection() {
    let fx = fixture();
    insert_stub_workspace(&fx.mgr, "w", Arc::new(CatalogSession(Arc::default())));
    let sid = fx
        .mgr
        .register_sql_session("w", Arc::new(CatalogSession(Arc::default())))
        .await
        .unwrap();
    let slot = {
        let mut st = fx.mgr.state();
        st.owners.insert("w".into(), OTHER.into());
        st.workspaces["w"].tunnel.clone()
    };
    // The reconnect stops at the tunnel slot, after it closed the SQL sessions.
    let tunnel = slot.lock().await;
    let m = fx.mgr.clone();
    let reconnect = tokio::spawn(async move { m.reconnect_workspace("w").await.map(|_| ()) });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(!reconnect.is_finished());
    assert!(fx.mgr.state().workspaces["w"].reconnecting);
    assert_eq!(kind_of(fx.mgr.cancel(&sid).await), ErrorKind::NotFound);

    let m = fx.mgr.clone();
    let close = tokio::spawn(async move { m.close_owned_by(OTHER).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(fx.mgr.state().workspaces.is_empty(), "out of the map at once");

    drop(tunnel);
    close.await.unwrap().unwrap();
    assert_eq!(kind_of(reconnect.await.unwrap()), ErrorKind::NotFound);
    let st = fx.mgr.state();
    assert!(st.workspaces.is_empty() && st.owners.is_empty() && st.sessions.is_empty());
    assert!(st.opening.is_empty());
}

/// The workspaces of a destroyed window are closed at the same time, each within the
/// bounds of a workspace close: two of them with stuck connections (a statement that
/// ignores its cancel on the browse connection and on a SQL session) take one cancel
/// bound and one close bound in all, and another window's stuck workspace is left alone.
#[tokio::test(start_paused = true)]
async fn close_owned_by_is_bounded_whatever_the_window_held() {
    let fx = fixture();
    let stuck = || Arc::new(StubbornSession::new(HOUR, Duration::ZERO, Arc::default()));
    let (mut batches, mut queries) = (Vec::new(), Vec::new());
    for (id, owner) in [("w1", OTHER), ("w2", OTHER), ("w-main", MAIN)] {
        let browse = stuck();
        insert_stub_workspace(&fx.mgr, id, browse.clone());
        fx.mgr.state().owners.insert(id.into(), owner.into());
        let sid = fx.mgr.register_sql_session(id, stuck()).await.unwrap();
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        batches.push(tokio::spawn(async move {
            mgr.execute_batch(&s, sql(&["a"]), false, sink).await
        }));
        c.wait_for("started0").await;
        queries.push(busy(&browse).await);
    }
    let start = Instant::now();
    fx.mgr.close_owned_by(OTHER).await.unwrap();
    let took = start.elapsed();
    assert!(took <= CANCEL_TIMEOUT + CLOSE_TIMEOUT + SLACK, "{took:?}");
    let st = fx.mgr.state();
    assert_eq!(st.workspaces.keys().collect::<Vec<_>>(), ["w-main"]);
    assert_eq!(st.sessions.len(), 1, "the first window keeps its SQL session");
    assert_eq!(st.owner_of("w-main"), Some(MAIN));
}
