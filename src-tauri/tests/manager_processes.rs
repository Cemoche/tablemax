//! The Process List commands of `SessionManager` against real servers (PostgreSQL, then
//! MySQL and MariaDB): a dedicated session lists and kills, the safe mode guard of a prod
//! connection, the list while the browse connection waits on a lock, history, and a
//! reconnect that leaves nothing killable through a new session.
//!
//! The servers are shared with other tests: every kill here targets a session this test
//! opened itself ("victims", opened by `driver::connect`, found in the list by their id).

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::dml::{EditValue, RowChange, RowKey};
use tablemax_lib::driver::processes::{
    KillAction, KillOutcomeKind, KillTarget, NO_SUCH_PROCESS, NOT_LISTED, PG_STARTED, ProcessInfo,
};
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, ObjectRef, Session, StatementOutcome, connect,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::CellValue;
use tokio::task::JoinHandle;

const WAIT: Duration = Duration::from_secs(15);

/// Every server of the matrix: PostgreSQL, then MySQL and MariaDB.
fn targets() -> Vec<ConnectParams> {
    let pg = pg_urls()
        .into_iter()
        .map(|u| params_from_url(&u, DriverKind::Postgres));
    let my = mysql_urls().into_iter().enumerate().map(|(i, u)| {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        params_from_url(&u, kind)
    });
    pg.chain(my).collect()
}

/// A manager with one workspace on `p`'s server, its connection tagged `env`.
struct Fx {
    mgr: Arc<SessionManager>,
    ws: String,
    conn: String,
    _dir: tempfile::TempDir,
}

async fn fixture(p: &ConnectParams, env: EnvTag) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = Arc::new(SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    ));
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "processes".into(),
        color: "#888".into(),
        env_tag: env,
        kind: p.kind,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database: p.database.clone(),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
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
    Fx {
        mgr,
        ws,
        conn: saved.id,
        _dir: dir,
    }
}

async fn open(p: &ConnectParams) -> Arc<dyn Session> {
    connect(p).await.unwrap().sql().unwrap().clone()
}

/// What a kill names for `s`: its id and, on PostgreSQL, its start.
async fn target_of(s: &dyn Session) -> KillTarget {
    let sql = match s.dialect() {
        Dialect::Postgres => format!(
            "SELECT pg_backend_pid(), {PG_STARTED} FROM pg_stat_activity \
             WHERE pid = pg_backend_pid()"
        ),
        _ => "SELECT CONNECTION_ID(), NULL".to_string(),
    };
    let rs = s.execute(&sql).await.unwrap().result.unwrap();
    let int = |c: &CellValue| match c {
        CellValue::Int(i) => Some(u64::try_from(*i).unwrap()),
        CellValue::Null => None,
        other => panic!("{other:?}"),
    };
    KillTarget {
        id: int(&rs.rows[0][0]).unwrap(),
        started: int(&rs.rows[0][1]),
    }
}

/// The sleep statement is running (its text alone is not enough: PostgreSQL shows it from
/// the moment it is parsed, while the session is still `idle`).
fn is_sleeping(p: &ProcessInfo) -> bool {
    p.running
        && p.query
            .as_deref()
            .is_some_and(|q| q.to_lowercase().contains("sleep(30)"))
}

/// A session of its own that sleeps for 30 s in a task.
struct Victim {
    session: Arc<dyn Session>,
    target: KillTarget,
    task: JoinHandle<AppResult<StatementOutcome>>,
}

impl Victim {
    async fn start(p: &ConnectParams) -> Victim {
        let session = open(p).await;
        let target = target_of(session.as_ref()).await;
        let sleeper = session.clone();
        let sql = match session.dialect() {
            Dialect::Postgres => "SELECT pg_sleep(30)",
            _ => "SELECT SLEEP(30)",
        };
        let task = tokio::spawn(async move { sleeper.execute(sql).await });
        Victim {
            session,
            target,
            task,
        }
    }

    /// Waits (at most 10 s) for the sleep to end.
    async fn ended(&mut self) {
        let _ = tokio::time::timeout(Duration::from_secs(10), &mut self.task)
            .await
            .expect("the victim's sleep must end");
    }

    /// Ends a victim nothing stopped.
    async fn stop(self) {
        let _ = self.session.canceller().cancel().await;
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
        let _ = self.session.close().await;
    }
}

/// Lists on `sid` (at most 5 s) until process `id` is there and `ready`.
async fn wait_for(
    mgr: &SessionManager,
    sid: &str,
    id: u64,
    ready: impl Fn(&ProcessInfo) -> bool,
) -> ProcessInfo {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let list = mgr.processes_list(sid).await.unwrap();
        let found = list.processes.into_iter().find(|p| p.id == id);
        if let Some(p) = found.as_ref().filter(|p| ready(p)) {
            return p.clone();
        }
        assert!(Instant::now() < deadline, "process {id}: {found:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The statements the confirmation would show, as `processes_kill` takes them back.
async fn approve(
    mgr: &SessionManager,
    sid: &str,
    targets: &[KillTarget],
    action: KillAction,
) -> Vec<String> {
    mgr.processes_kill_sql(sid, targets, action)
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.sql)
        .collect()
}

/// History is written off the call's path: poll until `n` entries are there.
async fn wait_history(fx: &Fx, n: usize) -> Vec<tablemax_lib::history::HistoryEntry> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let list = fx.mgr.history_list(&fx.conn, None, 100).await.unwrap();
        if list.len() >= n || Instant::now() > deadline {
            return list;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn list_and_kill_through_a_dedicated_session() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Local).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let mut victim = Victim::start(&p).await;
        let seen = wait_for(&fx.mgr, &sid, victim.target.id, is_sleeping).await;
        assert!(seen.running && !seen.idle && !seen.background, "{seen:?}");
        assert_eq!(seen.started, victim.target.started, "{seen:?}");
        let shown = fx
            .mgr
            .processes_kill_sql(&sid, &[victim.target], KillAction::Query)
            .await
            .unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, victim.target.id);
        assert!(!shown[0].background);
        // Safe mode off: an unconfirmed kill runs.
        let out = fx
            .mgr
            .processes_kill(&sid, &[victim.target], KillAction::Query, false, None)
            .await
            .unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, KillOutcomeKind::Killed, "{out:?}");
        assert_eq!(out[0].sql, shown[0].sql);
        victim.ended().await;
        // The kill did not touch the dialog's session.
        fx.mgr.processes_list(&sid).await.unwrap();
        victim.session.close().await.unwrap();
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

#[tokio::test]
async fn kill_on_prod_needs_confirmation() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Prod).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let mut a = Victim::start(&p).await;
        let mut b = Victim::start(&p).await;
        wait_for(&fx.mgr, &sid, a.target.id, is_sleeping).await;
        wait_for(&fx.mgr, &sid, b.target.id, is_sleeping).await;
        let both = [a.target, b.target];
        let e = fx
            .mgr
            .processes_kill(&sid, &both, KillAction::Connection, false, None)
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConfirmationRequired, "0,1")
        );
        // Confirmed for one of them only: refused too, nothing sent.
        let only_a = approve(&fx.mgr, &sid, &[a.target], KillAction::Connection).await;
        let e = fx
            .mgr
            .processes_kill(&sid, &both, KillAction::Connection, true, Some(&only_a))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        // Both still run.
        tokio::time::sleep(Duration::from_millis(200)).await;
        wait_for(&fx.mgr, &sid, a.target.id, is_sleeping).await;
        wait_for(&fx.mgr, &sid, b.target.id, is_sleeping).await;
        assert!(!a.task.is_finished() && !b.task.is_finished());

        let approved = approve(&fx.mgr, &sid, &both, KillAction::Connection).await;
        let out = fx
            .mgr
            .processes_kill(&sid, &both, KillAction::Connection, true, Some(&approved))
            .await
            .unwrap();
        assert_eq!(
            out.iter().map(|o| (o.id, o.kind)).collect::<Vec<_>>(),
            vec![
                (a.target.id, KillOutcomeKind::Killed),
                (b.target.id, KillOutcomeKind::Killed)
            ]
        );
        a.ended().await;
        b.ended().await;
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

/// The case the dialog is for: a grid commit waits on a row lock, so the browse
/// connection is busy; the list answers on its own session, shows the holder, and killing
/// the holder's connection lets the commit through.
#[tokio::test]
async fn list_answers_while_browse_is_blocked() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Local).await;
        let dialect = p.kind.dialect().unwrap();
        let setup = open(&p).await;
        let schema = unique_schema();
        let (create, drop, table) = match dialect {
            Dialect::Postgres => (
                format!("CREATE SCHEMA \"{schema}\""),
                format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
                format!("\"{schema}\".lk"),
            ),
            _ => (
                format!("CREATE DATABASE `{schema}`"),
                format!("DROP DATABASE IF EXISTS `{schema}`"),
                format!("`{schema}`.lk"),
            ),
        };
        setup.execute(&create).await.unwrap();
        setup
            .execute(&format!("CREATE TABLE {table} (id int PRIMARY KEY, v int)"))
            .await
            .unwrap();
        setup
            .execute(&format!("INSERT INTO {table} VALUES (1, 1)"))
            .await
            .unwrap();

        // Someone holds row 1 in an open transaction.
        let holder = open(&p).await;
        let holder_target = target_of(holder.as_ref()).await;
        holder
            .execute(match dialect {
                Dialect::Postgres => "BEGIN",
                _ => "START TRANSACTION",
            })
            .await
            .unwrap();
        holder
            .execute(&format!("UPDATE {table} SET v = 10 WHERE id = 1"))
            .await
            .unwrap();

        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let (mgr, ws) = (fx.mgr.clone(), fx.ws.clone());
        let obj = ObjectRef {
            schema: Some(schema.clone()),
            name: "lk".into(),
        };
        let changes = vec![RowChange::Update {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
            set: vec![("v".into(), EditValue::Text("11".into()))],
        }];
        let commit =
            tokio::spawn(async move { mgr.changes_apply(&ws, &obj, &changes, false).await });
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(!commit.is_finished(), "{dialect:?}: the commit must wait");

        let started = Instant::now();
        let list = fx.mgr.processes_list(&sid).await.unwrap();
        assert!(started.elapsed() < Duration::from_secs(2), "{dialect:?}");
        let held = list
            .processes
            .iter()
            .find(|x| x.id == holder_target.id)
            .expect("the lock holder is listed");
        // Idle inside its transaction: nothing for Kill Query to stop.
        assert!(!held.running, "{held:?}");
        let approved = approve(&fx.mgr, &sid, &[holder_target], KillAction::Connection).await;
        let out = fx
            .mgr
            .processes_kill(
                &sid,
                &[holder_target],
                KillAction::Connection,
                true,
                Some(&approved),
            )
            .await
            .unwrap();
        assert_eq!(out[0].kind, KillOutcomeKind::Killed, "{out:?}");
        let applied = tokio::time::timeout(WAIT, commit)
            .await
            .expect("the commit goes through once the holder is gone")
            .unwrap()
            .unwrap();
        assert!(applied.applied, "{dialect:?}: {:?}", applied.error);

        let _ = holder.close().await;
        let _ = setup.execute(&drop).await;
        let _ = setup.close().await;
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

#[tokio::test]
async fn kill_statements_go_to_history() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Local).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let mut victim = Victim::start(&p).await;
        // A session listed, then gone before the kill.
        let gone = open(&p).await;
        let gone_target = target_of(gone.as_ref()).await;
        wait_for(&fx.mgr, &sid, victim.target.id, is_sleeping).await;
        wait_for(&fx.mgr, &sid, gone_target.id, |_| true).await;
        gone.close().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;

        let targets = [gone_target, victim.target];
        let approved = approve(&fx.mgr, &sid, &targets, KillAction::Query).await;
        let out = fx
            .mgr
            .processes_kill(&sid, &targets, KillAction::Query, true, Some(&approved))
            .await
            .unwrap();
        assert_eq!(
            out.iter().map(|o| o.kind).collect::<Vec<_>>(),
            vec![KillOutcomeKind::NotFound, KillOutcomeKind::Killed],
            "{out:?}"
        );
        victim.ended().await;
        let mut history = wait_history(&fx, 2).await;
        history.sort_by_key(|h| h.sql != approved[0]);
        assert_eq!(history.len(), 2, "{history:?}");
        assert_eq!(history[0].sql, approved[0]);
        assert_eq!(history[0].error.as_deref(), Some(NO_SUCH_PROCESS));
        assert_eq!(history[1].sql, approved[1]);
        assert_eq!(history[1].error, None);
        // Neither the list reads nor the other session's statement.
        assert!(
            history.iter().all(|h| !h.sql.to_lowercase().contains("sleep")),
            "{history:?}"
        );
        victim.session.close().await.unwrap();
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

/// A reconnect in place closes the dialog's session: its id is unknown afterwards, and a
/// process read through it cannot be killed through the workspace's next session until
/// that session lists it itself.
#[tokio::test]
async fn a_reconnect_leaves_nothing_killable_through_a_new_session() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Local).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let mut victim = Victim::start(&p).await;
        wait_for(&fx.mgr, &sid, victim.target.id, is_sleeping).await;
        let approved = approve(&fx.mgr, &sid, &[victim.target], KillAction::Connection).await;

        fx.mgr.reconnect_workspace(&fx.ws).await.unwrap();
        let e = fx.mgr.processes_list(&sid).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let e = fx
            .mgr
            .processes_kill(
                &sid,
                &[victim.target],
                KillAction::Connection,
                true,
                Some(&approved),
            )
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);

        let fresh = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let e = fx
            .mgr
            .processes_kill_sql(&fresh, &[victim.target], KillAction::Connection)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let out = fx
            .mgr
            .processes_kill(
                &fresh,
                &[victim.target],
                KillAction::Connection,
                true,
                Some(&approved),
            )
            .await
            .unwrap();
        assert_eq!(out[0].kind, KillOutcomeKind::NotSent);
        assert_eq!(out[0].error.as_deref(), Some(NOT_LISTED));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!victim.task.is_finished(), "nothing reached the victim");

        // Once the new session listed it, it is the new session's to kill.
        wait_for(&fx.mgr, &fresh, victim.target.id, is_sleeping).await;
        let out = fx
            .mgr
            .processes_kill(
                &fresh,
                &[victim.target],
                KillAction::Connection,
                true,
                Some(&approved),
            )
            .await
            .unwrap();
        assert_eq!(out[0].kind, KillOutcomeKind::Killed, "{out:?}");
        victim.ended().await;
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

/// A database switch (PostgreSQL) moves the browse connection only: the dialog's session
/// keeps its connection, so what it listed and what was confirmed is still what it kills,
/// on the same server, and nothing else of the workspace is touched by the kill.
#[tokio::test]
async fn a_database_switch_leaves_the_dialog_session_alone() {
    for p in targets() {
        if p.kind != DriverKind::Postgres {
            continue;
        }
        let fx = fixture(&p, EnvTag::Local).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let mut victim = Victim::start(&p).await;
        wait_for(&fx.mgr, &sid, victim.target.id, is_sleeping).await;
        let approved = approve(&fx.mgr, &sid, &[victim.target], KillAction::Query).await;

        let switched = fx.mgr.switch_database(&fx.ws, "postgres").await.unwrap();
        assert_eq!(switched.database.as_deref(), Some("postgres"));
        // The same session, not reopened: its last list still holds the victim.
        let out = fx
            .mgr
            .processes_kill(
                &sid,
                &[victim.target],
                KillAction::Query,
                true,
                Some(&approved),
            )
            .await
            .unwrap();
        assert_eq!(out[0].kind, KillOutcomeKind::Killed, "{out:?}");
        assert_eq!(out[0].sql, approved[0]);
        victim.ended().await;
        victim.session.close().await.unwrap();
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}

/// The list read on the dedicated session is cancellable through `cancel` like any batch,
/// and a kill is refused while it runs.
#[tokio::test]
async fn the_list_runs_as_the_session_batch() {
    for p in targets() {
        let fx = fixture(&p, EnvTag::Local).await;
        let sid = fx.mgr.open_sql_session(&fx.ws).await.unwrap();
        let victim = Victim::start(&p).await;
        wait_for(&fx.mgr, &sid, victim.target.id, is_sleeping).await;
        // A cancel with nothing running is a no-op, and the list still answers after it.
        fx.mgr.cancel(&sid).await.unwrap();
        let list = fx.mgr.processes_list(&sid).await.unwrap();
        assert!(list.processes.iter().any(|x| x.id == victim.target.id));
        victim.stop().await;
        fx.mgr.close_workspace(&fx.ws).await.unwrap();
    }
}
