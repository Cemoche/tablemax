//! Server processes (Process List): the list (PostgreSQL `pg_stat_activity`, MySQL /
//! MariaDB `SHOW FULL PROCESSLIST`), the kill actions and their wire types. Everything
//! goes through the public `Session` trait and runs on a dedicated SQL session, never the
//! browse connection.
//!
//! Rules of this module:
//! - A kill names its process by a typed target, never by text: `KillTarget { id, started }`
//!   from the wire to the statement, where `kill_sql` formats the two integers and nothing
//!   else is ever spliced into a statement. There is no id-only kill. An id the server
//!   would read as another one is refused: MySQL reads the id of `KILL` modulo 2^32, so
//!   `KILL QUERY 4294967303` stops thread 7.
//! - PostgreSQL gives the pid of an ended session to a later one: a target carries the
//!   session's start (`started`, microseconds read by the very expression of the list),
//!   and the kill is one statement that checks it and kills, so a pid reused between the
//!   list and the kill matches no row ("no such process"), whatever happened in between.
//!   MySQL and MariaDB give no start time (`Time` is the time in the current state): a
//!   target there is its id alone, which the servers do not reuse before 2^32 connections.
//!   Behind a proxy (ProxySQL, MaxScale) a MySQL connection id may not name a backend
//!   thread at all: the list and `KILL` then speak of the proxy's sessions, or fail.
//! - The session that lists is not in its own list and cannot be a kill target (checked
//!   before sending, and on PostgreSQL again inside the statement).
//! - The statement text of a process is other users' data: it is cut like a cell
//!   (`TEXT_PREVIEW_CHARS`), never logged and never put into an error message.
//! - Callers guard the kills (safe mode, confirmation): `kill` runs its statements itself,
//!   they do not go through `safety::classify`.
//! - `KillOutcome::sql` is the very `String` `kill_sql` returns for that target and
//!   action, and the one that is sent: a caller that showed `kill_sql`'s text for
//!   confirmation can compare the two byte for byte.
//! - `kill` answers for every target, whatever happens in the middle (a refusal, a cancel,
//!   a lost connection): a statement that was sent is never left without its outcome.
//!   `KillOutcome::kind` says what happened, from the server's answer and error codes
//!   (never from its wording); `KillOutcome::error` is the text to show: one of the fixed
//!   constants below, or the server's own refusal, cut to `MAX_ERROR_CHARS`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use serde::{Deserialize, Serialize};

use super::{Dialect, ResultSet, Session, StatementOutcome};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{CellValue, JS_MAX_SAFE_INTEGER, TEXT_PREVIEW_CHARS};

/// Why `list` and `kill` refuse a SQLite session.
pub const NO_PROCESSES: &str = "SQLite has no server processes";

/// One server process (a session or a background worker), as the server reports it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessInfo {
    /// PostgreSQL `pid`, MySQL / MariaDB thread id (at most 2^53 − 1 on the wire).
    pub id: u64,
    /// When the session started, in microseconds since the epoch: PostgreSQL
    /// `backend_start` (`PG_STARTED`), the identity a kill checks. `None` on MySQL /
    /// MariaDB (they give no start time) and where the account may not read it (another
    /// role's session without `pg_read_all_stats`): such a PostgreSQL process cannot be
    /// killed from the list.
    pub started: Option<u64>,
    pub user: Option<String>,
    /// `address:port` of the client; `None` for a local socket or a background process.
    pub host: Option<String>,
    pub database: Option<String>,
    /// PostgreSQL `application_name`; `None` on MySQL / MariaDB.
    pub application: Option<String>,
    /// PostgreSQL `state`, MySQL / MariaDB `Command`.
    pub state: Option<String>,
    /// PostgreSQL `wait_event_type: wait_event`, MySQL / MariaDB `State`.
    pub wait: Option<String>,
    /// Time in the current state.
    pub seconds: Option<u64>,
    /// Age of the open transaction (PostgreSQL only).
    pub transaction_seconds: Option<u64>,
    /// The statement text, cut like a cell (`TEXT_PREVIEW_CHARS`).
    pub query: Option<String>,
    pub idle: bool,
    /// A statement is executing right now (PostgreSQL `state` `active` or `fastpath
    /// function call`; MySQL / MariaDB `Command` other than `Sleep`): what Kill Query can
    /// stop. A PostgreSQL session `idle in transaction` is neither `idle` nor running.
    pub running: bool,
    /// Not a client session (PostgreSQL background worker, MySQL system thread).
    pub background: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessList {
    /// Without the list's own session.
    pub processes: Vec<ProcessInfo>,
    /// More than `MAX_RESULT_ROWS` processes: only the first ones are kept.
    pub truncated: bool,
}

/// What a kill stops: the running statement (the session stays) or the whole connection.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum KillAction {
    /// PostgreSQL `pg_cancel_backend`, MySQL / MariaDB `KILL QUERY <id>`.
    Query,
    /// PostgreSQL `pg_terminate_backend`, MySQL / MariaDB `KILL CONNECTION <id>`.
    Connection,
}

/// One process to kill, as the list showed it: its id and, on PostgreSQL, its start
/// (`ProcessInfo::started`, required there; `None` on MySQL / MariaDB).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KillTarget {
    pub id: u64,
    pub started: Option<u64>,
}

/// The statement a kill would send for one target (`kill_sql`), for the confirmation.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillStatement {
    pub id: u64,
    pub sql: String,
    /// The target is not a client session (`ProcessInfo::background`, as the list read on
    /// the same session saw it): replication, autovacuum, the event scheduler…
    pub background: bool,
}

/// What happened to one target of a kill.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum KillOutcomeKind {
    /// The server accepted the kill: the signal was sent / the thread was killed.
    Killed,
    /// The server has no such process: it ended, or (PostgreSQL) its pid is now another
    /// session's, which the start time tells apart.
    NotFound,
    /// The server refused for lack of privilege (PostgreSQL SQLSTATE 42501, MySQL /
    /// MariaDB errors 1095 and 1227).
    NotPermitted,
    /// A PostgreSQL process the server does not signal (the checkpointer and the other
    /// auxiliary processes).
    NotAClient,
    /// The kill was in flight when the list session lost its connection or was cancelled:
    /// it may have reached the server.
    Lost,
    /// Nothing was sent for this target: it is the list's own session, it is not in the
    /// last list read on the session, or the run stopped before it (a cancel, a lost
    /// connection). The only kind whose statement never left.
    NotSent,
    /// Any other refusal or answer: `error` holds it.
    Failed,
}

/// The result of one kill: the exact statement sent (or that would have been) and what
/// came of it.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillOutcome {
    pub id: u64,
    pub sql: String,
    pub kind: KillOutcomeKind,
    /// `None` exactly when `kind` is `Killed`.
    pub error: Option<String>,
}

/// `KillOutcome::error` of a target that is the session running the kills.
pub const OWN_CONNECTION: &str = "this is the process list's own connection";
/// `KillOutcome::error` of a target the server does not know (any more).
pub const NO_SUCH_PROCESS: &str = "no such process (it may have ended)";
/// `KillOutcome::error` of a PostgreSQL process that is still listed but that the server
/// does not signal (the checkpointer and the other auxiliary processes).
pub const NOT_A_SESSION: &str = "not a client session: the server does not signal this process";
/// `KillOutcome::error` of the kill a cancel of the list session interrupted: the server
/// may have run it before the cancel landed.
pub const CANCELLED_IN_FLIGHT: &str = "cancelled: this kill may have reached the server";
/// `KillOutcome::error` of the targets after a cancelled kill: nothing was sent for them.
pub const NOT_SENT: &str = "not sent: the kill was cancelled";
/// `KillOutcome::error` of the kill during which the list session lost its connection.
pub const LOST_IN_FLIGHT: &str = "the connection was lost: this kill may have reached the server";
/// `KillOutcome::error` of the targets after that loss: nothing was sent for them.
pub const NOT_SENT_LOST: &str = "not sent: the connection was lost";
/// `KillOutcome::error` of a target that is not in the last list read on the session
/// (the session manager's check, `Listed`): nothing was sent for it.
pub const NOT_LISTED: &str = "not sent: it is not in the last process list read on this connection";

/// At most this many processes per kill call, duplicates removed: one confirmation, one
/// statement per target. Far above the default connection limits (PostgreSQL 100, MySQL
/// 151) and below the list's own cap (`MAX_RESULT_ROWS`).
pub const MAX_KILL_TARGETS: usize = 1000;
/// The server's own refusal of a kill is cut to this many characters.
pub const MAX_ERROR_CHARS: usize = 500;
/// A kill call without a target.
pub const NO_TARGETS: &str = "no process to kill";

/// `ProcessInfo::started` on PostgreSQL: the list reads it, and the kill statement
/// compares it, with this very expression, so the two are equal for the same session on
/// every server version (`extract` answers `numeric` from PostgreSQL 14, `double` before).
pub const PG_STARTED: &str = "(extract(epoch FROM backend_start)*1000000)::bigint";

/// Why a dialect without a process list here is refused (step 1 covers PostgreSQL, MySQL
/// and MariaDB): nothing is ever sent to such a session.
fn unsupported(dialect: Dialect) -> AppError {
    let message = match dialect {
        Dialect::Sqlite => NO_PROCESSES,
        _ => "the Process List does not support this server",
    };
    AppError::new(ErrorKind::Invalid, message)
}

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// `message` cut to [`MAX_ERROR_CHARS`] characters (an ellipsis marks the cut).
pub fn bounded(message: &str) -> String {
    match message.char_indices().nth(MAX_ERROR_CHARS) {
        Some((i, _)) => format!("{}…", &message[..i]),
        None => message.to_string(),
    }
}

/// The processes of the server `s` is connected to, without `s` itself. At most
/// `MAX_RESULT_ROWS` of them (`truncated` beyond, the cap of `Session::execute`).
/// SQLite: `Invalid` (`NO_PROCESSES`); SQL Server: `Invalid` too.
pub async fn list(s: &dyn Session) -> AppResult<ProcessList> {
    match s.dialect() {
        Dialect::Postgres => {
            let rs = rows(s.execute(&pg_list_sql()).await?)?;
            Ok(ProcessList {
                processes: parse_postgres(&rs),
                truncated: rs.truncated,
            })
        }
        Dialect::MySql => {
            let own = own_id(s).await?;
            let rs = rows(s.execute("SHOW FULL PROCESSLIST").await?)?;
            Ok(ProcessList {
                processes: parse_mysql(&rs, own),
                truncated: rs.truncated,
            })
        }
        Dialect::Sqlite | Dialect::SqlServer | Dialect::ClickHouse => {
            Err(unsupported(s.dialect()))
        }
    }
}

/// The statement that stops `target`: fixed text around its integers. `Invalid` for a
/// target the statement could not name exactly (id 0, above `i32::MAX` on PostgreSQL,
/// above `u32::MAX` on MySQL and MariaDB; on PostgreSQL a missing start, on MySQL /
/// MariaDB a start, which they cannot check) and for a dialect without a process list
/// here (SQLite, SQL Server).
///
/// PostgreSQL: one statement checks and kills, `SELECT pg_catalog.pg_terminate_backend(pid) FROM
/// pg_catalog.pg_stat_activity WHERE pid = N AND <PG_STARTED> = S AND pid <> pg_catalog.pg_backend_pid()`
/// (`pg_cancel_backend` for Kill Query): no row when the pid is gone, belongs to another
/// session now, or is the session running the kill (also behind a pooler that hands the
/// statement to another server connection).
///
/// MySQL reads the id of `KILL` modulo 2^32: above `u32::MAX` the statement would name one
/// process and stop another (the list session itself included). MariaDB reads all 64 bits
/// but shares the dialect, and its ids stay below 2^32 for four billion connections.
pub fn kill_sql(dialect: Dialect, target: &KillTarget, action: KillAction) -> AppResult<String> {
    let KillTarget { id, started } = *target;
    let out_of_range = || invalid("process id out of range");
    // One arm per dialect, no catch-all: a dialect added later gets no `KILL` by accident.
    match dialect {
        Dialect::Postgres => {
            if id == 0 || id > i32::MAX as u64 {
                return Err(out_of_range());
            }
            let started = match started {
                Some(s) if s <= JS_MAX_SAFE_INTEGER => s,
                Some(_) => return Err(invalid("process start time out of range")),
                None => {
                    return Err(invalid(format!(
                        "process {id}: its start time is not visible to this account, so it \
                         cannot be identified for a kill"
                    )));
                }
            };
            let function = match action {
                KillAction::Query => "pg_catalog.pg_cancel_backend",
                KillAction::Connection => "pg_catalog.pg_terminate_backend",
            };
            Ok(format!(
                "SELECT {function}(pid) FROM pg_catalog.pg_stat_activity WHERE pid = {id} \
                 AND {PG_STARTED} = {started} AND pid <> pg_catalog.pg_backend_pid()"
            ))
        }
        Dialect::MySql => {
            if id == 0 || id > u32::MAX as u64 {
                return Err(out_of_range());
            }
            if started.is_some() {
                return Err(invalid(
                    "MySQL and MariaDB give no process start time: a target is its id alone",
                ));
            }
            Ok(match action {
                KillAction::Query => format!("KILL QUERY {id}"),
                KillAction::Connection => format!("KILL CONNECTION {id}"),
            })
        }
        Dialect::Sqlite | Dialect::SqlServer | Dialect::ClickHouse => Err(unsupported(dialect)),
    }
}

/// The targets of one kill call, before anything is sent: at least one, at most
/// [`MAX_KILL_TARGETS`] once a target given twice is kept once (first place, order kept).
/// The same id twice with two different starts is refused: one of them names a process
/// that is not the other. `Invalid` otherwise.
pub fn check_targets(targets: &[KillTarget]) -> AppResult<Vec<KillTarget>> {
    if targets.is_empty() {
        return Err(invalid(NO_TARGETS));
    }
    let mut seen: HashMap<u64, Option<u64>> = HashMap::new();
    let mut out = Vec::new();
    for t in targets {
        match seen.get(&t.id) {
            Some(started) if *started == t.started => continue,
            Some(_) => {
                return Err(invalid(
                    "the same process is given twice with two start times",
                ));
            }
            None => {
                seen.insert(t.id, t.started);
                out.push(*t);
            }
        }
        if out.len() > MAX_KILL_TARGETS {
            return Err(invalid(format!(
                "at most {MAX_KILL_TARGETS} processes can be killed at once"
            )));
        }
    }
    Ok(out)
}

/// The checked targets of one kill call ([`check_targets`]) with their statements
/// ([`kill_sql`]), in order. `Invalid` for the whole call, before anything is sent: a
/// dialect without a process list (checked first), no target, too many, or one target the
/// statement cannot name.
pub fn kill_plan(
    dialect: Dialect,
    targets: &[KillTarget],
    action: KillAction,
) -> AppResult<Vec<(KillTarget, String)>> {
    if !matches!(dialect, Dialect::Postgres | Dialect::MySql) {
        return Err(unsupported(dialect));
    }
    check_targets(targets)?
        .into_iter()
        .map(|t| Ok((t, kill_sql(dialect, &t, action)?)))
        .collect()
}

/// What a kill on a session may target: the processes the last list read on that same
/// session showed, by id, with their start and background flag. A target it does not hold
/// (same id and same start) was not shown by this session: read on another one before a
/// reconnect, ended, or never listed.
#[derive(Debug, Default)]
pub struct Listed(HashMap<u64, (Option<u64>, bool)>);

impl Listed {
    pub fn of(list: &ProcessList) -> Self {
        Self(
            list.processes
                .iter()
                .map(|p| (p.id, (p.started, p.background)))
                .collect(),
        )
    }

    /// `Some(background)` when the list held `target` (same id, same start).
    pub fn background(&self, target: &KillTarget) -> Option<bool> {
        self.0
            .get(&target.id)
            .filter(|(started, _)| *started == target.started)
            .map(|(_, background)| *background)
    }
}

/// Stops each process of `targets`, one statement per target, and says what happened to
/// each: a kill that fails (unknown id, no privilege) does not stop the next ones.
///
/// The targets are checked and planned before anything is sent ([`kill_plan`]: `Invalid`
/// for the whole request), and the session's own id is read once: a target that is `s`
/// itself gets `OWN_CONNECTION` and no statement. `Err` only before the first kill: an
/// invalid request, a dialect without a process list, or `s` unable to say who it is
/// (its connection already lost, for instance).
///
/// Once a kill is sent, every target gets its outcome. A cancel of `s`, the loss of its
/// connection, or `stop` set (the caller's cancel, read before each statement) ends the
/// run: the kill in flight may have reached the server (`CANCELLED_IN_FLIGHT`,
/// `LOST_IN_FLIGHT`, kind `Lost`), nothing is sent for the targets after it (`NOT_SENT`,
/// `NOT_SENT_LOST`, kind `NotSent`).
pub async fn kill(
    s: &dyn Session,
    targets: &[KillTarget],
    action: KillAction,
    stop: &AtomicBool,
) -> AppResult<Vec<KillOutcome>> {
    let dialect = s.dialect();
    let plan = kill_plan(dialect, targets, action)?;
    let own = own_id(s).await?;
    let mut out = Vec::with_capacity(plan.len());
    // What ended the run early: the text of every target after it.
    let mut stopped: Option<&'static str> = None;
    for (target, sql) in plan {
        if stopped.is_none() && stop.load(SeqCst) {
            stopped = Some(NOT_SENT);
        }
        let (kind, error) = if let Some(not_sent) = stopped {
            (KillOutcomeKind::NotSent, Some(not_sent.to_string()))
        } else if target.id == own {
            (KillOutcomeKind::NotSent, Some(OWN_CONNECTION.to_string()))
        } else {
            match s.execute(&sql).await {
                Ok(answer) => match kill_answer(dialect, &answer) {
                    Answer::Sent => (KillOutcomeKind::Killed, None),
                    Answer::NoRow => (KillOutcomeKind::NotFound, Some(NO_SUCH_PROCESS.into())),
                    Answer::NotSignalled => {
                        let (kind, text, ended) = not_signalled(s, &target).await;
                        stopped = ended;
                        (kind, Some(text.to_string()))
                    }
                    Answer::Unexpected => (
                        KillOutcomeKind::Failed,
                        Some("unexpected answer from the server".to_string()),
                    ),
                },
                Err(e) if e.kind == ErrorKind::ConnectionLost => {
                    stopped = Some(NOT_SENT_LOST);
                    (KillOutcomeKind::Lost, Some(LOST_IN_FLIGHT.to_string()))
                }
                Err(e) if e.kind == ErrorKind::Cancelled => {
                    stopped = Some(NOT_SENT);
                    (KillOutcomeKind::Lost, Some(CANCELLED_IN_FLIGHT.to_string()))
                }
                Err(e) => {
                    let (kind, text) = kill_error(dialect, e);
                    (kind, Some(text))
                }
            }
        };
        out.push(KillOutcome {
            id: target.id,
            sql,
            kind,
            error,
        });
    }
    Ok(out)
}

/// What the server's answer to a kill statement means.
#[derive(Debug, PartialEq)]
enum Answer {
    /// The signal was sent / the thread was killed.
    Sent,
    /// PostgreSQL: no session has this pid and start any more (or it is the session
    /// running the kill): nothing was signalled.
    NoRow,
    /// PostgreSQL answered `false`: the pid is not a backend it signals.
    NotSignalled,
    Unexpected,
}

fn kill_answer(dialect: Dialect, answer: &StatementOutcome) -> Answer {
    if dialect == Dialect::MySql {
        // `KILL` answers OK or an error.
        return Answer::Sent;
    }
    // `pg_cancel_backend` / `pg_terminate_backend` of the matching row: true once the
    // signal is sent, false (with a warning) when the pid is not a backend.
    let Some(rs) = answer.result.as_ref() else {
        return Answer::Unexpected;
    };
    let Some(row) = rs.rows.first() else {
        return Answer::NoRow;
    };
    // The driver hands the boolean over untyped (`t` / `f`) when it could not describe
    // the statement first: a signal that was sent must not read as a failure.
    match row.first() {
        Some(CellValue::Bool(true)) => Answer::Sent,
        Some(CellValue::Bool(false)) => Answer::NotSignalled,
        Some(CellValue::Text(text)) if text == "t" => Answer::Sent,
        Some(CellValue::Text(text)) if text == "f" => Answer::NotSignalled,
        _ => Answer::Unexpected,
    }
}

/// Why PostgreSQL signalled nothing for `target`: the process is gone (`NO_SUCH_PROCESS`),
/// or it is still there and is not a backend the server signals, like the checkpointer
/// (`NOT_A_SESSION`). One read of `pg_stat_activity`, the pid and start formatted from the
/// integers. Also says what ends the run when that read is cancelled or loses the
/// connection; the kill itself was answered, so the target keeps `NO_SUCH_PROCESS`.
async fn not_signalled(
    s: &dyn Session,
    target: &KillTarget,
) -> (KillOutcomeKind, &'static str, Option<&'static str>) {
    let gone = (KillOutcomeKind::NotFound, NO_SUCH_PROCESS);
    // `kill_sql` made the kill statement of this target: it has a start.
    let Some(started) = target.started else {
        return (gone.0, gone.1, None);
    };
    let sql = format!(
        "SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity WHERE pid = {} AND {PG_STARTED} = {started}",
        target.id
    );
    match s.execute(&sql).await {
        Ok(answer) => {
            let listed = answer
                .result
                .as_ref()
                .and_then(|rs| rs.rows.first())
                .and_then(|row| uint(row.first()));
            match listed {
                Some(n) if n > 0 => (KillOutcomeKind::NotAClient, NOT_A_SESSION, None),
                _ => (gone.0, gone.1, None),
            }
        }
        Err(e) if e.kind == ErrorKind::ConnectionLost => (gone.0, gone.1, Some(NOT_SENT_LOST)),
        Err(e) if e.kind == ErrorKind::Cancelled => (gone.0, gone.1, Some(NOT_SENT)),
        Err(_) => (gone.0, gone.1, None),
    }
}

/// What a refused kill means, and its text: the server's own message about the kill
/// statement (an id, a privilege), cut to [`MAX_ERROR_CHARS`], except for an id MySQL /
/// MariaDB do not know (error 1094). The kind comes from the error's code
/// (`AppError::sqlstate` on PostgreSQL, the error number `AppError::code` on MySQL /
/// MariaDB), never from its wording (the server may answer in another language).
fn kill_error(dialect: Dialect, e: AppError) -> (KillOutcomeKind, String) {
    let kind = match dialect {
        // insufficient_privilege: "permission denied to terminate process", "must be a
        // superuser to terminate superuser process"…
        Dialect::Postgres if e.sqlstate.as_deref() == Some("42501") => {
            KillOutcomeKind::NotPermitted
        }
        // 1094 "Unknown thread id" (the driver also maps it to `NotFound`).
        Dialect::MySql if e.code == Some(1094) || e.kind == ErrorKind::NotFound => {
            return (KillOutcomeKind::NotFound, NO_SUCH_PROCESS.to_string());
        }
        // 1095 "You are not owner of thread", 1227 "Access denied; you need … privilege".
        Dialect::MySql if matches!(e.code, Some(1095 | 1227)) => KillOutcomeKind::NotPermitted,
        _ => KillOutcomeKind::Failed,
    };
    let text = if e.message.is_empty() {
        "the server refused the statement".to_string()
    } else {
        bounded(&e.message)
    };
    (kind, text)
}

/// The process id of `s` itself.
async fn own_id(s: &dyn Session) -> AppResult<u64> {
    let sql = match s.dialect() {
        Dialect::Postgres => "SELECT pg_catalog.pg_backend_pid()",
        Dialect::MySql => "SELECT CONNECTION_ID()",
        Dialect::Sqlite | Dialect::SqlServer | Dialect::ClickHouse => {
            return Err(unsupported(s.dialect()));
        }
    };
    let rs = rows(s.execute(sql).await?)?;
    rs.rows
        .first()
        .and_then(|row| uint(row.first()))
        .ok_or_else(|| AppError::new(ErrorKind::Query, "the session's process id is unknown"))
}

fn rows(outcome: StatementOutcome) -> AppResult<ResultSet> {
    outcome
        .result
        .ok_or_else(|| AppError::new(ErrorKind::Query, "the server returned no rows"))
}

/// The list of PostgreSQL: one row per server process but this session's. Only columns
/// PostgreSQL 10 already has. Times are whole seconds counted by the server; the
/// statement text is cut by the server too; the start is [`PG_STARTED`].
fn pg_list_sql() -> String {
    format!(
        "SELECT pid, {PG_STARTED} AS started, usename, pg_catalog.host(client_addr) AS client_addr, \
         client_port, datname, application_name, state, wait_event_type, wait_event, \
         pg_catalog.floor(extract(epoch FROM pg_catalog.clock_timestamp() - \
         CASE WHEN state = 'active' THEN query_start ELSE state_change END))::bigint AS seconds, \
         pg_catalog.floor(extract(epoch FROM pg_catalog.clock_timestamp() - xact_start))::bigint AS transaction_seconds, \
         pg_catalog.left(query, {TEXT_PREVIEW_CHARS}) AS query, backend_type \
         FROM pg_catalog.pg_stat_activity WHERE pid <> pg_catalog.pg_backend_pid() ORDER BY pid"
    )
}

/// The cells of one row, read by column name whatever its case.
struct Named<'a> {
    columns: &'a [String],
    row: &'a [CellValue],
}

impl Named<'_> {
    fn cell(&self, name: &str) -> Option<&CellValue> {
        let i = self.columns.iter().position(|c| c == name)?;
        self.row.get(i)
    }

    fn text(&self, name: &str) -> Option<String> {
        text(self.cell(name))
    }

    fn uint(&self, name: &str) -> Option<u64> {
        uint(self.cell(name))
    }
}

/// Lower-cased column names, then each row with them.
fn named(rs: &ResultSet) -> (Vec<String>, &[Vec<CellValue>]) {
    let columns = rs.columns.iter().map(|c| c.name.to_lowercase()).collect();
    (columns, &rs.rows)
}

/// A non-empty text, cut like a cell (`TEXT_PREVIEW_CHARS` characters at most).
fn text(cell: Option<&CellValue>) -> Option<String> {
    let s = match cell? {
        CellValue::Text(s) | CellValue::Json(s) => s.as_str(),
        CellValue::LongText { preview, .. } => preview.as_str(),
        _ => return None,
    };
    let cut = s
        .char_indices()
        .nth(TEXT_PREVIEW_CHARS)
        .map_or(s.len(), |(i, _)| i);
    (cut > 0).then(|| s[..cut].to_string())
}

/// A whole number that is not negative.
fn uint(cell: Option<&CellValue>) -> Option<u64> {
    match cell? {
        CellValue::Int(i) => u64::try_from(*i).ok(),
        CellValue::BigInt(s) | CellValue::Decimal(s) | CellValue::Text(s) => s.parse().ok(),
        _ => None,
    }
}

/// A process id the wire and `kill_sql` can carry; a row without one is not listed.
fn process_id(cell: Option<&CellValue>) -> Option<u64> {
    uint(cell).filter(|id| (1..=JS_MAX_SAFE_INTEGER).contains(id))
}

fn parse_postgres(rs: &ResultSet) -> Vec<ProcessInfo> {
    let (columns, rows) = named(rs);
    rows.iter()
        .filter_map(|row| {
            let r = Named {
                columns: &columns,
                row,
            };
            let state = r.text("state");
            let host = match (r.text("client_addr"), r.uint("client_port")) {
                (Some(addr), Some(port)) if addr.contains(':') => Some(format!("[{addr}]:{port}")),
                (Some(addr), Some(port)) => Some(format!("{addr}:{port}")),
                (addr, _) => addr,
            };
            let wait = match (r.text("wait_event_type"), r.text("wait_event")) {
                (Some(kind), Some(event)) => Some(format!("{kind}: {event}")),
                (kind, event) => kind.or(event),
            };
            Some(ProcessInfo {
                id: process_id(r.cell("pid"))?,
                started: r.uint("started").filter(|s| *s <= JS_MAX_SAFE_INTEGER),
                user: r.text("usename"),
                host,
                database: r.text("datname"),
                application: r.text("application_name"),
                wait,
                seconds: r.uint("seconds"),
                transaction_seconds: r.uint("transaction_seconds"),
                query: r.text("query"),
                idle: state.as_deref() == Some("idle"),
                running: matches!(state.as_deref(), Some("active" | "fastpath function call")),
                background: r
                    .text("backend_type")
                    .is_some_and(|t| t != "client backend"),
                state,
            })
        })
        .collect()
}

/// The rows of `SHOW FULL PROCESSLIST` (MySQL: Id, User, Host, db, Command, Time, State,
/// Info; MariaDB adds Progress), without the row of the session `own_id`.
fn parse_mysql(rs: &ResultSet, own_id: u64) -> Vec<ProcessInfo> {
    let (columns, rows) = named(rs);
    rows.iter()
        .filter_map(|row| {
            let r = Named {
                columns: &columns,
                row,
            };
            let id = process_id(r.cell("id")).filter(|id| *id != own_id)?;
            let user = r.text("user");
            let command = r.text("command");
            Some(ProcessInfo {
                id,
                started: None,
                host: r.text("host"),
                database: r.text("db"),
                application: None,
                wait: r.text("state"),
                seconds: r.uint("time"),
                transaction_seconds: None,
                query: r.text("info"),
                idle: command.as_deref() == Some("Sleep"),
                running: command.as_deref().is_some_and(|c| c != "Sleep"),
                background: is_mysql_background(user.as_deref(), command.as_deref()),
                user,
                state: command,
            })
        })
        .collect()
}

/// A thread of the server itself, not a client session: the replication and event
/// scheduler accounts, and the commands of daemons and of replicas reading the binary log.
fn is_mysql_background(user: Option<&str>, command: Option<&str>) -> bool {
    matches!(user, Some("system user" | "event_scheduler"))
        || matches!(command, Some("Daemon" | "Binlog Dump" | "Binlog Dump GTID"))
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::KillOutcomeKind::{
        Failed, Killed, Lost, NotAClient, NotFound, NotPermitted, NotSent,
    };
    use super::*;
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::meta::TableInfo;
    use crate::driver::query::Statement;
    use crate::driver::{
        Canceller, ColumnMeta, DbObject, ObjectRef, RowCount, SessionBase, StatementOutcome,
    };

    /// The wire shape the frontend mirrors (`src/lib/types.ts`, pinned by
    /// `types.shape.test.ts` with these literal JSON values).
    #[test]
    fn process_types_wire_shape() {
        let p = ProcessInfo {
            id: 1234,
            started: Some(1_765_200_000_123_456),
            user: Some("app".into()),
            host: Some("10.0.0.5:51234".into()),
            database: Some("shop".into()),
            application: Some("TableMax".into()),
            state: Some("active".into()),
            wait: Some("Lock: relation".into()),
            seconds: Some(12),
            transaction_seconds: Some(30),
            query: Some("select pg_sleep(30)".into()),
            idle: false,
            running: true,
            background: false,
        };
        let list = ProcessList {
            processes: vec![p],
            truncated: true,
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            serde_json::json!({"processes": [{"id": 1234, "started": 1_765_200_000_123_456_u64,
                "user": "app", "host": "10.0.0.5:51234", "database": "shop",
                "application": "TableMax", "state": "active", "wait": "Lock: relation",
                "seconds": 12, "transactionSeconds": 30, "query": "select pg_sleep(30)",
                "idle": false, "running": true, "background": false}], "truncated": true})
        );
        let bare = ProcessInfo {
            id: 7,
            started: None,
            user: None,
            host: None,
            database: None,
            application: None,
            state: None,
            wait: None,
            seconds: None,
            transaction_seconds: None,
            query: None,
            idle: true,
            running: false,
            background: true,
        };
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            serde_json::json!({"id": 7, "started": null, "user": null, "host": null,
                "database": null, "application": null, "state": null, "wait": null,
                "seconds": null, "transactionSeconds": null, "query": null, "idle": true,
                "running": false, "background": true})
        );
        assert_eq!(
            serde_json::to_value(KillAction::Connection).unwrap(),
            serde_json::json!("connection")
        );
        assert_eq!(
            serde_json::from_value::<KillAction>(serde_json::json!("query")).unwrap(),
            KillAction::Query
        );
        assert!(serde_json::from_value::<KillAction>(serde_json::json!("Query")).is_err());
        assert_eq!(
            serde_json::to_value(KillOutcome {
                id: 1234,
                sql: "KILL QUERY 1234".into(),
                kind: KillOutcomeKind::NotFound,
                error: Some("no such process (it may have ended)".into()),
            })
            .unwrap(),
            serde_json::json!({"id": 1234, "sql": "KILL QUERY 1234", "kind": "notFound",
                "error": "no such process (it may have ended)"})
        );
        let kinds = [
            (KillOutcomeKind::Killed, "killed"),
            (KillOutcomeKind::NotFound, "notFound"),
            (KillOutcomeKind::NotPermitted, "notPermitted"),
            (KillOutcomeKind::NotAClient, "notAClient"),
            (KillOutcomeKind::Lost, "lost"),
            (KillOutcomeKind::NotSent, "notSent"),
            (KillOutcomeKind::Failed, "failed"),
        ];
        for (kind, wire) in kinds {
            assert_eq!(serde_json::to_value(kind).unwrap(), serde_json::json!(wire));
        }
        // A target comes from the wire: the two numbers, nothing else.
        assert_eq!(
            serde_json::from_value::<KillTarget>(
                serde_json::json!({"id": 1234, "started": 1_765_200_000_123_456_u64})
            )
            .unwrap(),
            pg(1234, 1_765_200_000_123_456)
        );
        assert_eq!(
            serde_json::from_value::<KillTarget>(serde_json::json!({"id": 9, "started": null}))
                .unwrap(),
            my(9)
        );
        for bad in [
            serde_json::json!({"id": 9, "started": null, "sql": "KILL 1"}),
            serde_json::json!({"id": -1, "started": null}),
            serde_json::json!({"id": "9", "started": null}),
            serde_json::json!({"id": 9.5, "started": null}),
        ] {
            assert!(serde_json::from_value::<KillTarget>(bad.clone()).is_err(), "{bad}");
        }
        assert_eq!(
            serde_json::to_value(KillStatement {
                id: 9,
                sql: "KILL QUERY 9".into(),
                background: true,
            })
            .unwrap(),
            serde_json::json!({"id": 9, "sql": "KILL QUERY 9", "background": true})
        );
        assert_eq!(NO_PROCESSES, "SQLite has no server processes");
    }

    /// A PostgreSQL target: its pid and its start.
    fn pg(id: u64, started: u64) -> KillTarget {
        KillTarget {
            id,
            started: Some(started),
        }
    }

    /// A MySQL / MariaDB target: its id alone.
    fn my(id: u64) -> KillTarget {
        KillTarget { id, started: None }
    }

    fn go() -> AtomicBool {
        AtomicBool::new(false)
    }

    /// `kill_sql` of a PostgreSQL target with start 99.
    fn pg_sql(function: &str, id: u64) -> String {
        format!(
            "SELECT {function}(pid) FROM pg_catalog.pg_stat_activity WHERE pid = {id} \
             AND (extract(epoch FROM backend_start)*1000000)::bigint = 99 \
             AND pid <> pg_catalog.pg_backend_pid()"
        )
    }

    #[test]
    fn kill_sql_per_dialect_and_action() {
        let target = pg(1234, 1_765_200_000_123_456);
        // PostgreSQL: one statement checks the session's start, that it is not the
        // session itself, and kills; the start expression is the list's.
        assert_eq!(
            kill_sql(Dialect::Postgres, &target, KillAction::Query).unwrap(),
            "SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 1234 \
             AND (extract(epoch FROM backend_start)*1000000)::bigint = 1765200000123456 \
             AND pid <> pg_catalog.pg_backend_pid()"
        );
        assert_eq!(
            kill_sql(Dialect::Postgres, &target, KillAction::Connection).unwrap(),
            "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 1234 \
             AND (extract(epoch FROM backend_start)*1000000)::bigint = 1765200000123456 \
             AND pid <> pg_catalog.pg_backend_pid()"
        );
        assert!(pg_list_sql().contains(&format!("{PG_STARTED} AS started")));
        assert_eq!(
            kill_sql(Dialect::MySql, &my(1234), KillAction::Query).unwrap(),
            "KILL QUERY 1234"
        );
        assert_eq!(
            kill_sql(Dialect::MySql, &my(1234), KillAction::Connection).unwrap(),
            "KILL CONNECTION 1234"
        );
        // The largest values each engine accepts.
        assert_eq!(
            kill_sql(
                Dialect::Postgres,
                &pg(i32::MAX as u64, JS_MAX_SAFE_INTEGER),
                KillAction::Query
            )
            .unwrap(),
            "SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 2147483647 \
             AND (extract(epoch FROM backend_start)*1000000)::bigint = 9007199254740991 \
             AND pid <> pg_catalog.pg_backend_pid()"
        );
        assert_eq!(
            kill_sql(Dialect::MySql, &my(u32::MAX as u64), KillAction::Connection).unwrap(),
            "KILL CONNECTION 4294967295"
        );
        for action in [KillAction::Query, KillAction::Connection] {
            for target in [my(1234), pg(1234, 99)] {
                let e = kill_sql(Dialect::Sqlite, &target, action).unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, NO_PROCESSES)
                );
                // Not a `KILL` by default: SQL Server and ClickHouse are not part of the
                // Process List.
                for d in [Dialect::SqlServer, Dialect::ClickHouse] {
                    let e = kill_sql(d, &target, action).unwrap_err();
                    assert_eq!(e.kind, ErrorKind::Invalid, "{d:?}");
                }
            }
        }
    }

    /// No id-only kill on PostgreSQL (a pid is reused), no start on MySQL / MariaDB (they
    /// cannot check one): both refused before any text is made.
    #[test]
    fn kill_sql_needs_the_identity_its_server_can_check() {
        for action in [KillAction::Query, KillAction::Connection] {
            let e = kill_sql(Dialect::Postgres, &my(1234), action).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(e.message.contains("start time"), "{}", e.message);
            let e = kill_sql(Dialect::MySql, &pg(1234, 99), action).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            let e = kill_sql(Dialect::Postgres, &pg(1234, JS_MAX_SAFE_INTEGER + 1), action)
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
        }
    }

    #[test]
    fn targets_are_bounded_and_deduplicated() {
        assert_eq!(check_targets(&[]).unwrap_err().message, NO_TARGETS);
        // A target given twice is kept once, in its first place.
        assert_eq!(
            check_targets(&[pg(3, 1), pg(1, 1), pg(3, 1), pg(2, 1), pg(1, 1)]).unwrap(),
            vec![pg(3, 1), pg(1, 1), pg(2, 1)]
        );
        // The same id with two starts: two different sessions, one of them not the listed one.
        let e = check_targets(&[pg(3, 1), pg(3, 2)]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = check_targets(&[my(3), pg(3, 2)]).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let at_most: Vec<KillTarget> = (1..=MAX_KILL_TARGETS as u64).map(my).collect();
        assert_eq!(check_targets(&at_most).unwrap().len(), MAX_KILL_TARGETS);
        // Duplicates do not count…
        let doubled: Vec<KillTarget> = at_most.iter().chain(&at_most).copied().collect();
        assert_eq!(check_targets(&doubled).unwrap().len(), MAX_KILL_TARGETS);
        // …one more process does.
        let over: Vec<KillTarget> = (1..=MAX_KILL_TARGETS as u64 + 1).map(my).collect();
        let e = check_targets(&over).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("1000"), "{}", e.message);
        // `kill_plan` checks the dialect first, then the targets, then each statement.
        assert_eq!(
            kill_plan(Dialect::Sqlite, &[], KillAction::Query)
                .unwrap_err()
                .message,
            NO_PROCESSES
        );
        assert_eq!(
            kill_plan(Dialect::MySql, &[], KillAction::Query)
                .unwrap_err()
                .message,
            NO_TARGETS
        );
        let plan = kill_plan(Dialect::MySql, &[my(5), my(5), my(6)], KillAction::Query).unwrap();
        assert_eq!(
            plan,
            vec![
                (my(5), "KILL QUERY 5".to_string()),
                (my(6), "KILL QUERY 6".to_string())
            ]
        );
    }

    #[test]
    fn listed_holds_the_identity_and_the_background_flag() {
        let p = |id, started, background| ProcessInfo {
            id,
            started,
            user: None,
            host: None,
            database: None,
            application: None,
            state: None,
            wait: None,
            seconds: None,
            transaction_seconds: None,
            query: None,
            idle: false,
            running: false,
            background,
        };
        let listed = Listed::of(&ProcessList {
            processes: vec![p(10, Some(5), false), p(11, Some(6), true), p(12, None, false)],
            truncated: false,
        });
        assert_eq!(listed.background(&pg(10, 5)), Some(false));
        assert_eq!(listed.background(&pg(11, 6)), Some(true));
        assert_eq!(listed.background(&my(12)), Some(false));
        // Another start: another session with the same pid.
        assert_eq!(listed.background(&pg(10, 6)), None);
        assert_eq!(listed.background(&my(10)), None);
        assert_eq!(listed.background(&pg(13, 5)), None);
        assert_eq!(Listed::default().background(&my(12)), None);
    }

    #[test]
    fn server_refusals_are_bounded() {
        assert_eq!(bounded("short"), "short");
        let long = "é".repeat(MAX_ERROR_CHARS + 10);
        let cut = bounded(&long);
        assert_eq!(cut.chars().count(), MAX_ERROR_CHARS + 1);
        assert!(cut.ends_with('…'));
        assert_eq!(bounded(&"x".repeat(MAX_ERROR_CHARS)), "x".repeat(MAX_ERROR_CHARS));
    }

    #[tokio::test]
    async fn an_unsupported_dialect_is_sent_nothing() {
        for d in [Dialect::SqlServer, Dialect::ClickHouse] {
            let s = Scripted::new(d, vec![]);
            assert_eq!(list(&s).await.unwrap_err().kind, ErrorKind::Invalid);
            for action in [KillAction::Query, KillAction::Connection] {
                for targets in [vec![my(1234)], vec![]] {
                    let e = kill(&s, &targets, action, &go()).await.unwrap_err();
                    assert_eq!(e.kind, ErrorKind::Invalid, "{d:?}");
                }
            }
            assert!(s.sent().is_empty(), "{d:?}: {:?}", s.sent());
        }
    }

    #[test]
    fn kill_sql_refuses_out_of_range_ids() {
        for action in [KillAction::Query, KillAction::Connection] {
            for (dialect, target) in [
                (Dialect::Postgres, pg(i32::MAX as u64 + 1, 99)),
                (Dialect::Postgres, pg(u64::MAX, 99)),
                // MySQL reads the id of KILL modulo 2^32: these would stop threads 0 and 7.
                (Dialect::MySql, my(1 << 32)),
                (Dialect::MySql, my((1 << 32) + 7)),
                (Dialect::MySql, my(1 << 53)),
                (Dialect::MySql, my(u64::MAX)),
                // No server process has id 0.
                (Dialect::Postgres, pg(0, 99)),
                (Dialect::MySql, my(0)),
            ] {
                let e = kill_sql(dialect, &target, action).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{dialect:?} {target:?}");
                assert_eq!(e.message, "process id out of range");
            }
        }
    }

    #[tokio::test]
    async fn sqlite_has_no_processes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        std::fs::File::create(&path).unwrap();
        let s = crate::driver::sqlite::connect_sqlite(&path).await.unwrap();
        let e = list(s.as_ref()).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, NO_PROCESSES)
        );
        for action in [KillAction::Query, KillAction::Connection] {
            let e = kill(s.as_ref(), &[my(1)], action, &go()).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, NO_PROCESSES)
            );
            // Even with nothing to kill: the dialect is refused first.
            let e = kill(s.as_ref(), &[], action, &go()).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, NO_PROCESSES)
            );
        }
        s.close().await.unwrap();
    }

    fn result_set(columns: &[&str], rows: Vec<Vec<CellValue>>) -> ResultSet {
        ResultSet {
            columns: columns
                .iter()
                .map(|name| ColumnMeta {
                    name: name.to_string(),
                    type_name: String::new(),
                })
                .collect(),
            rows,
            truncated: false,
        }
    }

    fn txt(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    #[test]
    fn mysql_rows_parse_with_and_without_progress() {
        // MySQL 8.4: no Progress column.
        let mysql = result_set(
            &[
                "Id", "User", "Host", "db", "Command", "Time", "State", "Info",
            ],
            vec![
                vec![
                    CellValue::Int(5),
                    txt("event_scheduler"),
                    txt("localhost"),
                    CellValue::Null,
                    txt("Daemon"),
                    CellValue::Int(4321),
                    txt("Waiting on empty queue"),
                    CellValue::Null,
                ],
                vec![
                    CellValue::Int(41),
                    txt("root"),
                    txt("172.18.0.1:40112"),
                    txt("shop"),
                    txt("Query"),
                    CellValue::Int(12),
                    txt("User sleep"),
                    txt("SELECT SLEEP(30)"),
                ],
                // The list's own session.
                vec![
                    CellValue::Int(42),
                    txt("root"),
                    txt("172.18.0.1:40114"),
                    txt("shop"),
                    txt("Query"),
                    CellValue::Int(0),
                    txt("init"),
                    txt("SHOW FULL PROCESSLIST"),
                ],
                vec![
                    CellValue::Int(43),
                    txt("app"),
                    txt("172.18.0.1:40116"),
                    CellValue::Null,
                    txt("Sleep"),
                    CellValue::Int(7),
                    txt(""),
                    CellValue::Null,
                ],
            ],
        );
        let got = parse_mysql(&mysql, 42);
        assert_eq!(
            got.iter().map(|p| p.id).collect::<Vec<_>>(),
            vec![5, 41, 43]
        );
        assert_eq!(
            got[0],
            ProcessInfo {
                id: 5,
                started: None,
                user: Some("event_scheduler".into()),
                host: Some("localhost".into()),
                database: None,
                application: None,
                state: Some("Daemon".into()),
                wait: Some("Waiting on empty queue".into()),
                seconds: Some(4321),
                transaction_seconds: None,
                query: None,
                idle: false,
                running: true,
                background: true,
            }
        );
        assert_eq!(
            got[1],
            ProcessInfo {
                id: 41,
                started: None,
                user: Some("root".into()),
                host: Some("172.18.0.1:40112".into()),
                database: Some("shop".into()),
                application: None,
                state: Some("Query".into()),
                wait: Some("User sleep".into()),
                seconds: Some(12),
                transaction_seconds: None,
                query: Some("SELECT SLEEP(30)".into()),
                idle: false,
                running: true,
                background: false,
            }
        );
        // `Info` NULL and an empty `State`: no query, no wait; `Sleep` is idle.
        assert_eq!(
            got[2],
            ProcessInfo {
                id: 43,
                started: None,
                user: Some("app".into()),
                host: Some("172.18.0.1:40116".into()),
                database: None,
                application: None,
                state: Some("Sleep".into()),
                wait: None,
                seconds: Some(7),
                transaction_seconds: None,
                query: None,
                idle: true,
                running: false,
                background: false,
            }
        );

        // MariaDB: a Progress column, headers in another case and order, a negative Time,
        // a long statement and a row without a usable id.
        let long = "x".repeat(TEXT_PREVIEW_CHARS + 50);
        let mariadb = result_set(
            &[
                "ID", "USER", "HOST", "DB", "COMMAND", "TIME", "STATE", "PROGRESS", "INFO",
            ],
            vec![
                vec![
                    CellValue::Int(9),
                    txt("root"),
                    txt("localhost"),
                    txt("shop"),
                    txt("Query"),
                    CellValue::Int(-1),
                    CellValue::Null,
                    CellValue::Decimal("0.000".into()),
                    CellValue::LongText {
                        preview: long.clone(),
                        len: 1_000_000,
                    },
                ],
                vec![
                    CellValue::Int(10),
                    txt("root"),
                    txt("localhost"),
                    CellValue::Null,
                    txt("Query"),
                    CellValue::Int(0),
                    CellValue::Null,
                    CellValue::Decimal("0.000".into()),
                    txt("show full processlist"),
                ],
                vec![
                    CellValue::Null,
                    txt("ghost"),
                    txt(""),
                    CellValue::Null,
                    txt("Query"),
                    CellValue::Int(0),
                    CellValue::Null,
                    CellValue::Decimal("0.000".into()),
                    CellValue::Null,
                ],
            ],
        );
        let got = parse_mysql(&mariadb, 10);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].id, 9);
        assert_eq!(got[0].seconds, None);
        assert_eq!(got[0].wait, None);
        // Cut like a cell: never more than TEXT_PREVIEW_CHARS characters on the wire.
        assert_eq!(
            got[0].query.as_ref().unwrap().chars().count(),
            TEXT_PREVIEW_CHARS
        );

        // A result without the expected columns holds no process.
        let odd = result_set(&["a"], vec![vec![CellValue::Int(1)]]);
        assert!(parse_mysql(&odd, 0).is_empty());
    }

    #[test]
    fn mysql_background_threads() {
        for (user, command) in [
            (Some("system user"), Some("Connect")),
            (Some("system user"), Some("Slave_SQL")),
            (Some("event_scheduler"), Some("Daemon")),
            (Some("root"), Some("Daemon")),
            (Some("repl"), Some("Binlog Dump")),
            (Some("repl"), Some("Binlog Dump GTID")),
            (None, Some("Daemon")),
            (Some("system user"), None),
        ] {
            assert!(is_mysql_background(user, command), "{user:?} {command:?}");
        }
        for (user, command) in [
            (Some("root"), Some("Query")),
            (Some("root"), Some("Sleep")),
            (Some("app"), Some("Execute")),
            // Only the exact names: an account merely named like a system thread's is not one.
            (Some("system"), Some("Query")),
            (Some("event_scheduler2"), Some("Query")),
            (None, None),
        ] {
            assert!(!is_mysql_background(user, command), "{user:?} {command:?}");
        }
    }

    #[test]
    fn postgres_rows_parse() {
        let columns = [
            "pid",
            "started",
            "usename",
            "client_addr",
            "client_port",
            "datname",
            "application_name",
            "state",
            "wait_event_type",
            "wait_event",
            "seconds",
            "transaction_seconds",
            "query",
            "backend_type",
        ];
        let rs = result_set(
            &columns,
            vec![
                // A client waiting for a lock, inside a transaction.
                vec![
                    CellValue::Int(101),
                    CellValue::Int(1_765_200_000_123_456),
                    txt("app"),
                    txt("10.0.0.5"),
                    CellValue::Int(51234),
                    txt("shop"),
                    txt("TableMax"),
                    txt("active"),
                    txt("Lock"),
                    txt("transactionid"),
                    CellValue::Int(12),
                    CellValue::Int(30),
                    txt("update t set v = 1"),
                    txt("client backend"),
                ],
                // An idle client on a local socket (client_port -1), no application name.
                vec![
                    CellValue::Int(102),
                    CellValue::Int(1_765_200_000_000_001),
                    txt("postgres"),
                    CellValue::Null,
                    CellValue::Int(-1),
                    txt("shop"),
                    txt(""),
                    txt("idle"),
                    txt("Client"),
                    txt("ClientRead"),
                    CellValue::Int(3),
                    CellValue::Null,
                    txt("select 1"),
                    txt("client backend"),
                ],
                // A background process: no user, database, state or statement.
                vec![
                    CellValue::Int(27),
                    CellValue::Int(1_765_100_000_000_000),
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    txt(""),
                    CellValue::Null,
                    txt("Activity"),
                    txt("CheckpointerMain"),
                    CellValue::Null,
                    CellValue::Null,
                    txt(""),
                    txt("checkpointer"),
                ],
                // IPv6 client; another account's session seen without the right to read it.
                vec![
                    CellValue::Int(103),
                    // Another role's session: its start is hidden too.
                    CellValue::Null,
                    txt("other"),
                    txt("::1"),
                    CellValue::Int(40000),
                    txt("shop"),
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    CellValue::Null,
                    txt("<insufficient privilege>"),
                    txt("client backend"),
                ],
            ],
        );
        let got = parse_postgres(&rs);
        assert_eq!(
            got[0],
            ProcessInfo {
                id: 101,
                started: Some(1_765_200_000_123_456),
                user: Some("app".into()),
                host: Some("10.0.0.5:51234".into()),
                database: Some("shop".into()),
                application: Some("TableMax".into()),
                state: Some("active".into()),
                wait: Some("Lock: transactionid".into()),
                seconds: Some(12),
                transaction_seconds: Some(30),
                query: Some("update t set v = 1".into()),
                idle: false,
                running: true,
                background: false,
            }
        );
        assert_eq!(
            got[1],
            ProcessInfo {
                id: 102,
                started: Some(1_765_200_000_000_001),
                user: Some("postgres".into()),
                host: None,
                database: Some("shop".into()),
                application: None,
                state: Some("idle".into()),
                wait: Some("Client: ClientRead".into()),
                seconds: Some(3),
                transaction_seconds: None,
                query: Some("select 1".into()),
                idle: true,
                running: false,
                background: false,
            }
        );
        assert_eq!(
            got[2],
            ProcessInfo {
                id: 27,
                started: Some(1_765_100_000_000_000),
                user: None,
                host: None,
                database: None,
                application: None,
                state: None,
                wait: Some("Activity: CheckpointerMain".into()),
                seconds: None,
                transaction_seconds: None,
                query: None,
                idle: false,
                running: false,
                background: true,
            }
        );
        assert_eq!(got[3].host.as_deref(), Some("[::1]:40000"));
        assert_eq!(got[3].query.as_deref(), Some("<insufficient privilege>"));
        assert!(!got[3].idle && !got[3].background && !got[3].running);
        assert_eq!(got[3].started, None);
        assert_eq!(got.len(), 4);
        // Idle in a transaction: not idle, and no statement for Kill Query to stop.
        let rs = result_set(
            &["pid", "state"],
            vec![
                vec![CellValue::Int(5), txt("idle in transaction")],
                vec![CellValue::Int(6), txt("fastpath function call")],
            ],
        );
        let got = parse_postgres(&rs);
        assert_eq!((got[0].idle, got[0].running), (false, false));
        assert_eq!((got[1].idle, got[1].running), (false, true));
    }

    /// Every function and relation the PostgreSQL statements name is `pg_catalog.`'s: a
    /// role whose `search_path` puts a writable schema first cannot have a planted
    /// `pg_terminate_backend` (or `left`) run instead. `extract(… FROM …)` is syntax.
    #[test]
    fn postgres_statements_name_the_catalog_explicitly() {
        let target = pg(1234, 99);
        let mut statements = vec![pg_list_sql()];
        for action in [KillAction::Query, KillAction::Connection] {
            statements.push(kill_sql(Dialect::Postgres, &target, action).unwrap());
        }
        for sql in &statements {
            for (i, _) in sql.match_indices('(') {
                let name: String = sql[..i]
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '.')
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                assert!(
                    name.is_empty() || name == "extract" || name.starts_with("pg_catalog."),
                    "{name} in {sql}"
                );
            }
            assert!(sql.contains("FROM pg_catalog.pg_stat_activity "), "{sql}");
            assert!(!sql.contains(" pg_stat_activity"), "{sql}");
        }
    }

    #[test]
    fn list_statements_are_fixed_text() {
        let sql = pg_list_sql();
        assert!(sql.contains("FROM pg_catalog.pg_stat_activity"), "{sql}");
        assert!(sql.contains("pid <> pg_catalog.pg_backend_pid()"), "{sql}");
        // The statement text is cut by the server too.
        assert!(
            sql.contains(&format!("pg_catalog.left(query, {TEXT_PREVIEW_CHARS})")),
            "{sql}"
        );
    }

    /// What the fake server answers to one statement.
    enum Answer {
        Rows(Vec<Vec<CellValue>>),
        Table(&'static [&'static str], Vec<Vec<CellValue>>),
        Done,
        Fail(ErrorKind, &'static str),
        /// A server error with its code.
        Coded(ErrorKind, &'static str, Code),
    }

    /// A session that records every statement it is sent and answers from a script
    /// (first entry whose prefix matches; anything else is a test bug).
    struct Scripted {
        dialect: Dialect,
        script: Vec<(&'static str, Answer)>,
        sent: Mutex<Vec<String>>,
        /// Sets the flag once the statement with this prefix was answered (a cancel that
        /// falls between two statements).
        stop_after: Option<(&'static str, Arc<AtomicBool>)>,
    }

    impl Scripted {
        fn new(dialect: Dialect, script: Vec<(&'static str, Answer)>) -> Self {
            Self {
                dialect,
                script,
                sent: Mutex::new(Vec::new()),
                stop_after: None,
            }
        }

        fn stop_after(mut self, prefix: &'static str, flag: Arc<AtomicBool>) -> Self {
            self.stop_after = Some((prefix, flag));
            self
        }

        fn sent(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }
    }

    struct NoCancel;

    #[async_trait]
    impl Canceller for NoCancel {
        async fn cancel(&self) -> AppResult<()> {
            Ok(())
        }
    }

    fn stub<T>() -> AppResult<T> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }

    #[async_trait]
    impl SessionBase for Scripted {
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
            Arc::new(NoCancel)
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
    impl Session for Scripted {
        fn dialect(&self) -> Dialect {
            self.dialect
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
            let scripted = self
                .script
                .iter()
                .find(|(prefix, _)| sql.starts_with(prefix))
                .map(|(_, a)| a)
                .unwrap_or_else(|| panic!("unscripted statement: {sql}"));
            let answer = match scripted {
                Answer::Rows(rows) => Ok(StatementOutcome {
                    result: Some(result_set(&["v"], rows.clone())),
                    rows_affected: None,
                    elapsed_ms: 0,
                    more: Vec::new(),
                    sets_dropped: 0,
                }),
                Answer::Table(columns, rows) => Ok(StatementOutcome {
                    result: Some(result_set(columns, rows.clone())),
                    rows_affected: None,
                    elapsed_ms: 0,
                    more: Vec::new(),
                    sets_dropped: 0,
                }),
                Answer::Done => Ok(StatementOutcome {
                    result: None,
                    rows_affected: Some(0),
                    elapsed_ms: 0,
                    more: Vec::new(),
                    sets_dropped: 0,
                }),
                Answer::Fail(kind, message) => Err(AppError::new(*kind, *message)),
                Answer::Coded(kind, message, code) => Err(match code {
                    Code::Sqlstate(state) => AppError::new(*kind, *message).with_sqlstate(*state),
                    // MySQL / MariaDB: their number, and the SQLSTATE they send with it.
                    Code::Mysql(n) => AppError::new(*kind, *message)
                        .with_code(*n)
                        .with_sqlstate("HY000"),
                }),
            };
            if let Some((prefix, flag)) = &self.stop_after
                && sql.starts_with(prefix)
            {
                flag.store(true, SeqCst);
            }
            answer
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            stub()
        }
    }

    fn one(v: CellValue) -> Answer {
        Answer::Rows(vec![vec![v]])
    }

    fn outcome(id: u64, sql: &str, kind: KillOutcomeKind, error: Option<&str>) -> KillOutcome {
        KillOutcome {
            id,
            sql: sql.into(),
            kind,
            error: error.map(String::from),
        }
    }

    /// The code a server gives with an error, as the drivers keep it in `AppError`.
    enum Code {
        Sqlstate(&'static str),
        Mysql(u16),
    }

    fn coded(kind: ErrorKind, message: &'static str, code: Code) -> Answer {
        Answer::Coded(kind, message, code)
    }

    #[tokio::test]
    async fn own_connection_is_refused_and_nothing_is_sent_for_it() {
        let terminate = pg_sql("pg_catalog.pg_terminate_backend", 78);
        let pg_s = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_catalog.pg_backend_pid()", one(CellValue::Int(77))),
                (
                    "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 78 ",
                    one(CellValue::Bool(true)),
                ),
            ],
        );
        let got = kill(&pg_s, &[pg(77, 99), pg(78, 99)], KillAction::Connection, &go())
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(
                    77,
                    &pg_sql("pg_catalog.pg_terminate_backend", 77),
                    NotSent,
                    Some(OWN_CONNECTION)
                ),
                outcome(78, &terminate, Killed, None),
            ]
        );
        // The session's id is read once; no statement names it.
        assert_eq!(pg_s.sent(), vec!["SELECT pg_catalog.pg_backend_pid()".to_string(), terminate]);

        let my_s = Scripted::new(
            Dialect::MySql,
            vec![("SELECT CONNECTION_ID()", one(CellValue::Int(9)))],
        );
        let got = kill(&my_s, &[my(9)], KillAction::Query, &go()).await.unwrap();
        assert_eq!(
            got,
            vec![outcome(9, "KILL QUERY 9", NotSent, Some(OWN_CONNECTION))]
        );
        assert_eq!(my_s.sent(), vec!["SELECT CONNECTION_ID()"]);
    }

    /// The confirmation shows `kill_sql`'s text and the interface compares it with each
    /// outcome: what `kill` reports, and what it sends, is that text byte for byte.
    #[tokio::test]
    async fn kill_reports_and_sends_exactly_the_kill_sql_text() {
        fn pg_target(id: u64) -> KillTarget {
            pg(id, 1_765_200_000_000_000 + id)
        }
        type Case = (Dialect, &'static str, u64, fn(u64) -> KillTarget);
        let cases: [Case; 2] = [
            (
                Dialect::Postgres,
                "SELECT pg_catalog.pg_backend_pid()",
                i32::MAX as u64,
                pg_target,
            ),
            (Dialect::MySql, "SELECT CONNECTION_ID()", u32::MAX as u64, my),
        ];
        for (dialect, own_sql, max, target) in cases {
            for action in [KillAction::Query, KillAction::Connection] {
                // Its own id (7) in the middle: reported with the same text, never sent.
                let targets: Vec<KillTarget> =
                    [1, 10, 7, 1234, 100, max].into_iter().map(target).collect();
                let (answer, prefix) = match dialect {
                    Dialect::Postgres => (one(CellValue::Bool(true)), "SELECT pg_"),
                    _ => (Answer::Done, "KILL "),
                };
                let s = Scripted::new(
                    dialect,
                    vec![(own_sql, one(CellValue::Int(7))), (prefix, answer)],
                );
                let got = kill(&s, &targets, action, &go()).await.unwrap();
                let shown: Vec<String> = targets
                    .iter()
                    .map(|t| kill_sql(dialect, t, action).unwrap())
                    .collect();
                assert_eq!(got.len(), targets.len());
                for ((outcome, t), shown) in got.iter().zip(&targets).zip(&shown) {
                    assert_eq!(outcome.id, t.id);
                    assert_eq!(outcome.sql.as_bytes(), shown.as_bytes(), "{dialect:?} {t:?}");
                    let error = (t.id == 7).then(|| OWN_CONNECTION.to_string());
                    assert_eq!(outcome.error, error, "{dialect:?} {t:?}");
                }
                let sent: Vec<String> = targets
                    .iter()
                    .zip(&shown)
                    .filter(|(t, _)| t.id != 7)
                    .map(|(_, sql)| sql.clone())
                    .collect();
                assert_eq!(s.sent()[0], own_sql);
                assert_eq!(s.sent()[1..], sent[..], "{dialect:?}");
            }
        }

        // A refused, an unknown and an unsent target keep the text too.
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(7))),
                (
                    "KILL CONNECTION 10",
                    Answer::Fail(ErrorKind::NotFound, "Unknown thread id: 10"),
                ),
                (
                    "KILL CONNECTION 11",
                    Answer::Fail(ErrorKind::Cancelled, "query cancelled"),
                ),
            ],
        );
        let got = kill(&my_s, &[my(10), my(11), my(12)], KillAction::Connection, &go())
            .await
            .unwrap();
        for outcome in &got {
            let shown = kill_sql(Dialect::MySql, &my(outcome.id), KillAction::Connection).unwrap();
            assert_eq!(outcome.sql.as_bytes(), shown.as_bytes());
            assert!(outcome.error.is_some());
            assert_ne!(outcome.kind, Killed);
        }
    }

    /// The texts a caller may show as they are; `KillOutcome::kind` is what it branches on.
    #[test]
    fn kill_outcome_texts_are_fixed() {
        assert_eq!(OWN_CONNECTION, "this is the process list's own connection");
        assert_eq!(NO_SUCH_PROCESS, "no such process (it may have ended)");
        assert_eq!(
            NOT_A_SESSION,
            "not a client session: the server does not signal this process"
        );
        assert_eq!(
            CANCELLED_IN_FLIGHT,
            "cancelled: this kill may have reached the server"
        );
        assert_eq!(NOT_SENT, "not sent: the kill was cancelled");
        assert_eq!(
            LOST_IN_FLIGHT,
            "the connection was lost: this kill may have reached the server"
        );
        assert_eq!(NOT_SENT_LOST, "not sent: the connection was lost");
        assert_eq!(
            NOT_LISTED,
            "not sent: it is not in the last process list read on this connection"
        );
    }

    #[tokio::test]
    async fn each_kill_is_reported_on_its_own() {
        let cancel = |id| pg_sql("pg_catalog.pg_cancel_backend", id);
        // Scripted by prefix: "… WHERE pid = 10 " never matches pid 100.
        let pid = |id: u64| -> &'static str {
            Box::leak(
                format!("SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = {id} ")
                    .into_boxed_str(),
            )
        };
        let pg_s = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_catalog.pg_backend_pid()", one(CellValue::Int(1))),
                (pid(10), one(CellValue::Bool(false))),
                // After a `false`, one read tells a gone process (10) from one that is
                // still listed and never signalled (15, the checkpointer for instance).
                (
                    "SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity WHERE pid = 10 AND",
                    one(CellValue::Int(0)),
                ),
                (
                    "SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity WHERE pid = 15 AND",
                    one(CellValue::Int(1)),
                ),
                (
                    pid(11),
                    coded(
                        ErrorKind::Query,
                        "permission denied to cancel query",
                        Code::Sqlstate("42501"),
                    ),
                ),
                (pid(12), one(CellValue::Bool(true))),
                (pid(13), one(CellValue::Null)),
                // The same booleans, untyped.
                (pid(14), one(txt("t"))),
                (pid(15), one(txt("f"))),
                (pid(16), one(txt("true"))),
                // No row: the pid is gone or is another session's now (another start).
                (pid(17), Answer::Rows(vec![])),
                (
                    pid(18),
                    coded(
                        ErrorKind::Query,
                        "division by zero",
                        Code::Sqlstate("22012"),
                    ),
                ),
            ],
        );
        let targets: Vec<KillTarget> = (10..=18).map(|id| pg(id, 99)).collect();
        let got = kill(&pg_s, &targets, KillAction::Query, &go())
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, &cancel(10), NotFound, Some(NO_SUCH_PROCESS)),
                outcome(
                    11,
                    &cancel(11),
                    NotPermitted,
                    Some("permission denied to cancel query")
                ),
                outcome(12, &cancel(12), Killed, None),
                outcome(
                    13,
                    &cancel(13),
                    Failed,
                    Some("unexpected answer from the server")
                ),
                outcome(14, &cancel(14), Killed, None),
                outcome(15, &cancel(15), NotAClient, Some(NOT_A_SESSION)),
                outcome(
                    16,
                    &cancel(16),
                    Failed,
                    Some("unexpected answer from the server")
                ),
                outcome(17, &cancel(17), NotFound, Some(NO_SUCH_PROCESS)),
                outcome(18, &cancel(18), Failed, Some("division by zero")),
            ]
        );
        // The read after a `false` checks the same identity.
        assert!(pg_s.sent().contains(&format!(
            "SELECT pg_catalog.count(*) FROM pg_catalog.pg_stat_activity WHERE pid = 10 AND {PG_STARTED} = 99"
        )));

        let long: &'static str = Box::leak("y".repeat(MAX_ERROR_CHARS * 2).into_boxed_str());
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                (
                    // Error 1094 as the driver hands it over, in the server's language.
                    "KILL CONNECTION 10",
                    coded(
                        ErrorKind::NotFound,
                        "Numéro de thread inconnu: 10",
                        Code::Mysql(1094),
                    ),
                ),
                (
                    // 1095 in another language: told by its code.
                    "KILL CONNECTION 11",
                    coded(
                        ErrorKind::Query,
                        "Vous n'êtes pas propriétaire du processus 11",
                        Code::Mysql(1095),
                    ),
                ),
                ("KILL CONNECTION 12", Answer::Done),
                ("KILL CONNECTION 13", Answer::Fail(ErrorKind::Query, "")),
                (
                    "KILL CONNECTION 14",
                    coded(
                        ErrorKind::Query,
                        "Access denied; you need (at least one of) the SUPER privilege(s)",
                        Code::Mysql(1227),
                    ),
                ),
                (
                    "KILL CONNECTION 15",
                    coded(ErrorKind::Query, long, Code::Mysql(1105)),
                ),
            ],
        );
        let targets: Vec<KillTarget> = (10..=15).map(my).collect();
        let got = kill(&my_s, &targets, KillAction::Connection, &go())
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL CONNECTION 10", NotFound, Some(NO_SUCH_PROCESS)),
                outcome(
                    11,
                    "KILL CONNECTION 11",
                    NotPermitted,
                    Some("Vous n'êtes pas propriétaire du processus 11")
                ),
                outcome(12, "KILL CONNECTION 12", Killed, None),
                outcome(
                    13,
                    "KILL CONNECTION 13",
                    Failed,
                    Some("the server refused the statement")
                ),
                outcome(
                    14,
                    "KILL CONNECTION 14",
                    NotPermitted,
                    Some("Access denied; you need (at least one of) the SUPER privilege(s)")
                ),
                outcome(15, "KILL CONNECTION 15", Failed, Some(&bounded(long))),
            ]
        );
        // A privilege refusal without its code is not guessed from its wording.
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                (
                    "KILL QUERY 10",
                    Answer::Fail(ErrorKind::Query, "You are not owner of thread 10"),
                ),
            ],
        );
        let got = kill(&my_s, &[my(10)], KillAction::Query, &go()).await.unwrap();
        assert_eq!(got[0].kind, Failed);
    }

    #[tokio::test]
    async fn an_invalid_target_refuses_the_whole_request_before_anything_is_sent() {
        for targets in [
            vec![pg(10, 99), pg(i32::MAX as u64 + 1, 99), pg(11, 99)],
            // No start: a PostgreSQL pid alone does not say which session it is.
            vec![pg(10, 99), my(11)],
            // Nothing to kill.
            vec![],
            // Twice the same pid, two sessions.
            vec![pg(10, 99), pg(10, 98)],
        ] {
            let pg_s = Scripted::new(Dialect::Postgres, vec![]);
            let e = kill(&pg_s, &targets, KillAction::Connection, &go())
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{targets:?}");
            assert!(pg_s.sent().is_empty(), "{:?}", pg_s.sent());
        }
        let my_s = Scripted::new(Dialect::MySql, vec![]);
        let e = kill(&my_s, &[my(10), pg(11, 99)], KillAction::Query, &go())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(my_s.sent().is_empty());
    }

    #[tokio::test]
    async fn duplicate_targets_are_killed_once() {
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                ("KILL QUERY ", Answer::Done),
            ],
        );
        let got = kill(&my_s, &[my(10), my(11), my(10)], KillAction::Query, &go())
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL QUERY 10", Killed, None),
                outcome(11, "KILL QUERY 11", Killed, None),
            ]
        );
        assert_eq!(
            my_s.sent(),
            vec!["SELECT CONNECTION_ID()", "KILL QUERY 10", "KILL QUERY 11"]
        );
    }

    #[tokio::test]
    async fn an_unreadable_own_id_fails_closed() {
        for answer in [
            one(CellValue::Null),
            Answer::Rows(vec![]),
            Answer::Done,
            Answer::Fail(ErrorKind::Query, "boom"),
        ] {
            let my_s = Scripted::new(Dialect::MySql, vec![("SELECT CONNECTION_ID()", answer)]);
            let e = kill(&my_s, &[my(10)], KillAction::Connection, &go())
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Query);
            assert_eq!(my_s.sent(), vec!["SELECT CONNECTION_ID()"]);
        }
    }

    /// The history is written from the outcomes: a kill that was sent keeps its outcome
    /// when the list session dies after it.
    #[tokio::test]
    async fn a_lost_list_session_keeps_every_outcome() {
        let cancel = |id| pg_sql("pg_catalog.pg_cancel_backend", id);
        let pg_s = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_catalog.pg_backend_pid()", one(CellValue::Int(1))),
                (
                    "SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 10 ",
                    one(CellValue::Bool(true)),
                ),
                (
                    "SELECT pg_catalog.pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 11 ",
                    Answer::Fail(ErrorKind::ConnectionLost, "connection lost"),
                ),
            ],
        );
        // 1 is the session itself: after the loss it is "not sent" like the others.
        let targets = [pg(10, 99), pg(11, 99), pg(12, 99), pg(1, 99)];
        let got = kill(&pg_s, &targets, KillAction::Query, &go())
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, &cancel(10), Killed, None),
                outcome(11, &cancel(11), Lost, Some(LOST_IN_FLIGHT)),
                outcome(12, &cancel(12), NotSent, Some(NOT_SENT_LOST)),
                outcome(1, &cancel(1), NotSent, Some(NOT_SENT_LOST)),
            ]
        );
        // Three statements: nothing is sent after the loss.
        assert_eq!(
            pg_s.sent(),
            vec!["SELECT pg_catalog.pg_backend_pid()".to_string(), cancel(10), cancel(11)]
        );

        // Lost before the first kill: nothing was sent, the call itself fails.
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![(
                "SELECT CONNECTION_ID()",
                Answer::Fail(ErrorKind::ConnectionLost, "connection lost"),
            )],
        );
        let e = kill(&my_s, &[my(10), my(11)], KillAction::Connection, &go())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        assert_eq!(my_s.sent(), vec!["SELECT CONNECTION_ID()"]);
    }

    /// MySQL would read 7 + 2^32 as 7: the statement shown would name one thread and stop
    /// another, here the list session itself.
    #[tokio::test]
    async fn an_id_mysql_would_wrap_is_refused_before_anything_is_sent() {
        let own = 7u64;
        for action in [KillAction::Query, KillAction::Connection] {
            for targets in [vec![my(own + (1 << 32))], vec![my(10), my(own + (1 << 32))]] {
                let my_s = Scripted::new(
                    Dialect::MySql,
                    vec![
                        ("SELECT CONNECTION_ID()", one(CellValue::Int(7))),
                        ("KILL ", Answer::Done),
                    ],
                );
                let e = kill(&my_s, &targets, action, &go()).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert!(my_s.sent().is_empty(), "{:?}", my_s.sent());
            }
        }
    }

    /// PostgreSQL answered `false`; the read that follows is cancelled or loses the
    /// connection: the target keeps its answer and the run ends there.
    #[tokio::test]
    async fn the_read_after_an_unsignalled_pid_can_end_the_run() {
        let terminate = |id| pg_sql("pg_catalog.pg_terminate_backend", id);
        for (kind, rest) in [
            (ErrorKind::ConnectionLost, Some(NOT_SENT_LOST)),
            (ErrorKind::Cancelled, Some(NOT_SENT)),
            (ErrorKind::Query, None),
        ] {
            let pg_s = Scripted::new(
                Dialect::Postgres,
                vec![
                    ("SELECT pg_catalog.pg_backend_pid()", one(CellValue::Int(1))),
                    (
                        "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 10 ",
                        one(CellValue::Bool(false)),
                    ),
                    ("SELECT pg_catalog.count(*)", Answer::Fail(kind, "boom")),
                    (
                        "SELECT pg_catalog.pg_terminate_backend(pid) FROM pg_catalog.pg_stat_activity WHERE pid = 11 ",
                        one(CellValue::Bool(true)),
                    ),
                ],
            );
            let got = kill(&pg_s, &[pg(10, 99), pg(11, 99)], KillAction::Connection, &go())
                .await
                .unwrap();
            let second = match rest {
                Some(text) => outcome(11, &terminate(11), NotSent, Some(text)),
                None => outcome(11, &terminate(11), Killed, None),
            };
            assert_eq!(
                got,
                vec![
                    outcome(10, &terminate(10), NotFound, Some(NO_SUCH_PROCESS)),
                    second
                ],
                "{kind:?}"
            );
            assert_eq!(pg_s.sent().len(), if rest.is_some() { 3 } else { 4 });
        }
    }

    #[tokio::test]
    async fn a_cancel_stops_the_remaining_kills() {
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                ("KILL QUERY 10", Answer::Done),
                (
                    "KILL QUERY 11",
                    Answer::Fail(ErrorKind::Cancelled, "query cancelled"),
                ),
            ],
        );
        let got = kill(
            &my_s,
            &[my(10), my(11), my(12), my(13)],
            KillAction::Query,
            &go(),
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL QUERY 10", Killed, None),
                outcome(11, "KILL QUERY 11", Lost, Some(CANCELLED_IN_FLIGHT)),
                outcome(12, "KILL QUERY 12", NotSent, Some(NOT_SENT)),
                outcome(13, "KILL QUERY 13", NotSent, Some(NOT_SENT)),
            ]
        );
        assert_eq!(
            my_s.sent(),
            vec!["SELECT CONNECTION_ID()", "KILL QUERY 10", "KILL QUERY 11"]
        );
    }

    /// The caller's stop flag (its batch cancel) is read before each statement: a cancel
    /// that fell between two kills sends nothing more, even when no statement saw it.
    #[tokio::test]
    async fn the_stop_flag_is_read_before_each_kill() {
        let stop = Arc::new(AtomicBool::new(false));
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                ("KILL QUERY ", Answer::Done),
            ],
        )
        .stop_after("KILL QUERY 10", stop.clone());
        let got = kill(&my_s, &[my(10), my(11), my(12)], KillAction::Query, &stop)
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL QUERY 10", Killed, None),
                outcome(11, "KILL QUERY 11", NotSent, Some(NOT_SENT)),
                outcome(12, "KILL QUERY 12", NotSent, Some(NOT_SENT)),
            ]
        );
        assert_eq!(my_s.sent(), vec!["SELECT CONNECTION_ID()", "KILL QUERY 10"]);
        // Set before the first kill: the session's id is read, nothing is killed.
        let my_s = Scripted::new(
            Dialect::MySql,
            vec![("SELECT CONNECTION_ID()", one(CellValue::Int(1)))],
        );
        let got = kill(&my_s, &[my(10)], KillAction::Query, &AtomicBool::new(true))
            .await
            .unwrap();
        assert_eq!(got, vec![outcome(10, "KILL QUERY 10", NotSent, Some(NOT_SENT))]);
    }

    #[tokio::test]
    async fn list_reads_its_own_id_then_the_process_list() {
        let my = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(2))),
                (
                    "SHOW FULL PROCESSLIST",
                    Answer::Table(
                        &["Id", "User", "Command"],
                        vec![
                            vec![CellValue::Int(1), txt("app"), txt("Sleep")],
                            vec![CellValue::Int(2), txt("root"), txt("Query")],
                        ],
                    ),
                ),
            ],
        );
        let got = list(&my).await.unwrap();
        assert!(!got.truncated);
        assert_eq!(got.processes.len(), 1, "{got:?}");
        assert_eq!((got.processes[0].id, got.processes[0].idle), (1, true));
        assert_eq!(
            my.sent(),
            vec!["SELECT CONNECTION_ID()", "SHOW FULL PROCESSLIST"]
        );

        // A statement without a result set is an error, not an empty list.
        let pg = Scripted::new(Dialect::Postgres, vec![("SELECT pid", Answer::Done)]);
        assert_eq!(list(&pg).await.unwrap_err().kind, ErrorKind::Query);
    }
}
