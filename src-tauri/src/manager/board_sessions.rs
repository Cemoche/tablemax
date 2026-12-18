//! Metrics board sessions and `board_query` (plan `2026-12-08-tablemax-metrics-boards-01.md`,
//! Task 4; spec decisions M3, M4, M5, M7, M11).
//!
//! A board session is a SQL session of its own (one per board tab, never the browse
//! connection nor a query tab's session), registered in `State::sessions` like the others
//! so that what looks a session up by id (the window guard, `cancel`, `close_sql_session`,
//! workspace close and reconnect) sees it. It is marked ([`BoardSession`]) and kept apart:
//! - `sql_entry` refuses it, so `execute_batch`, the catalog reads and any command added
//!   later never send anything else on it (its session default is read-only on MySQL /
//!   MariaDB, see `readonly::run`); `board_query` refuses every other session;
//! - SQLite opens the file read-only (`SQLITE_OPEN_READONLY`). PostgreSQL and MySQL /
//!   MariaDB have no read-only connect option a pooler accepts (PgBouncer refuses the
//!   startup `options` a `default_transaction_read_only` would need): `readonly::run` sets
//!   read-only around every query instead;
//! - [`MAX_BOARD_SESSIONS`] per workspace at most;
//! - closed with its workspace, by a reconnect in place (both take every SQL session out
//!   of the map first) and by a database switch (a board follows the workspace's database).
//!
//! `board_query` takes the SQL text from the interface (the plan's contract: the editor's
//! preview runs text that is not saved yet) and gives it exactly the check of a saved
//! widget, [`boards::check_widget_sql`], in the dialect of the session, before anything
//! else. Then safe mode (re-read at every call), the session's turn (one query at a time),
//! the read-only run with a backstop timer, and the error mapping the board needs: a time
//! limit is `Query` [`boards::WIDGET_TIMED_OUT`], a refusal that will not change by
//! retrying is `Invalid` (the board stops that widget), messages are bounded, cells capped.
//! Nothing goes to the history, nothing of the result stays here.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::Duration;

use tokio::task::JoinSet;

use super::{
    BatchCtl, CANCEL_TIMEOUT, RECONNECT_RUNNING, SessionManager, SqlSession, State, begin_batch,
    close_bounded, request_cancel, shutdown_sql, workspace_not_found,
};
use crate::boards;
use crate::driver::{
    self, AnySession, Dialect, DriverKind, ResultSet, Session, StatementOutcome, readonly,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::safety::{self, StatementClass};
use crate::value::{
    BYTES_PREVIEW, CellValue, TEXT_PREVIEW_CHARS, decimal_cell, json_value, text_value,
};

/// Board sessions a workspace may hold at once: one per board tab (one board tab per
/// workspace, spec M2), plus room for sessions still closing while their replacement opens.
pub const MAX_BOARD_SESSIONS: usize = 4;
/// `board_query` on a session that a close, a reconnect or a database switch took away
/// meanwhile (`ConnectionLost`: the board opens a new one).
pub const BOARD_SESSION_CLOSED: &str = "the board session was closed";
/// `board_query` while another runs on the same session. `Query`, not `Invalid`: the
/// board retries it rather than stopping the widget (the interface never sends two).
pub const BOARD_QUERY_RUNNING: &str = "a widget query is already running on this board session";
pub(super) const TOO_MANY_BOARD_SESSIONS: &str =
    "too many board sessions are open in this workspace";
const DATABASE_MOVED: &str = "the workspace moved to another database";
/// Longest error message `board_session_open` and `board_query` return, in characters.
pub(super) const MAX_ERROR_CHARS: usize = 1000;
/// How often a running board query checks that its session is still open.
const CLOSED_POLL: Duration = Duration::from_millis(50);
/// The backstop cancels a board query this long after its server time limit (5 s at most;
/// as long as the limit itself when it is shorter, in tests).
const BACKSTOP_GRACE: Duration = Duration::from_secs(5);

/// What marks a SQL session as a board's.
pub(super) struct BoardSession {
    /// The workspace's switched-to database when the session was opened
    /// (`Workspace::database`).
    database: Option<String>,
}

/// When the backstop of a query limited to `timeout` cancels it: 35 s for the 30 s limit.
pub(super) fn backstop_after(timeout: Duration) -> Duration {
    timeout + BACKSTOP_GRACE.min(timeout)
}

/// The engines a board runs on: those `readonly::run` has read-only rules for. The
/// refusals are `boards::validate`'s, so a board that cannot be saved cannot run either.
fn board_dialect(kind: DriverKind) -> AppResult<Dialect> {
    let refused = |message: &str| Err(AppError::new(ErrorKind::Invalid, message));
    match kind.dialect() {
        Some(d @ (Dialect::Postgres | Dialect::MySql | Dialect::Sqlite)) => Ok(d),
        // SQL, but no read-only path yet.
        Some(Dialect::SqlServer) => refused(boards::NO_SQL_SERVER_BOARDS),
        Some(Dialect::ClickHouse) => refused(boards::NO_BOARDS_ON_ENGINE),
        None => refused(boards::NO_SQL_BOARDS),
    }
}

/// Takes the board sessions of the workspace out of the map (to close them with
/// [`shut_down`] once the state lock is released).
pub(super) fn take(st: &mut State, workspace_id: &str) -> Vec<Arc<SqlSession>> {
    let Some(ws) = st.workspaces.get_mut(workspace_id) else {
        return Vec::new();
    };
    let ids: Vec<String> = ws
        .sql_sessions
        .iter()
        .filter(|id| st.sessions.get(*id).is_some_and(|e| e.board.is_some()))
        .cloned()
        .collect();
    ws.sql_sessions.retain(|id| !ids.contains(id));
    ids.iter().filter_map(|id| st.sessions.remove(id)).collect()
}

/// Cancels and closes `sessions` all at once, within one cancel and one close bound.
pub(super) async fn shut_down(sessions: Vec<Arc<SqlSession>>) {
    let mut closing = JoinSet::new();
    for s in sessions {
        closing.spawn(async move {
            let _ = shutdown_sql(&s).await;
        });
    }
    while closing.join_next().await.is_some() {}
}

/// `message` cut to [`MAX_ERROR_CHARS`] characters (a server message can be long and
/// quotes the query).
fn bounded(mut e: AppError) -> AppError {
    if let Some((cut, _)) = e.message.char_indices().nth(MAX_ERROR_CHARS) {
        e.message.truncate(cut);
        e.message.push('…');
    }
    e
}

fn timed_out() -> AppError {
    AppError::new(ErrorKind::Query, boards::WIDGET_TIMED_OUT)
}

/// The server stopped the query at its time limit: MySQL `ER_QUERY_TIMEOUT` (3024),
/// MariaDB `ER_STATEMENT_TIMEOUT` (1969). (PostgreSQL's 57014 arrives as `Cancelled`.)
fn is_server_timeout(dialect: Dialect, e: &AppError) -> bool {
    dialect == Dialect::MySql && matches!(e.code, Some(3024 | 1969))
}

/// The database refused the query as a write: the same text on the same session will be
/// refused again, so the board stops the widget until its query is edited (`Invalid`)
/// instead of retrying it at every backoff. A read-only transaction refusing a user
/// function that writes, or a built-in one the list does not know: PostgreSQL SQLSTATE
/// 25006; MySQL / MariaDB 1792 (read-only transaction) and 1290 (the server runs
/// `--read-only` or `--super-read-only`); SQLite plain `SQLITE_READONLY` (8) only: its
/// extended codes (`SQLITE_READONLY_ROLLBACK` 776 after a writer died mid-transaction,
/// `_RECOVERY`, `_CANTLOCK`, `_CANTINIT`, `_DBMOVED`) describe the file's state, which
/// the read-write browse connection or time sets right. A syntax error, a missing table
/// or a missing privilege stays `Query`: the user may fix the schema or the grants, and
/// the board retries slowly.
fn is_read_only_refusal(dialect: Dialect, e: &AppError) -> bool {
    match dialect {
        Dialect::Postgres => e.sqlstate.as_deref() == Some("25006"),
        Dialect::MySql => matches!(e.code, Some(1792 | 1290)),
        Dialect::Sqlite => e.code == Some(8),
        Dialect::SqlServer | Dialect::ClickHouse => false,
    }
}

/// `cell` within the grid's cell cap (`value::TEXT_PREVIEW_CHARS` characters,
/// `value::BYTES_PREVIEW` bytes), whatever the driver gave.
fn capped_cell(cell: CellValue) -> CellValue {
    let long = |s: &String| s.chars().nth(TEXT_PREVIEW_CHARS).is_some();
    match cell {
        CellValue::Text(s) => text_value(s),
        CellValue::Json(s) => json_value(s),
        CellValue::Decimal(s) => decimal_cell(s, false),
        CellValue::BigInt(s) | CellValue::Temporal(s) if long(&s) => text_value(s),
        CellValue::LongText { preview, len } => match text_value(preview) {
            CellValue::LongText { preview, .. } => CellValue::LongText { preview, len },
            CellValue::Text(preview) => CellValue::LongText { preview, len },
            _ => unreachable!("text_value gives text"),
        },
        CellValue::Bytes {
            len,
            mut hex_preview,
        } => {
            // Hex digits are ASCII: any byte offset is a char boundary.
            hex_preview.truncate(BYTES_PREVIEW * 2);
            CellValue::Bytes { len, hex_preview }
        }
        other => other,
    }
}

fn capped(mut out: StatementOutcome) -> StatementOutcome {
    if let Some(ResultSet { rows, .. }) = out.result.as_mut() {
        for row in rows.iter_mut() {
            for cell in row.iter_mut() {
                *cell = capped_cell(std::mem::replace(cell, CellValue::Null));
            }
        }
    }
    out
}

impl SessionManager {
    /// Replaces the board query time limit (`readonly::WIDGET_TIMEOUT`): the server-side
    /// limit `readonly::run` sets and the backstop ([`backstop_after`]). Tests.
    #[doc(hidden)]
    pub fn with_widget_timeout(mut self, timeout: Duration) -> Self {
        self.widget_timeout = timeout;
        self
    }

    /// Opens a board session for the workspace, on its current database: a dedicated
    /// connection (through the workspace's tunnel, keyring rules of a SQL session; SQLite:
    /// the file opened read-only), checked by `readonly::prepare` (refused settings: closed,
    /// error returned), registered as a board session. `Invalid` before connecting for an
    /// engine without a read-only path (SQL Server, ClickHouse: the refusals of
    /// `boards::validate`) or without SQL (MongoDB, Redis: `NO_SQL_BOARDS`), with
    /// [`MAX_BOARD_SESSIONS`] already open, or while the workspace reconnects.
    pub async fn open_board_session(&self, workspace_id: &str) -> AppResult<String> {
        self.open_board(workspace_id).await.map_err(bounded)
    }

    async fn open_board(&self, workspace_id: &str) -> AppResult<String> {
        let (kind, database, sqlite_path, mut slot) = {
            let mut st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            let (kind, database, sqlite_path) = (
                ws.config.kind,
                ws.database.clone(),
                ws.config.sqlite_path.clone(),
            );
            board_dialect(kind)?;
            // The slot is taken before connecting: concurrent opens never connect past
            // the cap.
            if board_slots(&st, workspace_id) >= MAX_BOARD_SESSIONS {
                return Err(AppError::new(ErrorKind::Invalid, TOO_MANY_BOARD_SESSIONS));
            }
            *st.board_reservations
                .entry(workspace_id.to_string())
                .or_default() += 1;
            let slot = Reservation {
                mgr: self,
                workspace_id,
                held: true,
            };
            (kind, database, sqlite_path, slot)
        };
        let session = if kind == DriverKind::Sqlite {
            let path = sqlite_path
                .ok_or_else(|| AppError::new(ErrorKind::Invalid, "sqlite_path is required"))?;
            driver::sqlite::connect_sqlite_read_only(Path::new(&path)).await?
        } else {
            self.connect_sql(workspace_id, None).await?
        };
        if let Err(e) = readonly::prepare(session.as_ref(), self.widget_timeout).await {
            let _ = close_bounded(AnySession::Sql(session)).await;
            return Err(e);
        }
        let id = self
            .register_board(workspace_id, session, database, true)
            .await?;
        // Registering gave the slot back, in the same lock.
        slot.held = false;
        Ok(id)
    }

    /// Registers `session` as a board session of the workspace. `reserved`: the caller
    /// holds a [`Reservation`] for it, which a successful registration releases.
    pub(super) async fn register_board(
        &self,
        workspace_id: &str,
        session: Arc<dyn Session>,
        database: Option<String>,
        reserved: bool,
    ) -> AppResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let refused = {
            let mut guard = self.state();
            // The other sessions and reservations of the workspace.
            let open = board_slots(&guard, workspace_id).saturating_sub(usize::from(reserved));
            let st = &mut *guard;
            match st.workspaces.get_mut(workspace_id) {
                // The workspace was closed while we were connecting.
                None => Some(workspace_not_found(workspace_id)),
                // It may have gone through the tunnel the reconnect is closing.
                Some(ws) if ws.reconnecting => {
                    Some(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING))
                }
                // Switched meanwhile: this connection is on the old database.
                Some(ws) if ws.database != database => {
                    Some(AppError::new(ErrorKind::Invalid, DATABASE_MOVED))
                }
                // A Reconnect raised the state shown while this connected (#641).
                Some(ws) if super::weaker_than_shown(ws, session.as_ref()) => {
                    Some(crate::driver::tls::tls_unavailable())
                }
                Some(_) if open >= MAX_BOARD_SESSIONS => {
                    Some(AppError::new(ErrorKind::Invalid, TOO_MANY_BOARD_SESSIONS))
                }
                Some(ws) => {
                    ws.sql_sessions.push(id.clone());
                    let entry = SqlSession {
                        board: Some(BoardSession { database }),
                        ..SqlSession::new(workspace_id, session.clone())
                    };
                    st.sessions.insert(id.clone(), Arc::new(entry));
                    if reserved {
                        release(st, workspace_id);
                    }
                    None
                }
            }
        };
        match refused {
            None => Ok(id),
            Some(e) => {
                let _ = close_bounded(AnySession::Sql(session)).await;
                Err(e)
            }
        }
    }

    /// Runs one widget query on the board session `session_id` and returns its rows (at
    /// most `boards::MAX_WIDGET_ROWS`, `truncated` when cut; cells capped like the grid's).
    /// In this order, nothing being sent before the last step:
    /// 1. unknown session → `NotFound`; a session that is not a board's → `Invalid`
    ///    [`boards::NOT_A_BOARD_SESSION`];
    /// 2. `sql` fails the check of a saved widget ([`boards::check_widget_sql`] in the
    ///    session's dialect: size, one read, no side-effect function, the read-only
    ///    layer's statement rules) → `Invalid`;
    /// 3. unless `confirmed`, a connection whose effective safe mode is `ConfirmAll`
    ///    (re-read now: a mode tightened meanwhile applies) → `ConfirmationRequired` `"0"`.
    ///    The confirmation is the flag of this call, for this text: nothing is remembered
    ///    here, so it never outlives the interface's decision nor covers another text;
    /// 4. another query running on the session → `Query` [`BOARD_QUERY_RUNNING`];
    /// 5. the session was taken away meanwhile (closed, workspace reconnecting or switched
    ///    to another database) → `ConnectionLost` [`BOARD_SESSION_CLOSED`];
    /// 6. `readonly::run` with the manager's time limit; at [`backstop_after`] the existing
    ///    cancel is sent ([`Self::cancel`]'s path) and the run is still awaited, never
    ///    dropped, so its `ROLLBACK` always goes out. Cancels stop once the query returned
    ///    (`readonly::run_marked`): a re-send would only refuse that `ROLLBACK`.
    ///
    /// Errors: a cancel asked through [`Self::cancel`] stays `Cancelled`; one nobody asked
    /// for (the server's time limit, the backstop) and a MySQL / MariaDB time-limit error
    /// are `Query` [`boards::WIDGET_TIMED_OUT`]; the database refusing the query as a write
    /// (see [`is_read_only_refusal`]) is `Invalid` with the server's message; messages are
    /// cut to [`MAX_ERROR_CHARS`]. No history entry is written. A close, a reconnect or a
    /// database switch answers at once (see [`Self::run_until_closed`]).
    pub async fn board_query(
        &self,
        session_id: &str,
        sql: &str,
        confirmed: bool,
    ) -> AppResult<StatementOutcome> {
        self.board_query_checked(session_id, sql, confirmed)
            .await
            .map(capped)
            .map_err(bounded)
    }

    async fn board_query_checked(
        &self,
        session_id: &str,
        sql: &str,
        confirmed: bool,
    ) -> AppResult<StatementOutcome> {
        let entry = self.any_entry(session_id)?;
        if entry.board.is_none() {
            return Err(AppError::new(
                ErrorKind::Invalid,
                boards::NOT_A_BOARD_SESSION,
            ));
        }
        let dialect = entry.session.dialect();
        boards::check_widget_sql(dialect, sql)?;
        if !confirmed {
            let mode = self.workspace_safe_mode(&entry.workspace_id).await?;
            if !safety::needs_confirmation(mode, &[StatementClass::Read]).is_empty() {
                return Err(AppError::new(ErrorKind::ConfirmationRequired, "0"));
            }
        }
        let (ctl, _end) = begin_batch(&entry)
            .await
            .map_err(|_| AppError::new(ErrorKind::Query, BOARD_QUERY_RUNNING))?;
        self.still_open(session_id, &entry)?;
        // In flight before the flag is read, as in `execute_batch`.
        ctl.in_statement.store(true, SeqCst);
        if ctl.cancel_requested.load(SeqCst) {
            ctl.in_statement.store(false, SeqCst);
            self.still_open(session_id, &entry)?;
            return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
        }
        let fired = Arc::new(AtomicBool::new(false));
        let result = self
            .run_until_closed(session_id, &entry, sql, &ctl, fired.clone())
            .await;
        ctl.in_statement.store(false, SeqCst);
        let error = match result {
            Ok(out) => return Ok(out),
            Err(e) => e,
        };
        self.still_open(session_id, &entry)?;
        let asked = ctl.cancel_requested.load(SeqCst) && !fired.load(SeqCst);
        Err(match error.kind {
            ErrorKind::Cancelled if asked => error,
            // The server's time limit (PostgreSQL 57014) or the backstop.
            ErrorKind::Cancelled => timed_out(),
            _ if is_server_timeout(dialect, &error) => timed_out(),
            ErrorKind::Query if is_read_only_refusal(dialect, &error) => AppError {
                kind: ErrorKind::Invalid,
                ..error
            },
            _ => error,
        })
    }

    /// `ConnectionLost` [`BOARD_SESSION_CLOSED`] unless `entry` is still registered as
    /// `session_id` in a workspace that is not reconnecting and is still on the database
    /// the session was opened on: a close, a reconnect and a database switch take the
    /// session out of the map before closing it.
    fn still_open(&self, session_id: &str, entry: &Arc<SqlSession>) -> AppResult<()> {
        let st = self.state();
        let registered = st
            .sessions
            .get(session_id)
            .is_some_and(|e| Arc::ptr_eq(e, entry));
        let opened_on = entry.board.as_ref().map(|b| &b.database);
        let usable = st
            .workspaces
            .get(&entry.workspace_id)
            .is_some_and(|ws| !ws.reconnecting && opened_on == Some(&ws.database));
        if registered && usable {
            Ok(())
        } else {
            Err(AppError::new(
                ErrorKind::ConnectionLost,
                BOARD_SESSION_CLOSED,
            ))
        }
    }

    /// `readonly::run` in a task of its own, awaited to its end unless the session is
    /// taken away meanwhile (a close, a reconnect, a database switch: checked every
    /// [`CLOSED_POLL`]): then `ConnectionLost` [`BOARD_SESSION_CLOSED`] at once, and the
    /// run goes on in its task (never dropped, so its `ROLLBACK` is still sent) while the
    /// session is cancelled and closed. At [`backstop_after`] the existing cancel is sent
    /// (`fired` is set first) and the run is still awaited.
    async fn run_until_closed(
        &self,
        session_id: &str,
        entry: &Arc<SqlSession>,
        sql: &str,
        ctl: &Arc<BatchCtl>,
        fired: Arc<AtomicBool>,
    ) -> AppResult<StatementOutcome> {
        let timeout = self.widget_timeout;
        let (session, text, ctl) = (entry.session.clone(), sql.to_string(), ctl.clone());
        // `in_statement` is cleared once the query returned, before its `ROLLBACK`: from
        // then on the cancel loops stop re-sending (#688).
        let mut run = tokio::spawn(async move {
            readonly::run_marked(session.as_ref(), &text, timeout, &ctl.in_statement).await
        });
        let backstop = async {
            tokio::time::sleep(backstop_after(timeout)).await;
            fired.store(true, SeqCst);
            let _ = request_cancel(entry).await;
            // The run, or the close, decides when this ends.
            std::future::pending::<()>().await;
        };
        let closed = async {
            loop {
                tokio::time::sleep(CLOSED_POLL).await;
                if let Err(e) = self.still_open(session_id, entry) {
                    return e;
                }
            }
        };
        tokio::select! {
            biased;
            done = &mut run => done.unwrap_or_else(|e| Err(e.into())),
            e = closed => {
                // Once more for the run left behind (whoever closes the session may find
                // it idle once this call has returned), without waiting for it.
                let canceller = entry.canceller.clone();
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(CANCEL_TIMEOUT, canceller.cancel()).await;
                });
                Err(e)
            }
            () = backstop => unreachable!("the backstop never ends"),
        }
    }
}

/// Board sessions the workspace holds now, and those being opened.
fn board_slots(st: &State, workspace_id: &str) -> usize {
    let open = st.workspaces.get(workspace_id).map_or(0, |ws| {
        ws.sql_sessions
            .iter()
            .filter(|id| st.sessions.get(*id).is_some_and(|e| e.board.is_some()))
            .count()
    });
    let opening = st
        .board_reservations
        .get(workspace_id)
        .copied()
        .unwrap_or(0);
    open + opening
}

/// Gives one board session slot of the workspace back.
fn release(st: &mut State, workspace_id: &str) {
    if let Some(n) = st.board_reservations.get_mut(workspace_id) {
        *n = n.saturating_sub(1);
        if *n == 0 {
            st.board_reservations.remove(workspace_id);
        }
    }
}

/// A board session slot taken before connecting (`State::board_reservations`); given
/// back when dropped (an open that failed or was abandoned), unless the registration of
/// its session gave it back first (`held` false).
struct Reservation<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
    held: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.held {
            release(&mut self.mgr.state(), self.workspace_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backstop_is_the_limit_plus_five_seconds_at_most() {
        assert_eq!(
            backstop_after(readonly::WIDGET_TIMEOUT),
            Duration::from_secs(35)
        );
        assert_eq!(
            backstop_after(Duration::from_millis(200)),
            Duration::from_millis(400)
        );
    }

    #[test]
    fn engines_with_a_read_only_path() {
        for kind in [
            DriverKind::Postgres,
            DriverKind::MySql,
            DriverKind::MariaDb,
            DriverKind::Sqlite,
        ] {
            assert!(board_dialect(kind).is_ok(), "{kind:?}");
        }
        for (kind, message) in [
            (DriverKind::SqlServer, boards::NO_SQL_SERVER_BOARDS),
            (DriverKind::ClickHouse, boards::NO_BOARDS_ON_ENGINE),
        ] {
            let e = board_dialect(kind).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, message, "{kind:?}");
        }
        for kind in [DriverKind::MongoDb, DriverKind::Redis] {
            let e = board_dialect(kind).unwrap_err();
            assert_eq!(e.message, boards::NO_SQL_BOARDS, "{kind:?}");
        }
    }

    #[test]
    fn read_only_refusals_and_time_limits_by_code() {
        let pg = |state: &str| AppError::new(ErrorKind::Query, "x").with_sqlstate(state);
        let my = |code: u16| AppError::new(ErrorKind::Query, "x").with_code(code);
        assert!(is_read_only_refusal(Dialect::Postgres, &pg("25006")));
        // Syntax, privilege, missing table, cancel, deadlock, serialization: retried.
        for state in ["42601", "42501", "42P01", "57014", "40P01", "40001"] {
            assert!(
                !is_read_only_refusal(Dialect::Postgres, &pg(state)),
                "{state}"
            );
        }
        for code in [1792, 1290] {
            assert!(is_read_only_refusal(Dialect::MySql, &my(code)), "{code}");
        }
        for code in [1064, 1142, 1146, 1205, 1213, 1317, 3024, 1969] {
            assert!(!is_read_only_refusal(Dialect::MySql, &my(code)), "{code}");
        }
        // Plain SQLITE_READONLY only. Its extended codes are the file's state (776: a hot
        // journal left by a writer that died), set right by the browse connection or
        // time: retried. Nor the generic error, BUSY or AUTH.
        assert!(is_read_only_refusal(Dialect::Sqlite, &my(8)));
        for code in [264, 520, 776, 1032, 1288, 1, 5, 23] {
            assert!(!is_read_only_refusal(Dialect::Sqlite, &my(code)), "{code}");
        }
        // Codes are per engine, and an error without one is no refusal.
        assert!(!is_read_only_refusal(Dialect::Postgres, &my(1792)));
        assert!(!is_read_only_refusal(Dialect::MySql, &pg("25006")));
        assert!(!is_read_only_refusal(Dialect::SqlServer, &my(1792)));
        assert!(!is_read_only_refusal(
            Dialect::Postgres,
            &AppError::new(ErrorKind::Query, "x")
        ));
        assert!(is_server_timeout(Dialect::MySql, &my(3024)));
        assert!(is_server_timeout(Dialect::MySql, &my(1969)));
        assert!(!is_server_timeout(Dialect::Postgres, &my(3024)));
        assert!(!is_server_timeout(Dialect::MySql, &my(1317)));
    }

    #[test]
    fn messages_are_bounded() {
        let long = AppError::new(ErrorKind::Query, "é".repeat(MAX_ERROR_CHARS * 3));
        let cut = bounded(long);
        assert_eq!(cut.message.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(cut.message.ends_with('…'));
        let short = bounded(AppError::new(ErrorKind::Query, "syntax error"));
        assert_eq!(short.message, "syntax error");
    }

    #[test]
    fn cells_are_capped_like_the_grid() {
        let big = "x".repeat(TEXT_PREVIEW_CHARS + 5);
        let long = |c: CellValue| match c {
            CellValue::LongText { preview, len } => (preview.chars().count(), len),
            other => panic!("not capped: {other:?}"),
        };
        let cap = TEXT_PREVIEW_CHARS;
        let n = (cap + 5) as u64;
        assert_eq!(long(capped_cell(CellValue::Text(big.clone()))), (cap, n));
        assert_eq!(long(capped_cell(CellValue::Json(big.clone()))), (cap, n));
        assert_eq!(long(capped_cell(CellValue::Decimal(big.clone()))), (cap, n));
        assert_eq!(
            long(capped_cell(CellValue::Temporal(big.clone()))),
            (cap, n)
        );
        assert_eq!(
            long(capped_cell(CellValue::LongText {
                preview: big.clone(),
                len: 99_999
            })),
            (cap, 99_999)
        );
        let bytes = capped_cell(CellValue::Bytes {
            len: 1000,
            hex_preview: "ab".repeat(1000),
        });
        assert_eq!(
            bytes,
            CellValue::Bytes {
                len: 1000,
                hex_preview: "ab".repeat(BYTES_PREVIEW)
            }
        );
        // Short values keep their kind.
        for cell in [
            CellValue::Text("a".into()),
            CellValue::Json("{}".into()),
            CellValue::Decimal("1.50".into()),
            CellValue::Temporal("2026-12-09".into()),
            CellValue::BigInt("9007199254740993".into()),
            CellValue::Int(1),
            CellValue::Null,
        ] {
            assert_eq!(capped_cell(cell.clone()), cell);
        }
    }
}
