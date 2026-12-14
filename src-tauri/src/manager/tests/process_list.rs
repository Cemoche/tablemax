//! Process List commands of the session manager (`processes_list`, `processes_kill_sql`,
//! `processes_kill`) on fake MySQL sessions: batch control, time limit, safe mode, the
//! confirmed statements, the targets a session may kill, history. The real servers are in
//! `tests/manager_processes.rs`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;

use super::*;
use crate::driver::catalog::{Catalog, DbRoutine};
use crate::driver::dml::ApplyOutcome;
use crate::driver::meta::TableInfo;
use crate::driver::processes::{
    KillOutcomeKind, MAX_KILL_TARGETS, NO_PROCESSES, NO_SUCH_PROCESS, NO_TARGETS, NOT_LISTED,
};
use crate::driver::query::Statement;
use crate::driver::{Canceller, ColumnMeta, DbObject, ObjectRef};
use crate::store::EnvTag;
use crate::value::CellValue;

/// The id of the fake session itself.
const OWN: u64 = 1;

/// What the fake server lists: id, user, command, statement.
type Row = (u64, &'static str, &'static str, Option<&'static str>);

/// A MySQL session that records what it is sent, lists `rows`, and answers `KILL` with OK,
/// or "Unknown thread id" for an id in `gone`. A statement starting with `block` waits for
/// the session's cancel, then fails as interrupted.
struct ProcSession {
    rows: Mutex<Vec<Row>>,
    gone: Vec<u64>,
    block: Mutex<Option<&'static str>>,
    sent: Mutex<Vec<String>>,
    cancels: Arc<AtomicUsize>,
    cancel: Arc<tokio::sync::Notify>,
}

struct WakeCanceller(Arc<AtomicUsize>, Arc<tokio::sync::Notify>);

#[async_trait]
impl Canceller for WakeCanceller {
    async fn cancel(&self) -> AppResult<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        self.1.notify_one();
        Ok(())
    }
}

impl ProcSession {
    fn new(rows: Vec<Row>) -> Self {
        Self {
            rows: Mutex::new(rows),
            gone: vec![],
            block: Mutex::new(None),
            sent: Mutex::new(vec![]),
            cancels: Arc::default(),
            cancel: Arc::default(),
        }
    }

    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    fn kills(&self) -> Vec<String> {
        self.sent()
            .into_iter()
            .filter(|s| s.starts_with("KILL"))
            .collect()
    }

    fn block(&self, prefix: Option<&'static str>) {
        *self.block.lock().unwrap() = prefix;
    }
}

fn stub<T>() -> AppResult<T> {
    Err(AppError::new(ErrorKind::Invalid, "stub"))
}

fn text(s: &str) -> CellValue {
    CellValue::Text(s.into())
}

#[async_trait]
impl SessionBase for ProcSession {
    fn server_version(&self) -> String {
        "stub".into()
    }
    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        stub()
    }
    async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
        stub()
    }
    async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
        stub()
    }
    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(WakeCanceller(self.cancels.clone(), self.cancel.clone()))
    }
    async fn close(&self) -> AppResult<()> {
        Ok(())
    }
    async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
        stub()
    }
    async fn list_databases(&self) -> AppResult<Vec<String>> {
        stub()
    }
}

#[async_trait]
impl Session for ProcSession {
    fn dialect(&self) -> Dialect {
        Dialect::MySql
    }
    async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
        stub()
    }
    async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
        stub()
    }
    async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
        stub()
    }
    async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
        stub()
    }
    async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
        stub()
    }
    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        self.sent.lock().unwrap().push(sql.to_string());
        let blocked = self.block.lock().unwrap().is_some_and(|p| sql.starts_with(p));
        if blocked {
            self.cancel.notified().await;
            return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
        }
        let table = |columns: &[&str], rows: Vec<Vec<CellValue>>| StatementOutcome {
            result: Some(ResultSet {
                columns: columns
                    .iter()
                    .map(|c| ColumnMeta {
                        name: c.to_string(),
                        type_name: String::new(),
                    })
                    .collect(),
                rows,
                truncated: false,
            }),
            rows_affected: None,
            elapsed_ms: 0,
            ..Default::default()
        };
        if sql == "SELECT CONNECTION_ID()" {
            return Ok(table(&["id"], vec![vec![CellValue::Int(OWN as i64)]]));
        }
        if sql == "SHOW FULL PROCESSLIST" {
            let rows = self.rows.lock().unwrap().clone();
            let rows = std::iter::once((OWN, "me", "Query", Some("SHOW FULL PROCESSLIST")))
                .chain(rows)
                .map(|(id, user, command, info)| {
                    vec![
                        CellValue::Int(id as i64),
                        text(user),
                        text(command),
                        info.map_or(CellValue::Null, text),
                    ]
                })
                .collect();
            return Ok(table(&["Id", "User", "Command", "Info"], rows));
        }
        if let Some(id) = sql
            .strip_prefix("KILL QUERY ")
            .or_else(|| sql.strip_prefix("KILL CONNECTION "))
        {
            let id: u64 = id.parse().unwrap();
            if self.gone.contains(&id) {
                return Err(AppError::new(ErrorKind::NotFound, format!("Unknown thread id: {id}"))
                    .with_code(1094));
            }
            return Ok(StatementOutcome {
                result: None,
                rows_affected: Some(0),
                elapsed_ms: 0,
                ..Default::default()
            });
        }
        panic!("unexpected statement: {sql}")
    }
    async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        stub()
    }
}

/// Three sessions of the fake server: two clients and the event scheduler.
fn three() -> Vec<Row> {
    vec![
        (10, "app", "Query", Some("SELECT secret_value FROM t")),
        (11, "app", "Sleep", None),
        (12, "event_scheduler", "Daemon", None),
    ]
}

fn t(id: u64) -> KillTarget {
    KillTarget { id, started: None }
}

/// A SQLite workspace (its saved connection `env`-tagged) and a fake MySQL session
/// registered in it as a SQL session.
async fn proc_session(fx: &Fx, env: EnvTag, session: ProcSession) -> (String, String, Arc<ProcSession>) {
    let mut c = sqlite_cfg(fx);
    c.env_tag = env;
    let saved = fx.mgr.save_connection(c, None, None).await.unwrap();
    let ws = fx
        .mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap();
    let session = Arc::new(session);
    let sid = fx
        .mgr
        .register_sql_session(&ws.workspace_id, session.clone())
        .await
        .unwrap();
    (saved.id, sid, session)
}

/// History is written off the call's path: poll until `n` entries are there.
async fn wait_history(fx: &Fx, conn: &str, n: usize) -> Vec<HistoryEntry> {
    let deadline = Instant::now() + WAIT;
    loop {
        let list = fx.mgr.history_list(conn, None, 100).await.unwrap();
        if list.len() >= n || Instant::now() > deadline {
            return list;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn sqls(statements: &[KillStatement]) -> Vec<String> {
    statements.iter().map(|s| s.sql.clone()).collect()
}

#[tokio::test]
async fn processes_on_sqlite_are_not_supported() {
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
    let e = fx.mgr.processes_list(&sid).await.unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_PROCESSES));
    for action in [KillAction::Query, KillAction::Connection] {
        let e = fx
            .mgr
            .processes_kill_sql(&sid, &[t(5)], action)
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_PROCESSES));
        for confirmed in [false, true] {
            let e = fx
                .mgr
                .processes_kill(&sid, &[t(5)], action, confirmed, Some(&[]))
                .await
                .unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_PROCESSES));
        }
    }
    // The refusals released the session, and wrote nothing.
    fx.mgr
        .execute_batch(&sid, sql(&["SELECT 1"]), false, |_| {})
        .await
        .unwrap();
    let history = wait_history(&fx, &saved.id, 1).await;
    assert_eq!(history.len(), 1, "{history:?}");
    assert_eq!(history[0].sql, "SELECT 1");
}

#[tokio::test]
async fn empty_kill_is_refused() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    fx.mgr.processes_list(&sid).await.unwrap();
    let e = fx
        .mgr
        .processes_kill_sql(&sid, &[], KillAction::Query)
        .await
        .unwrap_err();
    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_TARGETS));
    for confirmed in [false, true] {
        let e = fx
            .mgr
            .processes_kill(&sid, &[], KillAction::Query, confirmed, Some(&[]))
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_TARGETS));
    }
    assert!(session.kills().is_empty());
}

#[tokio::test]
async fn unknown_session_is_not_found() {
    let fx = fixture();
    assert_eq!(
        fx.mgr.processes_list("nope").await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        fx.mgr
            .processes_kill_sql("nope", &[t(5)], KillAction::Query)
            .await
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        fx.mgr
            .processes_kill("nope", &[t(5)], KillAction::Query, true, Some(&[]))
            .await
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
}

/// The statements of a confirmation come with their target's id and its background flag,
/// from the list this session read, and are asked for outside the batch control: while a
/// list read is in flight (an automatic refresh), the preview answers; a kill waits for
/// nothing and is refused.
#[tokio::test]
async fn kill_sql_answers_outside_the_batch_with_ids_and_background() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    fx.mgr.processes_list(&sid).await.unwrap();

    session.block(Some("SHOW FULL PROCESSLIST"));
    let (mgr, s) = (fx.mgr.clone(), sid.clone());
    let read = tokio::spawn(async move { mgr.processes_list(&s).await });
    tokio::time::timeout(WAIT, async {
        while session.sent().iter().filter(|s| s.starts_with("SHOW")).count() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the read did not start");

    let got = fx
        .mgr
        .processes_kill_sql(&sid, &[t(12), t(10), t(12)], KillAction::Connection)
        .await
        .unwrap();
    assert_eq!(
        got,
        vec![
            KillStatement {
                id: 12,
                sql: "KILL CONNECTION 12".into(),
                background: true,
            },
            KillStatement {
                id: 10,
                sql: "KILL CONNECTION 10".into(),
                background: false,
            },
        ]
    );
    // The kill itself runs as the session's batch: refused while the read runs.
    let e = fx
        .mgr
        .processes_kill(&sid, &[t(10)], KillAction::Query, true, Some(&sql(&["KILL QUERY 10"])))
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, "a query is already running")
    );
    // A process the last list did not show cannot be previewed.
    let e = fx
        .mgr
        .processes_kill_sql(&sid, &[t(10), t(99)], KillAction::Query)
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, KILL_TARGET_NOT_LISTED)
    );
    // Nor its own session (never in its list), nor too many processes.
    let e = fx
        .mgr
        .processes_kill_sql(&sid, &[t(OWN)], KillAction::Query)
        .await
        .unwrap_err();
    assert_eq!(e.message, KILL_TARGET_NOT_LISTED);
    let many: Vec<KillTarget> = (1..=MAX_KILL_TARGETS as u64 + 1).map(t).collect();
    let e = fx
        .mgr
        .processes_kill_sql(&sid, &many, KillAction::Query)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);

    fx.mgr.cancel(&sid).await.unwrap();
    let e = tokio::time::timeout(WAIT, read)
        .await
        .expect("read did not stop")
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(session.kills().is_empty(), "{:?}", session.sent());
}

#[tokio::test]
async fn list_read_has_a_time_limit_and_the_session_survives() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    session.block(Some("SHOW FULL PROCESSLIST"));
    let e = tokio::time::timeout(
        WAIT,
        fx.mgr
            .processes_list_within(&sid, Duration::from_millis(50)),
    )
    .await
    .expect("the time limit did not stop the read")
    .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Query, PROCESS_LIST_TIMED_OUT)
    );
    let sent = session.cancels.load(Ordering::SeqCst);
    assert!(sent >= 1);
    // The cancel loop ended with the call: nothing of it is left to hit the next one.
    assert_eq!(
        fx.mgr.sql_entry(&sid).unwrap().resend_loops.load(Ordering::SeqCst),
        0
    );
    session.block(None);
    let list = fx.mgr.processes_list(&sid).await.unwrap();
    assert_eq!(session.cancels.load(Ordering::SeqCst), sent);
    assert_eq!(
        list.processes.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![10, 11, 12]
    );
    assert!(list.processes.iter().all(|p| p.started.is_none()));
    assert_eq!(
        list.processes.iter().map(|p| p.running).collect::<Vec<_>>(),
        vec![true, false, true]
    );
}

/// Safe mode: on a prod connection an unconfirmed kill is refused before anything is
/// sent; a confirmed one must carry exactly the statements the user confirmed.
#[tokio::test]
async fn kill_on_prod_needs_confirmation_of_exactly_its_targets() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Prod, ProcSession::new(three())).await;
    fx.mgr.processes_list(&sid).await.unwrap();
    let targets = [t(10), t(11)];
    let shown = sqls(
        &fx.mgr
            .processes_kill_sql(&sid, &targets, KillAction::Connection)
            .await
            .unwrap(),
    );
    assert_eq!(shown, sql(&["KILL CONNECTION 10", "KILL CONNECTION 11"]));

    let e = fx
        .mgr
        .processes_kill(&sid, &targets, KillAction::Connection, false, None)
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::ConfirmationRequired, "0,1")
    );
    // Confirmed, but without saying what: refused.
    let e = fx
        .mgr
        .processes_kill(&sid, &targets, KillAction::Connection, true, None)
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, KILL_APPROVAL_MISSING)
    );
    // Confirmed for other targets, another action, another order, one more or one less.
    for (targets, action) in [
        (vec![t(10), t(12)], KillAction::Connection),
        (vec![t(10), t(11)], KillAction::Query),
        (vec![t(11), t(10)], KillAction::Connection),
        (vec![t(10), t(11), t(12)], KillAction::Connection),
        (vec![t(10)], KillAction::Connection),
    ] {
        for confirmed in [true, false] {
            let e = fx
                .mgr
                .processes_kill(&sid, &targets, action, confirmed, Some(&shown))
                .await
                .unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, KILL_NOT_CONFIRMED),
                "{targets:?} {action:?}"
            );
        }
    }
    assert!(session.kills().is_empty(), "{:?}", session.sent());

    // What was confirmed runs; a target given twice counts once, as in the preview.
    let out = fx
        .mgr
        .processes_kill(
            &sid,
            &[t(10), t(11), t(10)],
            KillAction::Connection,
            true,
            Some(&shown),
        )
        .await
        .unwrap();
    assert_eq!(
        out.iter().map(|o| (o.id, o.kind)).collect::<Vec<_>>(),
        vec![(10, KillOutcomeKind::Killed), (11, KillOutcomeKind::Killed)]
    );
    assert_eq!(session.kills(), shown);
}

/// Safe mode off: no confirmation is needed, but statements given are still compared.
#[tokio::test]
async fn kill_without_safe_mode_runs_unconfirmed() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    fx.mgr.processes_list(&sid).await.unwrap();
    let out = fx
        .mgr
        .processes_kill(&sid, &[t(10)], KillAction::Query, false, None)
        .await
        .unwrap();
    assert_eq!(out[0].kind, KillOutcomeKind::Killed);
    let e = fx
        .mgr
        .processes_kill(
            &sid,
            &[t(11)],
            KillAction::Query,
            false,
            Some(&sql(&["KILL QUERY 10"])),
        )
        .await
        .unwrap_err();
    assert_eq!(e.message, KILL_NOT_CONFIRMED);
    assert_eq!(session.kills(), sql(&["KILL QUERY 10"]));
}

/// A session kills only what its own last list showed: never an id read on another
/// session (before a reconnect, for instance), never one that has left the list since.
#[tokio::test]
async fn kill_targets_only_what_this_session_listed() {
    let fx = fixture();
    let (_, sid, session) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    // Nothing listed yet on this session: nothing is sent.
    let out = fx
        .mgr
        .processes_kill(&sid, &[t(10)], KillAction::Query, true, Some(&sql(&["KILL QUERY 10"])))
        .await
        .unwrap();
    assert_eq!(
        out,
        vec![KillOutcome {
            id: 10,
            sql: "KILL QUERY 10".into(),
            kind: KillOutcomeKind::NotSent,
            error: Some(NOT_LISTED.into()),
        }]
    );
    fx.mgr.processes_list(&sid).await.unwrap();
    // 11 ends; the next list no longer shows it.
    session.rows.lock().unwrap().retain(|r| r.0 != 11);
    fx.mgr.processes_list(&sid).await.unwrap();
    let approved = sql(&["KILL QUERY 10", "KILL QUERY 11"]);
    let out = fx
        .mgr
        .processes_kill(&sid, &[t(10), t(11)], KillAction::Query, true, Some(&approved))
        .await
        .unwrap();
    assert_eq!(
        out.iter()
            .map(|o| (o.id, o.kind, o.error.clone()))
            .collect::<Vec<_>>(),
        vec![
            (10, KillOutcomeKind::Killed, None),
            (11, KillOutcomeKind::NotSent, Some(NOT_LISTED.into())),
        ]
    );
    assert_eq!(session.kills(), sql(&["KILL QUERY 10"]));
}

/// One history entry per statement sent, from every outcome that left (killed, unknown
/// process, lost in flight), none for one never sent; the kill statement only, never the
/// other session's text.
#[tokio::test]
async fn kill_statements_go_to_history() {
    let fx = fixture();
    let mut fake = ProcSession::new(three());
    fake.gone = vec![11];
    let (conn, sid, session) = proc_session(&fx, EnvTag::Local, fake).await;
    fx.mgr.processes_list(&sid).await.unwrap();
    session.rows.lock().unwrap().push((13, "app", "Query", Some("SELECT 2")));
    // 99 was never listed, OWN is the session itself.
    let targets = [t(10), t(11), t(99), t(OWN)];
    let approved = sql(&["KILL QUERY 10", "KILL QUERY 11", "KILL QUERY 99", "KILL QUERY 1"]);
    let out = fx
        .mgr
        .processes_kill(&sid, &targets, KillAction::Query, true, Some(&approved))
        .await
        .unwrap();
    assert_eq!(
        out.iter().map(|o| o.kind).collect::<Vec<_>>(),
        vec![
            KillOutcomeKind::Killed,
            KillOutcomeKind::NotFound,
            KillOutcomeKind::NotSent,
            KillOutcomeKind::NotSent,
        ]
    );
    let mut history = wait_history(&fx, &conn, 2).await;
    history.sort_by(|a, b| a.sql.cmp(&b.sql));
    assert_eq!(
        history
            .iter()
            .map(|h| (h.sql.as_str(), h.error.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("KILL QUERY 10", None),
            ("KILL QUERY 11", Some(NO_SUCH_PROCESS)),
        ]
    );
    // Neither the list reads nor another session's statement.
    assert!(history.iter().all(|h| !h.sql.contains("secret_value")
        && !h.sql.contains("PROCESSLIST")
        && h.error.as_deref().is_none_or(|e| !e.contains("secret_value"))));

    // A kill in flight when the session is cancelled may have reached the server: it is
    // recorded; the ones after it were not sent and are not.
    fx.mgr.processes_list(&sid).await.unwrap();
    session.block(Some("KILL CONNECTION 13"));
    let (mgr, s) = (fx.mgr.clone(), sid.clone());
    let approved = sql(&["KILL CONNECTION 13", "KILL CONNECTION 10"]);
    let run = tokio::spawn(async move {
        mgr.processes_kill(&s, &[t(13), t(10)], KillAction::Connection, true, Some(&approved))
            .await
    });
    tokio::time::timeout(WAIT, async {
        while !session.sent().iter().any(|s| s == "KILL CONNECTION 13") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the kill did not start");
    fx.mgr.cancel(&sid).await.unwrap();
    let out = tokio::time::timeout(WAIT, run)
        .await
        .expect("the kill did not stop")
        .unwrap()
        .unwrap();
    assert_eq!(
        out.iter().map(|o| (o.id, o.kind)).collect::<Vec<_>>(),
        vec![(13, KillOutcomeKind::Lost), (10, KillOutcomeKind::NotSent)]
    );
    assert!(!session.sent().iter().any(|s| s == "KILL CONNECTION 10"));
    let history = wait_history(&fx, &conn, 3).await;
    assert_eq!(history.len(), 3, "{history:?}");
    assert!(history.iter().any(|h| h.sql == "KILL CONNECTION 13"));
    assert!(!history.iter().any(|h| h.sql == "KILL CONNECTION 10"));
}

/// A reconnect drops the dialog's session: its id is unknown afterwards, and a new
/// session of the workspace does not kill what the old one listed.
#[tokio::test]
async fn a_reconnect_drops_the_session_and_its_targets() {
    let fx = fixture();
    let (_, sid, old) = proc_session(&fx, EnvTag::Local, ProcSession::new(three())).await;
    fx.mgr.processes_list(&sid).await.unwrap();
    let ws = fx.mgr.sql_entry(&sid).unwrap().workspace_id.clone();
    fx.mgr.reconnect_workspace(&ws).await.unwrap();
    assert_eq!(
        fx.mgr.processes_list(&sid).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        fx.mgr
            .processes_kill_sql(&sid, &[t(10)], KillAction::Query)
            .await
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    let approved = sql(&["KILL QUERY 10"]);
    assert_eq!(
        fx.mgr
            .processes_kill(&sid, &[t(10)], KillAction::Query, true, Some(&approved))
            .await
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    // Nothing reopened the session behind the dialog's back.
    assert!(fx.mgr.sql_entry(&sid).is_err());
    let fresh = Arc::new(ProcSession::new(three()));
    let new_sid = fx
        .mgr
        .register_sql_session(&ws, fresh.clone())
        .await
        .unwrap();
    let e = fx
        .mgr
        .processes_kill_sql(&new_sid, &[t(10)], KillAction::Query)
        .await
        .unwrap_err();
    assert_eq!(e.message, KILL_TARGET_NOT_LISTED);
    let out = fx
        .mgr
        .processes_kill(&new_sid, &[t(10)], KillAction::Query, true, Some(&approved))
        .await
        .unwrap();
    assert_eq!(out[0].kind, KillOutcomeKind::NotSent);
    assert!(old.kills().is_empty() && fresh.kills().is_empty());
}
