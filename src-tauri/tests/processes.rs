//! `driver::processes` against real servers (PostgreSQL, then MySQL and MariaDB): the list
//! shows other sessions and never its own, `kill` stops the right process and only that
//! one (on PostgreSQL, only the session that started when the list said), and says what
//! happened for each target.
//!
//! A "victim" is a session of its own, opened by `driver::connect`, that sleeps for 30 s
//! in a task; tests find it in the list by its process id.

mod common;

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use common::{mysql_urls, params_from_url, pg_urls};
use tablemax_lib::driver::processes::{
    self, KillAction, KillOutcome, KillOutcomeKind, KillTarget, NO_SUCH_PROCESS, NOT_A_SESSION,
    OWN_CONNECTION, PG_STARTED, ProcessInfo, kill_sql,
};
use tablemax_lib::driver::{
    ConnectParams, Dialect, DriverKind, Session, StatementOutcome, connect,
};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::value::CellValue;
use tokio::task::JoinHandle;

/// The documented, fake password of the accounts the tests create.
const TEST_PASSWORD: &str = "tablemax";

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

async fn open(p: &ConnectParams) -> Arc<dyn Session> {
    connect(p).await.unwrap().sql().unwrap().clone()
}

async fn first_cell(s: &dyn Session, sql: &str) -> CellValue {
    s.execute(sql).await.unwrap().result.unwrap().rows[0][0].clone()
}

/// The process id of `s`, asked to the server.
async fn id_of(s: &dyn Session) -> u64 {
    let sql = match s.dialect() {
        Dialect::Postgres => "SELECT pg_backend_pid()",
        _ => "SELECT CONNECTION_ID()",
    };
    match first_cell(s, sql).await {
        CellValue::Int(id) => u64::try_from(id).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// What a kill names for `s`: its process id and, on PostgreSQL, its start, asked to the
/// server with the list's own expression.
async fn target_of(s: &dyn Session) -> KillTarget {
    match s.dialect() {
        Dialect::Postgres => {
            let sql = format!(
                "SELECT pg_backend_pid(), {PG_STARTED} FROM pg_stat_activity \
                 WHERE pid = pg_backend_pid()"
            );
            let rs = s.execute(&sql).await.unwrap().result.unwrap();
            let (CellValue::Int(id), CellValue::Int(started)) = (&rs.rows[0][0], &rs.rows[0][1])
            else {
                panic!("{:?}", rs.rows)
            };
            KillTarget {
                id: u64::try_from(*id).unwrap(),
                started: Some(u64::try_from(*started).unwrap()),
            }
        }
        _ => KillTarget {
            id: id_of(s).await,
            started: None,
        },
    }
}

/// The target of a process as the list showed it.
fn listed(p: &ProcessInfo) -> KillTarget {
    KillTarget {
        id: p.id,
        started: p.started,
    }
}

/// `processes::kill` without a caller's cancel.
async fn kill(
    s: &dyn Session,
    targets: &[KillTarget],
    action: KillAction,
) -> AppResult<Vec<KillOutcome>> {
    processes::kill(s, targets, action, &AtomicBool::new(false)).await
}

fn sleep_sql(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::Postgres => "SELECT pg_sleep(30)",
        _ => "SELECT SLEEP(30)",
    }
}

/// The sleep statement is running. Its text alone does not say so: PostgreSQL shows the
/// text of a statement from the moment it is parsed, while the session is still `idle`
/// (seen in CI: `state: idle`, `query: SELECT pg_sleep(30)`), so a list read in that
/// window is not yet a busy session.
fn is_sleeping(p: &ProcessInfo) -> bool {
    !p.idle
        && p.query
            .as_deref()
            .is_some_and(|q| q.to_lowercase().contains("sleep(30)"))
}

/// A session that sleeps for 30 s in a task.
struct Victim {
    session: Arc<dyn Session>,
    id: u64,
    target: KillTarget,
    task: JoinHandle<AppResult<StatementOutcome>>,
    started: Instant,
}

impl Victim {
    async fn start(p: &ConnectParams) -> Victim {
        let session = open(p).await;
        let target = target_of(session.as_ref()).await;
        let id = target.id;
        let sleeper = session.clone();
        let sql = sleep_sql(session.dialect());
        let started = Instant::now();
        let task = tokio::spawn(async move { sleeper.execute(sql).await });
        Victim {
            session,
            id,
            target,
            task,
            started,
        }
    }

    /// How the sleep ended (it must, within 10 s).
    async fn ended(&mut self) -> AppResult<StatementOutcome> {
        let res = tokio::time::timeout(Duration::from_secs(10), &mut self.task)
            .await
            .expect("the victim's sleep must end")
            .unwrap();
        assert!(
            self.started.elapsed() < Duration::from_secs(25),
            "the sleep ran to its end"
        );
        res
    }

    /// Ends a victim nothing stopped, so no sleeping session is left on the server.
    async fn stop(self) {
        let _ = self.session.canceller().cancel().await;
        let _ = tokio::time::timeout(Duration::from_secs(10), self.task).await;
        let _ = self.session.close().await;
    }
}

/// Polls the list (at most 5 s) until process `id` is there and `ready`.
async fn wait_for(
    lister: &dyn Session,
    id: u64,
    what: &str,
    ready: impl Fn(&ProcessInfo) -> bool,
) -> ProcessInfo {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let list = processes::list(lister).await.unwrap();
        let found = list.processes.into_iter().find(|p| p.id == id);
        if let Some(p) = found.as_ref().filter(|p| ready(p)) {
            return p.clone();
        }
        assert!(
            Instant::now() < deadline,
            "process {id} never {what}: {found:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Polls the list (at most 5 s) until process `id` is no longer in it.
async fn wait_gone(lister: &dyn Session, id: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let list = processes::list(lister).await.unwrap();
        if list.processes.iter().all(|p| p.id != id) {
            return;
        }
        assert!(Instant::now() < deadline, "process {id} is still listed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn outcome(
    dialect: Dialect,
    target: KillTarget,
    action: KillAction,
    kind: KillOutcomeKind,
    error: Option<&str>,
) -> KillOutcome {
    KillOutcome {
        id: target.id,
        sql: kill_sql(dialect, &target, action).unwrap(),
        kind,
        error: error.map(String::from),
    }
}

fn killed(dialect: Dialect, target: KillTarget, action: KillAction) -> KillOutcome {
    outcome(dialect, target, action, KillOutcomeKind::Killed, None)
}

/// A login account without any server-wide privilege, named `tmx_proc_<n>`; dropped on
/// drop, even when an assertion fails.
struct Account {
    admin: ConnectParams,
    name: String,
}

impl Account {
    /// With `read_all_stats` (PostgreSQL), the account also reads every session's details
    /// (`pg_read_all_stats`), but still may not signal them.
    async fn create(admin: &ConnectParams, read_all_stats: bool) -> Account {
        let name = format!("tmx_proc_{}", uuid::Uuid::new_v4().as_u128() as u32);
        let s = open(admin).await;
        let statements = match s.dialect() {
            Dialect::Postgres => {
                let mut v = vec![format!(
                    "CREATE ROLE \"{name}\" LOGIN PASSWORD '{TEST_PASSWORD}'"
                )];
                if read_all_stats {
                    v.push(format!("GRANT pg_read_all_stats TO \"{name}\""));
                }
                v
            }
            _ => {
                let db = admin.database.as_deref().expect("test url with a database");
                vec![
                    format!("CREATE USER '{name}'@'%' IDENTIFIED BY '{TEST_PASSWORD}'"),
                    format!("GRANT SELECT ON `{db}`.* TO '{name}'@'%'"),
                ]
            }
        };
        // The guard exists before the first statement: a half-created account is dropped too.
        let account = Account {
            admin: admin.clone(),
            name,
        };
        for sql in statements {
            s.execute(&sql).await.unwrap();
        }
        s.close().await.unwrap();
        account
    }

    fn params(&self) -> ConnectParams {
        let mut p = self.admin.clone();
        p.user = self.name.clone();
        p.password = Some(TEST_PASSWORD.into());
        p
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        let admin = self.admin.clone();
        let sql = match admin.kind {
            DriverKind::Postgres => format!("DROP ROLE IF EXISTS \"{}\"", self.name),
            _ => format!("DROP USER IF EXISTS '{}'@'%'", self.name),
        };
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(any) = connect(&admin).await
                    && let Ok(s) = any.sql()
                {
                    let _ = s.execute(&sql).await;
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

#[tokio::test]
async fn lists_other_sessions_not_its_own() {
    for p in targets() {
        let lister = open(&p).await;
        let me = id_of(lister.as_ref()).await;
        let victim = Victim::start(&p).await;
        let seen = wait_for(lister.as_ref(), victim.id, "slept for a second", |x| {
            is_sleeping(x) && x.seconds.is_some_and(|s| s >= 1)
        })
        .await;
        assert_eq!(seen.user.as_deref(), Some(p.user.as_str()), "{seen:?}");
        assert_eq!(seen.database, p.database, "{seen:?}");
        assert!(seen.seconds.unwrap() < 30, "{seen:?}");
        assert!(!seen.idle && !seen.background && seen.running, "{seen:?}");
        // The session's identity: on PostgreSQL its start, as the session itself reads it.
        assert_eq!(listed(&seen), victim.target, "{seen:?}");
        // A TCP client: `address:port`.
        let (_, port) = seen.host.as_deref().unwrap().rsplit_once(':').unwrap();
        assert!(port.parse::<u16>().is_ok(), "{seen:?}");
        match lister.dialect() {
            Dialect::Postgres => {
                assert_eq!(seen.state.as_deref(), Some("active"), "{seen:?}");
                assert_eq!(seen.wait.as_deref(), Some("Timeout: PgSleep"), "{seen:?}");
                // A running statement is in a transaction of its own.
                assert!(seen.transaction_seconds.is_some_and(|s| s < 30), "{seen:?}");
            }
            _ => {
                assert_eq!(seen.state.as_deref(), Some("Query"), "{seen:?}");
                assert_eq!(seen.wait.as_deref(), Some("User sleep"), "{seen:?}");
                assert_eq!(seen.transaction_seconds, None);
                assert_eq!(seen.application, None);
            }
        }
        let list = processes::list(lister.as_ref()).await.unwrap();
        assert!(!list.truncated);
        assert!(list.processes.iter().any(|x| x.id == victim.id));
        assert!(list.processes.iter().all(|x| x.id != me), "{me}");
        // The list did not move the session to another connection.
        assert_eq!(id_of(lister.as_ref()).await, me);
        victim.stop().await;
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn idle_sessions_are_marked() {
    for p in targets() {
        let lister = open(&p).await;
        let quiet = open(&p).await;
        let id = id_of(quiet.as_ref()).await;
        let seen = wait_for(lister.as_ref(), id, "became idle", |x| x.idle).await;
        assert!(!seen.background && !seen.running, "{seen:?}");
        let state = match lister.dialect() {
            Dialect::Postgres => "idle",
            _ => "Sleep",
        };
        assert_eq!(seen.state.as_deref(), Some(state), "{seen:?}");
        // A busy session is not idle.
        let victim = Victim::start(&p).await;
        let busy = wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        assert!(!busy.idle && busy.running, "{busy:?}");
        // PostgreSQL: a session idle in a transaction is not idle, and runs nothing.
        if lister.dialect() == Dialect::Postgres {
            quiet.execute("BEGIN").await.unwrap();
            let open_tx = wait_for(lister.as_ref(), id, "opened a transaction", |x| {
                x.state.as_deref() == Some("idle in transaction")
            })
            .await;
            assert!(!open_tx.idle && !open_tx.running, "{open_tx:?}");
            quiet.execute("ROLLBACK").await.unwrap();
        }
        victim.stop().await;
        quiet.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn background_processes_are_marked() {
    for p in targets() {
        let lister = open(&p).await;
        let client = open(&p).await;
        let client_target = target_of(client.as_ref()).await;
        let id = client_target.id;
        let list = processes::list(lister.as_ref()).await.unwrap();
        let background: Vec<&ProcessInfo> =
            list.processes.iter().filter(|x| x.background).collect();
        // A client session is never one of them.
        assert!(background.iter().all(|x| x.id != id), "{background:?}");
        assert!(list.processes.iter().any(|x| x.id == id && !x.background));
        match lister.dialect() {
            // The checkpointer, the background writer…: no state, never idle.
            Dialect::Postgres => {
                assert!(!background.is_empty(), "{:?}", list.processes);
                assert!(
                    background.iter().all(|x| !x.idle && x.state.is_none()),
                    "{background:?}"
                );
                // The server does not signal its auxiliary processes: said for that row,
                // which is still listed (not "no such process"), and nothing is stopped.
                let checkpointer = first_cell(
                    lister.as_ref(),
                    "SELECT pid FROM pg_stat_activity WHERE backend_type = 'checkpointer'",
                )
                .await;
                let CellValue::Int(pid) = checkpointer else {
                    panic!("{checkpointer:?}")
                };
                let pid = u64::try_from(pid).unwrap();
                let shown = background.iter().find(|x| x.id == pid).expect("listed");
                let cp = listed(shown);
                assert!(cp.started.is_some(), "{shown:?}");
                for action in [KillAction::Query, KillAction::Connection] {
                    let out = kill(lister.as_ref(), &[cp], action).await.unwrap();
                    assert_eq!(
                        out,
                        vec![outcome(
                            Dialect::Postgres,
                            cp,
                            action,
                            KillOutcomeKind::NotAClient,
                            Some(NOT_A_SESSION)
                        )]
                    );
                }
                // The next target is still handled (an idle client: the cancel is sent,
                // and the server ignores it).
                let out = kill(lister.as_ref(), &[cp, client_target], KillAction::Query)
                    .await
                    .unwrap();
                assert_eq!(out[0].kind, KillOutcomeKind::NotAClient);
                assert_eq!(
                    out[1],
                    killed(Dialect::Postgres, client_target, KillAction::Query)
                );
                assert_eq!(id_of(client.as_ref()).await, id);
                let after = processes::list(lister.as_ref()).await.unwrap();
                assert!(after.processes.iter().any(|x| x.id == pid && x.background));
            }
            _ => {
                // The event scheduler thread, where the server runs one (MySQL's default).
                let scheduler = first_cell(lister.as_ref(), "SELECT @@event_scheduler").await;
                if scheduler == CellValue::Text("ON".into()) {
                    assert!(
                        background
                            .iter()
                            .any(|x| x.user.as_deref() == Some("event_scheduler")),
                        "{:?}",
                        list.processes
                    );
                }
            }
        }
        client.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn kill_query_keeps_the_session() {
    for p in targets() {
        let lister = open(&p).await;
        let dialect = lister.dialect();
        let mut victim = Victim::start(&p).await;
        wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        let out = kill(lister.as_ref(), &[victim.target], KillAction::Query)
            .await
            .unwrap();
        assert_eq!(out, vec![killed(dialect, victim.target, KillAction::Query)]);
        match victim.ended().await {
            Err(e) => assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message),
            // MySQL and MariaDB end an interrupted SLEEP() with a normal result: 1, not 0.
            Ok(done) => {
                assert_ne!(dialect, Dialect::Postgres);
                assert_eq!(done.result.unwrap().rows[0][0], CellValue::Int(1));
            }
        }
        // Same session, same connection, still usable.
        assert_eq!(
            first_cell(victim.session.as_ref(), "SELECT 1").await,
            CellValue::Int(1)
        );
        assert_eq!(id_of(victim.session.as_ref()).await, victim.id);
        assert!(!victim.session.is_lost());
        victim.session.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn kill_connection_ends_it() {
    for p in targets() {
        let lister = open(&p).await;
        let dialect = lister.dialect();
        let mut victim = Victim::start(&p).await;
        // A bystander of the same account must not be touched.
        let bystander = open(&p).await;
        let bystander_id = id_of(bystander.as_ref()).await;
        wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        let out = kill(lister.as_ref(), &[victim.target], KillAction::Connection)
            .await
            .unwrap();
        assert_eq!(
            out,
            vec![killed(dialect, victim.target, KillAction::Connection)]
        );
        if let Err(e) = victim.ended().await {
            assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
        }
        let after = victim.session.execute("SELECT 1").await.unwrap_err();
        assert_eq!(after.kind, ErrorKind::ConnectionLost, "{}", after.message);
        // The driver notices the closed socket on its own task: give it a moment.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !victim.session.is_lost() {
            assert!(Instant::now() < deadline, "the victim never saw its loss");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        wait_gone(lister.as_ref(), victim.id).await;
        assert_eq!(id_of(bystander.as_ref()).await, bystander_id);
        bystander.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn kill_of_a_gone_process_is_reported() {
    for p in targets() {
        let lister = open(&p).await;
        let dialect = lister.dialect();
        let gone = open(&p).await;
        let gone_target = target_of(gone.as_ref()).await;
        gone.close().await.unwrap();
        wait_gone(lister.as_ref(), gone_target.id).await;
        let mut victim = Victim::start(&p).await;
        wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        let not_found = |action| {
            outcome(
                dialect,
                gone_target,
                action,
                KillOutcomeKind::NotFound,
                Some(NO_SUCH_PROCESS),
            )
        };
        for action in [KillAction::Query, KillAction::Connection] {
            let out = kill(lister.as_ref(), &[gone_target], action).await.unwrap();
            assert_eq!(out, vec![not_found(action)]);
        }
        // Reported for that target only: the next target is still stopped.
        let out = kill(
            lister.as_ref(),
            &[gone_target, victim.target],
            KillAction::Query,
        )
        .await
        .unwrap();
        assert_eq!(
            out,
            vec![
                not_found(KillAction::Query),
                killed(dialect, victim.target, KillAction::Query),
            ]
        );
        let _ = victim.ended().await;
        victim.session.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

/// PostgreSQL gives the pid of an ended session to a later one: a target whose start is
/// not the session's (what a list read before the pid was reused would hold) names no
/// session, and the session that has the pid now is left alone.
#[tokio::test]
async fn a_pid_with_another_start_is_not_killed() {
    for p in targets() {
        let lister = open(&p).await;
        let dialect = lister.dialect();
        if dialect != Dialect::Postgres {
            // MySQL and MariaDB give no start time: a target is its id alone there.
            lister.close().await.unwrap();
            continue;
        }
        let victim = Victim::start(&p).await;
        wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        let started = victim.target.started.unwrap();
        for other in [started - 1, started + 1, 1] {
            let stale = KillTarget {
                id: victim.id,
                started: Some(other),
            };
            for action in [KillAction::Query, KillAction::Connection] {
                let out = kill(lister.as_ref(), &[stale], action).await.unwrap();
                assert_eq!(
                    out,
                    vec![outcome(
                        dialect,
                        stale,
                        action,
                        KillOutcomeKind::NotFound,
                        Some(NO_SUCH_PROCESS)
                    )]
                );
            }
        }
        // Still sleeping, on its own connection.
        let still = wait_for(lister.as_ref(), victim.id, "kept sleeping", is_sleeping).await;
        assert!(still.running && still.seconds.is_some());
        assert!(!victim.task.is_finished());
        assert!(!victim.session.is_lost());
        victim.stop().await;
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn own_connection_cannot_be_killed() {
    for p in targets() {
        let lister = open(&p).await;
        let dialect = lister.dialect();
        let me_target = target_of(lister.as_ref()).await;
        let me = me_target.id;
        let own = |action| {
            outcome(
                dialect,
                me_target,
                action,
                KillOutcomeKind::NotSent,
                Some(OWN_CONNECTION),
            )
        };
        for action in [KillAction::Query, KillAction::Connection] {
            let out = kill(lister.as_ref(), &[me_target], action).await.unwrap();
            assert_eq!(out, vec![own(action)]);
        }
        // Among other targets too: the others are stopped, the list's session stays.
        let mut victim = Victim::start(&p).await;
        wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        let out = kill(
            lister.as_ref(),
            &[me_target, victim.target],
            KillAction::Connection,
        )
        .await
        .unwrap();
        assert_eq!(
            out,
            vec![
                own(KillAction::Connection),
                killed(dialect, victim.target, KillAction::Connection),
            ]
        );
        // The statement itself refuses the session that runs it too (PostgreSQL): sent
        // as is, it signals nothing.
        if dialect == Dialect::Postgres {
            let sql = kill_sql(dialect, &me_target, KillAction::Connection).unwrap();
            let answer = lister.execute(&sql).await.unwrap().result.unwrap();
            assert!(answer.rows.is_empty(), "{:?}", answer.rows);
        }
        let _ = victim.ended().await;
        assert!(!lister.is_lost());
        assert_eq!(id_of(lister.as_ref()).await, me);
        // An id no process can have refuses the whole request; nothing is stopped.
        let bystander = open(&p).await;
        let bystander_target = target_of(bystander.as_ref()).await;
        let bystander_id = bystander_target.id;
        // MySQL reads the id of KILL modulo 2^32: its own id + 2^32 would be itself, the
        // bystander's + 2^32 the bystander. Refused everywhere, before anything is sent.
        for base in [me_target, bystander_target] {
            let wrapped = KillTarget {
                id: base.id + (1 << 32),
                ..base
            };
            for action in [KillAction::Query, KillAction::Connection] {
                let e = kill(lister.as_ref(), &[wrapped], action).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{wrapped:?}");
            }
        }
        assert!(!lister.is_lost());
        assert_eq!(id_of(lister.as_ref()).await, me);
        assert_eq!(id_of(bystander.as_ref()).await, bystander_id);
        let zero = KillTarget {
            id: 0,
            ..bystander_target
        };
        let e = kill(
            lister.as_ref(),
            &[bystander_target, zero],
            KillAction::Connection,
        )
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(id_of(bystander.as_ref()).await, bystander_id);
        bystander.close().await.unwrap();
        lister.close().await.unwrap();
    }
}

#[tokio::test]
async fn restricted_account_lists_and_is_refused() {
    for p in targets() {
        let admin = open(&p).await;
        let dialect = admin.dialect();
        let account = Account::create(&p, false).await;
        let restricted = open(&account.params()).await;
        let me = id_of(restricted.as_ref()).await;
        // One sleeping session of the superuser, one of the restricted account itself.
        let victim = Victim::start(&p).await;
        let mut own = Victim::start(&account.params()).await;
        wait_for(admin.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        wait_for(admin.as_ref(), own.id, "started sleeping", is_sleeping).await;

        let list = processes::list(restricted.as_ref()).await.unwrap();
        assert!(list.processes.iter().all(|x| x.id != me));
        let mine = list.processes.iter().find(|x| x.id == own.id).unwrap();
        assert!(is_sleeping(mine), "{mine:?}");
        assert_eq!(mine.user.as_deref(), Some(account.name.as_str()));
        let theirs = list.processes.iter().find(|x| x.id == victim.id);
        match dialect {
            // PostgreSQL shows the other accounts' sessions without their statement.
            Dialect::Postgres => {
                let theirs = theirs.expect("the superuser's session is listed");
                assert_eq!(theirs.query.as_deref(), Some("<insufficient privilege>"));
                assert_eq!(theirs.user.as_deref(), Some(p.user.as_str()));
                assert_eq!(theirs.state, None, "{theirs:?}");
                // Its start is hidden too: as listed, it cannot even be named in a kill.
                assert_eq!(theirs.started, None, "{theirs:?}");
                for action in [KillAction::Query, KillAction::Connection] {
                    let e = kill(restricted.as_ref(), &[listed(theirs)], action)
                        .await
                        .unwrap_err();
                    assert_eq!(e.kind, ErrorKind::Invalid);
                }
                assert_eq!(listed(mine), own.target);
            }
            // Without PROCESS, MySQL and MariaDB list the account's own sessions only.
            _ => {
                assert_eq!(theirs, None);
                assert!(
                    list.processes
                        .iter()
                        .all(|x| x.user.as_deref() == Some(account.name.as_str())),
                    "{:?}",
                    list.processes
                );
            }
        }

        // Stopping the superuser's session is refused for that target; the next one is
        // stopped. MySQL / MariaDB refuse it (error 1095). On PostgreSQL the account does
        // not see the session's start, so even its true identity names no session it can
        // see: "no such process", and nothing is signalled.
        let refused = match dialect {
            Dialect::Postgres => KillOutcomeKind::NotFound,
            _ => KillOutcomeKind::NotPermitted,
        };
        for action in [KillAction::Query, KillAction::Connection] {
            let out = kill(restricted.as_ref(), &[victim.target], action)
                .await
                .unwrap();
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].sql, kill_sql(dialect, &victim.target, action).unwrap());
            assert_eq!(out[0].kind, refused, "{out:?}");
            let error = out[0].error.as_deref().expect("refused");
            assert!(!error.is_empty(), "{error}");
            // The refusal is about the kill, never the other session's statement.
            assert!(!error.to_lowercase().contains("sleep"), "{error}");
        }
        let out = kill(
            restricted.as_ref(),
            &[victim.target, own.target],
            KillAction::Query,
        )
        .await
        .unwrap();
        assert_eq!(out[0].kind, refused, "{out:?}");
        assert_eq!(out[1], killed(dialect, own.target, KillAction::Query));
        let _ = own.ended().await;
        // PostgreSQL: an account that reads every session (`pg_read_all_stats`) names the
        // superuser's session exactly, and the server refuses to signal it (42501).
        if dialect == Dialect::Postgres {
            let reader = Account::create(&p, true).await;
            let watcher = open(&reader.params()).await;
            let seen = wait_for(watcher.as_ref(), victim.id, "is seen", is_sleeping).await;
            assert_eq!(listed(&seen), victim.target);
            for action in [KillAction::Query, KillAction::Connection] {
                let out = kill(watcher.as_ref(), &[victim.target], action)
                    .await
                    .unwrap();
                assert_eq!(out[0].kind, KillOutcomeKind::NotPermitted, "{out:?}");
                let error = out[0].error.as_deref().unwrap();
                assert!(!error.to_lowercase().contains("sleep"), "{error}");
            }
            watcher.close().await.unwrap();
        }
        // The superuser's session never noticed.
        let still = wait_for(admin.as_ref(), victim.id, "kept sleeping", is_sleeping).await;
        assert!(!still.idle);
        assert!(!victim.task.is_finished());

        own.session.close().await.unwrap();
        restricted.close().await.unwrap();
        victim.stop().await;
        admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn tablemax_sessions_are_named() {
    for p in targets() {
        let lister = open(&p).await;
        let victim = Victim::start(&p).await;
        let seen = wait_for(lister.as_ref(), victim.id, "started sleeping", is_sleeping).await;
        match lister.dialect() {
            Dialect::Postgres => assert_eq!(seen.application.as_deref(), Some("TableMax")),
            // MySQL and MariaDB have no application name in the process list.
            _ => assert_eq!(seen.application, None),
        }
        victim.stop().await;
        lister.close().await.unwrap();
    }
}
