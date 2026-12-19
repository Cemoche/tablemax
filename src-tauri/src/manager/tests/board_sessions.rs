//! Board sessions and `board_query` (`manager/board_sessions.rs`): on the fixture's SQLite
//! workspaces, and on scripted sessions that stand in for PostgreSQL, MySQL and MariaDB
//! (their own databases are in `tests/manager_boards.rs`).

use super::*;
use crate::boards::{
    BOARD_SESSION_ONLY, MAX_WIDGET_ROWS, NOT_A_BOARD_SESSION, NOT_A_READ, WIDGET_TIMED_OUT,
};
use crate::driver::ColumnMeta;
use crate::driver::readonly::NO_EXECUTABLE_COMMENTS;
use crate::manager::board_sessions::MAX_ERROR_CHARS;
use crate::value::TEXT_PREVIEW_CHARS;

/// What a scripted session answers to the widget query (every other text: no rows).
type Answer = Box<dyn Fn() -> AppResult<StatementOutcome> + Send + Sync>;

/// A session of `dialect` that records what it is sent. The text `query` gets `answer`,
/// after an hour when `hang` (it ignores its cancel), or once a cancel arrived when
/// `until_cancel`; everything else (the read-only settings, `BEGIN`, `ROLLBACK`) gets no
/// rows, `ROLLBACK` after `rollback_takes`.
struct Scripted {
    dialect: Dialect,
    version: &'static str,
    query: &'static str,
    answer: Answer,
    hang: bool,
    until_cancel: bool,
    rollback_takes: Duration,
    log: Mutex<Vec<String>>,
    cancels: Arc<AtomicUsize>,
    /// Cancels that arrived while a `ROLLBACK` ran.
    cancels_on_rollback: AtomicUsize,
}

impl Scripted {
    fn new(
        engine: (Dialect, &'static str),
        query: &'static str,
        answer: impl Fn() -> AppResult<StatementOutcome> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dialect: engine.0,
            version: engine.1,
            query,
            answer: Box::new(answer),
            hang: false,
            until_cancel: false,
            rollback_takes: Duration::ZERO,
            log: Mutex::new(Vec::new()),
            cancels: Arc::default(),
            cancels_on_rollback: AtomicUsize::new(0),
        }
    }

    fn hanging(mut self) -> Self {
        self.hang = true;
        self
    }

    /// The query answers once a cancel reached the session; each `ROLLBACK` takes `takes`.
    fn cancellable(mut self, takes: Duration) -> Self {
        self.until_cancel = true;
        self.rollback_takes = takes;
        self
    }

    fn sent(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

const PG: (Dialect, &str) = (Dialect::Postgres, "PostgreSQL 17.2");
const MYSQL: (Dialect, &str) = (Dialect::MySql, "8.4.3");
const MARIADB: (Dialect, &str) = (Dialect::MySql, "11.4.4-MariaDB-ubu2404");

fn no_rows() -> StatementOutcome {
    StatementOutcome {
        result: None,
        rows_affected: Some(0),
        elapsed_ms: 1,
        ..Default::default()
    }
}

fn one_cell(cell: CellValue) -> StatementOutcome {
    StatementOutcome {
        result: Some(ResultSet {
            columns: vec![ColumnMeta {
                name: "v".into(),
                type_name: "text".into(),
            }],
            rows: vec![vec![cell]],
            truncated: false,
        }),
        rows_affected: None,
        elapsed_ms: 1,
        ..Default::default()
    }
}

#[async_trait]
impl SessionBase for Scripted {
    fn server_version(&self) -> String {
        self.version.into()
    }
    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        Ok(vec![])
    }
    async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
        Ok(vec![])
    }
    async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
        Ok(RowCount::Exact(0))
    }
    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(CountingCanceller(self.cancels.clone(), Duration::ZERO))
    }
    async fn close(&self) -> AppResult<()> {
        self.log.lock().unwrap().push("<close>".into());
        Ok(())
    }
    async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
        Ok(Catalog {
            schema: None,
            tables: vec![],
        })
    }
    async fn list_databases(&self) -> AppResult<Vec<String>> {
        Ok(vec![])
    }
}

#[async_trait]
impl Session for Scripted {
    fn dialect(&self) -> Dialect {
        self.dialect
    }
    async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }
    async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }
    async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }
    async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }
    async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }
    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        self.log.lock().unwrap().push(sql.to_string());
        if sql == "ROLLBACK" && !self.rollback_takes.is_zero() {
            let before = self.cancels.load(Ordering::SeqCst);
            tokio::time::sleep(self.rollback_takes).await;
            let during = self.cancels.load(Ordering::SeqCst) - before;
            self.cancels_on_rollback.fetch_add(during, Ordering::SeqCst);
        }
        if sql != self.query {
            return Ok(no_rows());
        }
        if self.hang {
            tokio::time::sleep(HOUR).await;
        }
        while self.until_cancel && self.cancels.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        (self.answer)()
    }
    async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        Ok(vec![])
    }
}

/// A new stub PostgreSQL workspace (safe mode off) holding `session` as a board session;
/// returns the workspace and session ids.
async fn scripted_board(fx: &Fx, session: Arc<Scripted>) -> (String, String) {
    let ws = format!("w-board-{}", uuid::Uuid::new_v4());
    let browse: Arc<dyn Session> = Arc::new(StubbornSession::new(
        Duration::ZERO,
        Duration::ZERO,
        Arc::default(),
    ));
    insert_stub_workspace(&fx.mgr, &ws, browse);
    let sid = fx
        .mgr
        .register_board(&ws, session, None, false)
        .await
        .unwrap();
    (ws, sid)
}

/// A board session on the fixture's SQLite workspace.
async fn sqlite_board(fx: &Fx) -> (WorkspaceInfo, String) {
    let ws = sqlite_ws(fx).await;
    let sid = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    (ws, sid)
}

fn first_int(out: &StatementOutcome) -> i64 {
    match out.result.as_ref().expect("a result set").rows[0][0] {
        CellValue::Int(n) => n,
        ref other => panic!("not an integer: {other:?}"),
    }
}

async fn count_items(fx: &Fx, sid: &str) -> i64 {
    first_int(
        &fx.mgr
            .board_query(sid, "SELECT count(*) FROM items", false)
            .await
            .unwrap(),
    )
}

fn invalid(r: AppResult<StatementOutcome>) -> String {
    let e = r.expect_err("must be refused");
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    e.message
}

/// Waits until a board query holds the session.
async fn running(fx: &Fx, sid: &str) {
    let entry = fx.mgr.any_entry(sid).unwrap();
    tokio::time::timeout(WAIT, async {
        while !entry
            .current()
            .as_ref()
            .is_some_and(|c| c.in_statement.load(Ordering::SeqCst))
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the query never started");
}

/// `board_query` in a task. `confirmed`: no safe mode read (a blocking store read would
/// let virtual time run ahead in `start_paused` tests).
fn spawn_query(
    fx: &Fx,
    sid: &str,
    sql: &'static str,
    confirmed: bool,
) -> tokio::task::JoinHandle<AppResult<StatementOutcome>> {
    let (mgr, sid) = (fx.mgr.clone(), sid.to_string());
    tokio::spawn(async move { mgr.board_query(&sid, sql, confirmed).await })
}

#[tokio::test]
async fn board_query_refuses_writes_before_sending() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    for sql in [
        "INSERT INTO items(name) VALUES ('x')",
        "WITH n AS (SELECT 1) DELETE FROM items",
        "UPDATE items SET name = 'z'",
        "PRAGMA query_only = OFF",
        "ATTACH DATABASE ':memory:' AS m",
        "",
    ] {
        let message = invalid(fx.mgr.board_query(&sid, sql, true).await);
        let expected = if sql.is_empty() {
            "the query is empty"
        } else {
            NOT_A_READ
        };
        assert_eq!(message, expected, "{sql}");
    }
    assert_eq!(count_items(&fx, &sid).await, 2);
}

#[tokio::test]
async fn board_query_refuses_multi_statements() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    for sql in [
        "SELECT 1; DELETE FROM items",
        "SELECT 1; SELECT 2",
        "SELECT 1; PRAGMA locking_mode = EXCLUSIVE",
    ] {
        assert_eq!(
            invalid(fx.mgr.board_query(&sid, sql, false).await),
            NOT_A_READ
        );
    }
    assert_eq!(count_items(&fx, &sid).await, 2);
}

/// #422's review (issue #253): calls a read-only transaction does not stop are refused at
/// run time too, with the list safe mode uses; so are the hints that lift the time limit.
/// Nothing reaches the session.
#[tokio::test]
async fn board_query_refuses_side_effects_before_sending() {
    let fx = fixture();
    for (engine, sql, why) in [
        (
            PG,
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity",
            NOT_A_READ,
        ),
        (PG, "SELECT nextval('orders_id_seq')", NOT_A_READ),
        (MYSQL, "SELECT GET_LOCK('board', 10)", NOT_A_READ),
        (PG, "SELECT pg_advisory_lock(42)", NOT_A_READ),
        (
            PG,
            "SELECT pg_logical_emit_message(false, 'p', 'x')",
            NOT_A_READ,
        ),
        (PG, "SELECT pg_reload_conf()", NOT_A_READ),
        (PG, "SELECT pg_stat_reset()", NOT_A_READ),
        (MARIADB, "SELECT RELEASE_ALL_LOCKS()", NOT_A_READ),
        (
            MYSQL,
            "SELECT /*+ SET_VAR(max_execution_time = 0) */ count(*) FROM t",
            NO_EXECUTABLE_COMMENTS,
        ),
        (MARIADB, "SELECT 1 /*M!50000 , 2 */", NO_EXECUTABLE_COMMENTS),
    ] {
        let session = Arc::new(Scripted::new(engine, "SELECT 1", || Ok(no_rows())));
        let (_ws, sid) = scripted_board(&fx, session.clone()).await;
        assert_eq!(
            invalid(fx.mgr.board_query(&sid, sql, true).await),
            why,
            "{sql}"
        );
        assert!(session.sent().is_empty(), "{sql}: {:?}", session.sent());
    }
}

#[tokio::test]
async fn board_session_refuses_batches() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    let c = Collector::new();
    let e = fx
        .mgr
        .execute_batch(&sid, sql(&["SELECT 1"]), true, c.sink())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(e.message, BOARD_SESSION_ONLY);
    assert!(c.all().is_empty(), "no event: {:?}", c.all());
    // Nor any other read of a SQL session (the ER diagram's catalog read).
    let e = fx.mgr.schema_graph(&sid, None).await.unwrap_err();
    assert_eq!(e.message, BOARD_SESSION_ONLY);
    // The session still runs widgets.
    assert_eq!(count_items(&fx, &sid).await, 2);
}

#[tokio::test]
async fn query_session_refuses_board_query() {
    let fx = fixture();
    let ws = sqlite_ws(&fx).await;
    let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    assert_eq!(e.message, NOT_A_BOARD_SESSION);
    let e = fx
        .mgr
        .board_query("no-such-session", "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

async fn sqlite_ws_with(fx: &Fx, f: impl FnOnce(&mut ConnectionConfig)) -> WorkspaceInfo {
    let mut c = sqlite_cfg(fx);
    f(&mut c);
    let saved = fx.mgr.save_connection(c, None, None).await.unwrap();
    fx.mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
}

fn confirmation_required(r: AppResult<StatementOutcome>) {
    let e = r.expect_err("must ask for a confirmation");
    assert_eq!(e.kind, ErrorKind::ConfirmationRequired, "{}", e.message);
    assert_eq!(e.message, "0");
}

#[tokio::test]
async fn confirm_all_needs_confirmation_for_widgets() {
    let fx = fixture();
    let ws = sqlite_ws_with(&fx, |c| c.safe_mode = Some(SafeMode::ConfirmAll)).await;
    let sid = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    confirmation_required(
        fx.mgr
            .board_query(&sid, "SELECT count(*) FROM items", false)
            .await,
    );
    let out = fx
        .mgr
        .board_query(&sid, "SELECT count(*) FROM items", true)
        .await
        .unwrap();
    assert_eq!(first_int(&out), 2);
    // The refusal of a write comes first: a confirmation never lets one through.
    assert_eq!(
        invalid(fx.mgr.board_query(&sid, "DELETE FROM items", true).await),
        NOT_A_READ
    );
}

/// Spec M5: a confirmation is for the exact text the user saw. The backend keeps none: the
/// flag of a call covers the text of that call only, so a text edited since (or the same
/// text sent again without the flag) is asked for again.
#[tokio::test]
async fn a_confirmation_covers_only_the_text_it_came_with() {
    let fx = fixture();
    let ws = sqlite_ws_with(&fx, |c| c.safe_mode = Some(SafeMode::ConfirmAll)).await;
    let sid = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    let before = "SELECT count(*) FROM items";
    let edited = "SELECT count(*) FROM items WHERE name = 'a'";
    assert_eq!(
        first_int(&fx.mgr.board_query(&sid, before, true).await.unwrap()),
        2
    );
    confirmation_required(fx.mgr.board_query(&sid, edited, false).await);
    confirmation_required(fx.mgr.board_query(&sid, before, false).await);
    assert_eq!(
        first_int(&fx.mgr.board_query(&sid, edited, true).await.unwrap()),
        1
    );
}

/// The mode is read at every query (stricter of saved and opened): a connection switched
/// to "confirm every query" while its board runs stops it at the next query.
#[tokio::test]
async fn a_tightened_mode_applies_to_the_next_widget_query() {
    let fx = fixture();
    let ws = sqlite_ws(&fx).await;
    let sid = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    assert_eq!(count_items(&fx, &sid).await, 2);
    let mut saved = fx
        .mgr
        .list_connections()
        .await
        .unwrap()
        .into_iter()
        .find(|c| c.id == ws.connection_id)
        .unwrap();
    saved.safe_mode = Some(SafeMode::ConfirmAll);
    fx.mgr.save_connection(saved, None, None).await.unwrap();
    confirmation_required(
        fx.mgr
            .board_query(&sid, "SELECT count(*) FROM items", false)
            .await,
    );
}

#[tokio::test]
async fn confirm_writes_runs_widgets_without_asking() {
    let fx = fixture();
    // A prod connection in the default mode confirms writes only.
    let ws = sqlite_ws_with(&fx, |c| c.env_tag = EnvTag::Prod).await;
    let sid = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    assert_eq!(count_items(&fx, &sid).await, 2);
}

#[tokio::test]
async fn widget_queries_stay_out_of_history() {
    let fx = fixture();
    let (ws, sid) = sqlite_board(&fx).await;
    assert_eq!(count_items(&fx, &sid).await, 2);
    let _ = fx
        .mgr
        .board_query(&sid, "SELECT nope FROM items", false)
        .await;
    let _ = fx.mgr.board_query(&sid, "DELETE FROM items", false).await;
    let history = fx
        .mgr
        .history_list(&ws.connection_id, None, 100)
        .await
        .unwrap();
    assert!(history.is_empty(), "{history:?}");
}

/// One query at a time on a board session: a second one is refused at once (`Query`,
/// which the board retries, never `Invalid`, which would stop the widget), the first one
/// is untouched. PostgreSQL, where two calls once interleaved on the wire, is in
/// `tests/manager_boards.rs`.
#[tokio::test]
async fn concurrent_board_query_is_refused() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    let first = spawn_query(&fx, &sid, INFINITE_CTE, false);
    running(&fx, &sid).await;
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Query);
    assert_eq!(e.message, BOARD_QUERY_RUNNING);
    assert!(!first.is_finished());
    fx.mgr.cancel(&sid).await.unwrap();
    let e = first.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert_eq!(count_items(&fx, &sid).await, 2);
}

/// `sql_cancel` stops a widget query (`Cancelled`, asked for); cancel and close of an
/// idle board session are fine; on a closed or unknown one they answer `NotFound`, which
/// the board's runner ignores.
#[tokio::test]
async fn cancel_stops_a_widget_query() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    let q = spawn_query(&fx, &sid, INFINITE_CTE, false);
    running(&fx, &sid).await;
    fx.mgr.cancel(&sid).await.unwrap();
    let e = q.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    let out = fx.mgr.board_query(&sid, "SELECT 1", false).await.unwrap();
    assert_eq!(first_int(&out), 1);

    fx.mgr.cancel(&sid).await.unwrap();
    fx.mgr.close_sql_session(&sid).await.unwrap();
    assert_eq!(
        fx.mgr.cancel(&sid).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        fx.mgr.close_sql_session(&sid).await.unwrap_err().kind,
        ErrorKind::NotFound
    );
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

/// The manager stops re-sending a widget's cancel once its query returned: a re-send
/// would only reach the `ROLLBACK` that follows it and refuse it (#688). Here the
/// `ROLLBACK` lasts several re-send intervals; no cancel may arrive during it.
#[tokio::test]
async fn cancels_stop_once_the_widget_query_returned() {
    let fx = fixture();
    let q = "SELECT v FROM t";
    let session = Arc::new(
        Scripted::new(PG, q, || Err(AppError::new(ErrorKind::Cancelled, "57014")))
            .cancellable(CANCEL_RESEND_INTERVAL * 4),
    );
    let (_ws, sid) = scripted_board(&fx, session.clone()).await;
    let query = spawn_query(&fx, &sid, q, true);
    running(&fx, &sid).await;
    fx.mgr.cancel(&sid).await.unwrap();
    let e = query.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{}", e.message);
    assert_eq!(session.cancels_on_rollback.load(Ordering::SeqCst), 0);
    assert_eq!(session.sent().last().map(String::as_str), Some("ROLLBACK"));
}

/// SQLite has no server-side limit: the manager's backstop cancels, and the board hears a
/// time limit, not a cancel it never asked for.
#[tokio::test]
async fn backstop_cancels_a_runaway_query() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("data.db");
    let c = rusqlite::Connection::open(&db_path).unwrap();
    c.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT);")
        .unwrap();
    drop(c);
    let secrets = Arc::new(MemorySecretStore::new());
    let mgr =
        Arc::new(manager(&dir, secrets.clone()).with_widget_timeout(Duration::from_millis(200)));
    let fx = Fx {
        _dir: dir,
        db_path,
        secrets,
        mgr,
    };
    let (_ws, sid) = sqlite_board(&fx).await;
    let started = std::time::Instant::now();
    let e = fx
        .mgr
        .board_query(&sid, INFINITE_CTE, false)
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(e.kind, ErrorKind::Query);
    assert_eq!(e.message, WIDGET_TIMED_OUT);
    let out = fx.mgr.board_query(&sid, "SELECT 1", false).await.unwrap();
    assert_eq!(first_int(&out), 1);
}

/// What the board does with an error depends on its kind: only `invalid` stops a widget.
#[tokio::test]
async fn server_errors_are_mapped_for_the_board() {
    let fx = fixture();
    let q = "SELECT v FROM t";
    let query = |m: &str| AppError::new(ErrorKind::Query, m);
    let cases: Vec<((Dialect, &'static str), AppError, ErrorKind, String)> = vec![
        // PostgreSQL's statement_timeout (57014) is a cancel nobody asked for.
        (
            PG,
            AppError::new(
                ErrorKind::Cancelled,
                "canceling statement due to statement timeout",
            )
            .with_sqlstate("57014"),
            ErrorKind::Query,
            WIDGET_TIMED_OUT.into(),
        ),
        (
            MYSQL,
            query("maximum statement execution time exceeded").with_code(3024),
            ErrorKind::Query,
            WIDGET_TIMED_OUT.into(),
        ),
        (
            MARIADB,
            query("max_statement_time exceeded").with_code(1969),
            ErrorKind::Query,
            WIDGET_TIMED_OUT.into(),
        ),
        // The database refused a write (a user function, `nextval` past the list).
        (
            PG,
            query("cannot execute nextval() in a read-only transaction").with_sqlstate("25006"),
            ErrorKind::Invalid,
            "cannot execute nextval() in a read-only transaction".into(),
        ),
        (
            MYSQL,
            query("Cannot execute statement in a READ ONLY transaction.").with_code(1792),
            ErrorKind::Invalid,
            "Cannot execute statement in a READ ONLY transaction.".into(),
        ),
        // The user's typo, a missing grant or table: retried slowly.
        (
            PG,
            query("syntax error at or near \"FORM\"").with_sqlstate("42601"),
            ErrorKind::Query,
            "syntax error at or near \"FORM\"".into(),
        ),
        (
            MYSQL,
            query("SELECT command denied to user").with_code(1142),
            ErrorKind::Query,
            "SELECT command denied to user".into(),
        ),
        // A lost link stays lost: the board opens a new session.
        (
            PG,
            AppError::new(ErrorKind::ConnectionLost, "connection closed"),
            ErrorKind::ConnectionLost,
            "connection closed".into(),
        ),
    ];
    for (engine, error, kind, message) in cases {
        let answer = error.clone();
        let session = Arc::new(Scripted::new(engine, q, move || Err(answer.clone())));
        let (_ws, sid) = scripted_board(&fx, session.clone()).await;
        let e = fx.mgr.board_query(&sid, q, false).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (kind, message.as_str()),
            "{error:?}"
        );
        // The ROLLBACK went out whatever the error (MySQL / MariaDB: whatever the
        // session's completion_type, #820).
        let rollback = if engine.0 == Dialect::MySql {
            crate::driver::readonly::MYSQL_ROLLBACK
        } else {
            "ROLLBACK"
        };
        assert_eq!(session.sent().last().map(String::as_str), Some(rollback));
    }
}

#[tokio::test]
async fn messages_are_bounded_and_cells_capped() {
    let fx = fixture();
    let q = "SELECT v FROM t";
    let long = Arc::new(Scripted::new(PG, q, || {
        Err(AppError::new(ErrorKind::Query, "x".repeat(50_000)))
    }));
    let (_ws, sid) = scripted_board(&fx, long).await;
    let e = fx.mgr.board_query(&sid, q, false).await.unwrap_err();
    assert_eq!(e.message.chars().count(), MAX_ERROR_CHARS + 1);

    let wide = Arc::new(Scripted::new(PG, q, || {
        Ok(one_cell(CellValue::Text(
            "y".repeat(TEXT_PREVIEW_CHARS * 2),
        )))
    }));
    let (_ws, sid) = scripted_board(&fx, wide).await;
    let out = fx.mgr.board_query(&sid, q, false).await.unwrap();
    match &out.result.unwrap().rows[0][0] {
        CellValue::LongText { preview, len } => {
            assert_eq!(preview.chars().count(), TEXT_PREVIEW_CHARS);
            assert_eq!(*len, (TEXT_PREVIEW_CHARS * 2) as u64);
        }
        other => panic!("not capped: {other:?}"),
    }
}

#[tokio::test]
async fn rows_are_capped_and_truncated_says_so() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    let rows = |n: usize| {
        format!(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {n}) \
             SELECT x FROM c"
        )
    };
    let over = fx.mgr.board_query(&sid, &rows(1500), false).await.unwrap();
    let set = over.result.unwrap();
    assert_eq!(set.rows.len(), MAX_WIDGET_ROWS);
    assert!(set.truncated);
    assert_eq!(over.rows_affected, None);
    let exact = fx
        .mgr
        .board_query(&sid, &rows(MAX_WIDGET_ROWS), false)
        .await
        .unwrap();
    let set = exact.result.unwrap();
    assert_eq!(set.rows.len(), MAX_WIDGET_ROWS);
    assert!(!set.truncated);
}

#[tokio::test]
async fn board_sessions_close_with_the_workspace() {
    let fx = fixture();
    let (ws, sid) = sqlite_board(&fx).await;
    fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let e = fx
        .mgr
        .open_board_session(&ws.workspace_id)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
}

/// A reconnect in place closes the board session; the query it cuts answers that the
/// session is gone (the board opens a new one), and a new one opens afterwards.
#[tokio::test]
async fn reconnect_closes_board_sessions() {
    let fx = fixture();
    let (ws, sid) = sqlite_board(&fx).await;
    let q = spawn_query(&fx, &sid, INFINITE_CTE, false);
    running(&fx, &sid).await;
    fx.mgr.reconnect_workspace(&ws.workspace_id).await.unwrap();
    let e = tokio::time::timeout(WAIT, q)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::ConnectionLost, "{}", e.message);
    assert_eq!(e.message, BOARD_SESSION_CLOSED);
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    let fresh = fx.mgr.open_board_session(&ws.workspace_id).await.unwrap();
    assert_eq!(count_items(&fx, &fresh).await, 2);
}

/// While a reconnect runs no board session opens, and one that is still registered runs
/// nothing.
#[tokio::test]
async fn board_sessions_wait_for_a_reconnect() {
    let fx = fixture();
    let (ws, sid) = sqlite_board(&fx).await;
    let id = ws.workspace_id.as_str();
    fx.mgr.state().workspaces.get_mut(id).unwrap().reconnecting = true;
    let e = fx.mgr.open_board_session(id).await.unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, RECONNECT_RUNNING)
    );
    let e = fx
        .mgr
        .board_query(&sid, "SELECT 1", false)
        .await
        .unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::ConnectionLost, BOARD_SESSION_CLOSED)
    );
    fx.mgr.state().workspaces.get_mut(id).unwrap().reconnecting = false;
    assert_eq!(count_items(&fx, &sid).await, 2);
}

/// A board query whose statement ignores its cancel still answers as soon as its session
/// is taken away (workspace closed, session closed, database switched), not at the
/// board's 60 s deadline. Virtual time.
#[tokio::test(start_paused = true)]
async fn a_closed_session_answers_at_once_even_if_its_query_hangs() {
    let q = "SELECT v FROM t";
    for how in ["workspace", "session", "database"] {
        let fx = fixture();
        let session = Arc::new(Scripted::new(PG, q, || Ok(no_rows())).hanging());
        let (ws, sid) = scripted_board(&fx, session.clone()).await;
        let query = spawn_query(&fx, &sid, q, true);
        running(&fx, &sid).await;
        let started = Instant::now();
        let closing = match how {
            "workspace" => {
                let mgr = fx.mgr.clone();
                Some(tokio::spawn(async move { mgr.close_workspace(&ws).await }))
            }
            "session" => {
                let (mgr, sid) = (fx.mgr.clone(), sid.clone());
                Some(tokio::spawn(
                    async move { mgr.close_sql_session(&sid).await },
                ))
            }
            _ => {
                // What `switch_database` does to the workspace before closing its boards.
                fx.mgr.state().workspaces.get_mut(&ws).unwrap().database = Some("other".into());
                None
            }
        };
        let e = tokio::time::timeout(Duration::from_secs(1), query)
            .await
            .unwrap_or_else(|_| panic!("{how}: no answer"))
            .unwrap()
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConnectionLost, BOARD_SESSION_CLOSED),
            "{how}"
        );
        assert!(started.elapsed() < Duration::from_secs(1), "{how}");
        // The query left running was sent a cancel.
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(session.cancels.load(Ordering::SeqCst) >= 1, "{how}");
        if let Some(closing) = closing {
            let _ = closing.await;
        }
    }
}

#[tokio::test]
async fn database_switch_takes_only_board_sessions() {
    let fx = fixture();
    let (ws, board) = sqlite_board(&fx).await;
    let id = ws.workspace_id.as_str();
    let tab = fx.mgr.open_sql_session(id).await.unwrap();
    let taken = crate::manager::board_sessions::take(&mut fx.mgr.state(), id);
    assert_eq!(taken.len(), 1);
    crate::manager::board_sessions::shut_down(taken).await;
    assert_eq!(
        fx.mgr
            .board_query(&board, "SELECT 1", false)
            .await
            .unwrap_err()
            .kind,
        ErrorKind::NotFound
    );
    let c = Collector::new();
    fx.mgr
        .execute_batch(&tab, sql(&["SELECT 1"]), false, c.sink())
        .await
        .unwrap();
    assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
}

#[tokio::test]
async fn board_sessions_are_bounded_per_workspace() {
    let fx = fixture();
    let ws = sqlite_ws(&fx).await;
    let id = ws.workspace_id.as_str();
    // Query sessions do not count.
    fx.mgr.open_sql_session(id).await.unwrap();
    let mut open = Vec::new();
    for _ in 0..MAX_BOARD_SESSIONS {
        open.push(fx.mgr.open_board_session(id).await.unwrap());
    }
    let e = fx.mgr.open_board_session(id).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid);
    fx.mgr.close_sql_session(&open[0]).await.unwrap();
    fx.mgr.open_board_session(id).await.unwrap();
}

/// The slot of a board session is taken before connecting: with every slot held by
/// sessions still being opened, a new open is refused before it reaches the server (the
/// stub workspace's server is never dialled: the refusal is the cap's, not a connection
/// error). Concurrent opens never get past the cap and leave no slot behind.
#[tokio::test]
async fn board_session_slots_are_taken_before_connecting() {
    use crate::manager::board_sessions::TOO_MANY_BOARD_SESSIONS;
    let fx = fixture();
    let browse: Arc<dyn Session> = Arc::new(StubbornSession::new(
        Duration::ZERO,
        Duration::ZERO,
        Arc::default(),
    ));
    insert_stub_workspace(&fx.mgr, "w-opening", browse);
    fx.mgr
        .state()
        .board_reservations
        .insert("w-opening".into(), MAX_BOARD_SESSIONS);
    let e = fx.mgr.open_board_session("w-opening").await.unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, TOO_MANY_BOARD_SESSIONS)
    );
    assert_eq!(
        fx.mgr.state().board_reservations.get("w-opening"),
        Some(&MAX_BOARD_SESSIONS)
    );

    let ws = sqlite_ws(&fx).await;
    let opens: Vec<_> = (0..MAX_BOARD_SESSIONS * 2)
        .map(|_| {
            let (mgr, id) = (fx.mgr.clone(), ws.workspace_id.clone());
            tokio::spawn(async move { mgr.open_board_session(&id).await })
        })
        .collect();
    let mut opened = 0;
    for open in opens {
        match open.await.unwrap() {
            Ok(_) => opened += 1,
            Err(e) => assert_eq!(e.message, TOO_MANY_BOARD_SESSIONS),
        }
    }
    assert_eq!(opened, MAX_BOARD_SESSIONS);
    assert!(
        !fx.mgr
            .state()
            .board_reservations
            .contains_key(&ws.workspace_id)
    );
}

/// SQLite board sessions open the file read-only: even with `query_only` lifted on the
/// connection itself (which `board_query` never sends), nothing can be written.
#[tokio::test]
async fn sqlite_board_session_is_opened_read_only() {
    let fx = fixture();
    let (_ws, sid) = sqlite_board(&fx).await;
    let session = fx.mgr.any_entry(&sid).unwrap().session.clone();
    session.execute("PRAGMA query_only = OFF").await.unwrap();
    let e = session
        .execute("INSERT INTO items(name) VALUES ('x')")
        .await
        .unwrap_err();
    assert!(e.code.is_some_and(|c| c & 0xff == 8), "{e:?}");
    assert_eq!(count_items(&fx, &sid).await, 2);
}

/// Engines without a read-only path or without SQL are refused before any connection.
#[tokio::test]
async fn board_session_needs_a_supported_engine() {
    let fx = fixture();
    let browse: Arc<dyn Session> = Arc::new(StubbornSession::new(
        Duration::ZERO,
        Duration::ZERO,
        Arc::default(),
    ));
    insert_stub_workspace(&fx.mgr, "w-kind", browse);
    for (kind, message) in [
        (DriverKind::SqlServer, crate::boards::NO_SQL_SERVER_BOARDS),
        (DriverKind::ClickHouse, crate::boards::NO_BOARDS_ON_ENGINE),
        (DriverKind::MongoDb, crate::boards::NO_SQL_BOARDS),
        (DriverKind::Redis, crate::boards::NO_SQL_BOARDS),
    ] {
        fx.mgr
            .state()
            .workspaces
            .get_mut("w-kind")
            .unwrap()
            .config
            .kind = kind;
        let e = fx.mgr.open_board_session("w-kind").await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, message),
            "{kind:?}"
        );
    }
    assert!(fx.mgr.state().sessions.is_empty());
}
