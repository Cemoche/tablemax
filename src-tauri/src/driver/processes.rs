//! Server processes (Process List): the list (PostgreSQL `pg_stat_activity`, MySQL /
//! MariaDB `SHOW FULL PROCESSLIST`), the kill actions and their wire types. Everything
//! goes through the public `Session` trait and runs on a dedicated SQL session, never the
//! browse connection.
//!
//! Rules of this module:
//! - A process id is a `u64` from the wire to the statement text: `kill_sql` formats the
//!   integer, nothing else is ever spliced into a statement.
//! - The session that lists is not in its own list and cannot be a kill target.
//! - The statement text of a process is other users' data: it is cut like a cell
//!   (`TEXT_PREVIEW_CHARS`), never logged and never put into an error message.
//! - Callers guard the kills (safe mode, confirmation): `kill` runs its statements itself,
//!   they do not go through `safety::classify`.
//! - `KillOutcome::sql` is the very `String` `kill_sql` returns for that id and action,
//!   and the one that is sent: a caller that showed `kill_sql`'s text for confirmation can
//!   compare the two byte for byte.
//! - `KillOutcome::error` is text without a kind. `OWN_CONNECTION`, `NO_SUCH_PROCESS` and
//!   `NOT_SENT` are fixed texts a caller may compare exactly; anything else is the server's
//!   own refusal (a missing privilege, for instance), which `AppError` hands over as text
//!   only (no error code).
//! - A target is an id alone: the list does not carry when a session started, so an id
//!   the server gave to a new session between the list and the kill cannot be told apart.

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
    /// `SELECT pg_cancel_backend(<id>)`, `KILL QUERY <id>`.
    Query,
    /// `SELECT pg_terminate_backend(<id>)`, `KILL CONNECTION <id>`.
    Connection,
}

/// The result of one kill: the exact statement sent (or that would have been) and its error.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillOutcome {
    pub id: u64,
    pub sql: String,
    /// `None`: the signal was sent / the thread was killed.
    pub error: Option<String>,
}

/// `KillOutcome::error` of a target that is the session running the kills.
pub const OWN_CONNECTION: &str = "this is the process list's own connection";
/// `KillOutcome::error` of a target the server does not know (any more).
pub const NO_SUCH_PROCESS: &str = "no such process (it may have ended)";
/// `KillOutcome::error` of the targets after a cancelled kill: nothing was sent for them.
pub const NOT_SENT: &str = "not sent: the kill was cancelled";

/// Why a dialect without a process list here is refused (step 1 covers PostgreSQL, MySQL
/// and MariaDB): nothing is ever sent to such a session.
fn unsupported(dialect: Dialect) -> AppError {
    let message = match dialect {
        Dialect::Sqlite => NO_PROCESSES,
        _ => "the Process List does not support this server",
    };
    AppError::new(ErrorKind::Invalid, message)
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
        Dialect::Sqlite | Dialect::SqlServer => Err(unsupported(s.dialect())),
    }
}

/// The statement that stops process `id`: fixed text around the integer. `Invalid` for an
/// id no server process can have (0, above `i32::MAX` on PostgreSQL, above 2^53 − 1
/// anywhere: the frontend could not have read it exactly) and for a dialect without a
/// process list here (SQLite, SQL Server).
pub fn kill_sql(dialect: Dialect, id: u64, action: KillAction) -> AppResult<String> {
    // One arm per dialect, no catch-all: a dialect added later gets no `KILL` by accident.
    let (max, sql) = match (dialect, action) {
        (Dialect::Postgres, KillAction::Query) => {
            (i32::MAX as u64, format!("SELECT pg_cancel_backend({id})"))
        }
        (Dialect::Postgres, KillAction::Connection) => (
            i32::MAX as u64,
            format!("SELECT pg_terminate_backend({id})"),
        ),
        (Dialect::MySql, KillAction::Query) => (JS_MAX_SAFE_INTEGER, format!("KILL QUERY {id}")),
        (Dialect::MySql, KillAction::Connection) => {
            (JS_MAX_SAFE_INTEGER, format!("KILL CONNECTION {id}"))
        }
        (Dialect::Sqlite | Dialect::SqlServer, _) => return Err(unsupported(dialect)),
    };
    if id == 0 || id > max {
        return Err(AppError::new(ErrorKind::Invalid, "process id out of range"));
    }
    Ok(sql)
}

/// Stops each process of `ids`, one statement per id, and says what happened to each: a
/// kill that fails (unknown id, no privilege) does not stop the next ones.
///
/// Every id is checked before anything is sent (`Invalid` for the whole request, as
/// `kill_sql`), and the session's own id is read once: a target that is `s` itself gets
/// `OWN_CONNECTION` and no statement. `Err` otherwise only when `s` cannot say who it is
/// or loses its connection (`ConnectionLost`; the kills already sent stay sent). A cancel
/// of `s` during a kill ends the run: the remaining targets get `NOT_SENT`.
pub async fn kill(s: &dyn Session, ids: &[u64], action: KillAction) -> AppResult<Vec<KillOutcome>> {
    let dialect = s.dialect();
    if !matches!(dialect, Dialect::Postgres | Dialect::MySql) {
        return Err(unsupported(dialect));
    }
    let statements = ids
        .iter()
        .map(|&id| kill_sql(dialect, id, action))
        .collect::<AppResult<Vec<String>>>()?;
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let own = own_id(s).await?;
    let mut out = Vec::with_capacity(statements.len());
    let mut cancelled = false;
    for (&id, sql) in ids.iter().zip(statements) {
        let error = if cancelled {
            Some(NOT_SENT.to_string())
        } else if id == own {
            Some(OWN_CONNECTION.to_string())
        } else {
            match s.execute(&sql).await {
                Ok(answer) => kill_answer(dialect, &answer),
                Err(e) if e.kind == ErrorKind::ConnectionLost => return Err(e),
                Err(e) => {
                    cancelled = e.kind == ErrorKind::Cancelled;
                    Some(kill_error(dialect, e))
                }
            }
        };
        out.push(KillOutcome { id, sql, error });
    }
    Ok(out)
}

/// What the server's answer to a kill statement means (`None`: done).
fn kill_answer(dialect: Dialect, answer: &StatementOutcome) -> Option<String> {
    if dialect == Dialect::MySql {
        // `KILL` answers OK or an error.
        return None;
    }
    // `pg_cancel_backend` / `pg_terminate_backend`: true once the signal is sent, false
    // (with a warning) when the pid is not a backend.
    let sent = answer
        .result
        .as_ref()
        .and_then(|rs| rs.rows.first())
        .and_then(|row| row.first());
    // The driver hands the boolean over untyped (`t` / `f`) when it could not describe
    // the statement first: a signal that was sent must not read as a failure.
    let sent = match sent {
        Some(CellValue::Bool(sent)) => Some(*sent),
        Some(CellValue::Text(text)) if text == "t" => Some(true),
        Some(CellValue::Text(text)) if text == "f" => Some(false),
        _ => None,
    };
    match sent {
        Some(true) => None,
        Some(false) => Some(NO_SUCH_PROCESS.to_string()),
        None => Some("unexpected answer from the server".to_string()),
    }
}

/// The message of a refused kill. It is the server's, about the kill statement itself
/// (an id, a privilege), except for an id MySQL / MariaDB do not know (error 1094).
fn kill_error(dialect: Dialect, e: AppError) -> String {
    // `Session` errors carry the server's message, not its code: 1094 is recognised by
    // its (English) text; a server with other `lc_messages` keeps its own wording.
    if dialect == Dialect::MySql && e.message.starts_with("Unknown thread id") {
        NO_SUCH_PROCESS.to_string()
    } else if e.message.is_empty() {
        "the server refused the statement".to_string()
    } else {
        e.message
    }
}

/// The process id of `s` itself.
async fn own_id(s: &dyn Session) -> AppResult<u64> {
    let sql = match s.dialect() {
        Dialect::Postgres => "SELECT pg_backend_pid()",
        Dialect::MySql => "SELECT CONNECTION_ID()",
        Dialect::Sqlite | Dialect::SqlServer => return Err(unsupported(s.dialect())),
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
/// statement text is cut by the server too.
fn pg_list_sql() -> String {
    format!(
        "SELECT pid, usename, host(client_addr) AS client_addr, client_port, datname, \
         application_name, state, wait_event_type, wait_event, \
         floor(extract(epoch FROM clock_timestamp() - \
         CASE WHEN state = 'active' THEN query_start ELSE state_change END))::bigint AS seconds, \
         floor(extract(epoch FROM clock_timestamp() - xact_start))::bigint AS transaction_seconds, \
         left(query, {TEXT_PREVIEW_CHARS}) AS query, backend_type \
         FROM pg_stat_activity WHERE pid <> pg_backend_pid() ORDER BY pid"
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
                user: r.text("usename"),
                host,
                database: r.text("datname"),
                application: r.text("application_name"),
                wait,
                seconds: r.uint("seconds"),
                transaction_seconds: r.uint("transaction_seconds"),
                query: r.text("query"),
                idle: state.as_deref() == Some("idle"),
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
                host: r.text("host"),
                database: r.text("db"),
                application: None,
                wait: r.text("state"),
                seconds: r.uint("time"),
                transaction_seconds: None,
                query: r.text("info"),
                idle: command.as_deref() == Some("Sleep"),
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
            background: false,
        };
        let list = ProcessList {
            processes: vec![p],
            truncated: true,
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            serde_json::json!({"processes": [{"id": 1234, "user": "app",
                "host": "10.0.0.5:51234", "database": "shop", "application": "TableMax",
                "state": "active", "wait": "Lock: relation", "seconds": 12,
                "transactionSeconds": 30, "query": "select pg_sleep(30)", "idle": false,
                "background": false}], "truncated": true})
        );
        let bare = ProcessInfo {
            id: 7,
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
            background: true,
        };
        assert_eq!(
            serde_json::to_value(&bare).unwrap(),
            serde_json::json!({"id": 7, "user": null, "host": null, "database": null,
                "application": null, "state": null, "wait": null, "seconds": null,
                "transactionSeconds": null, "query": null, "idle": true, "background": true})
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
                error: Some("no such process (it may have ended)".into()),
            })
            .unwrap(),
            serde_json::json!({"id": 1234, "sql": "KILL QUERY 1234",
                "error": "no such process (it may have ended)"})
        );
        assert_eq!(NO_PROCESSES, "SQLite has no server processes");
    }

    #[test]
    fn kill_sql_per_dialect_and_action() {
        let sql = |d, a| kill_sql(d, 1234, a).unwrap();
        assert_eq!(
            sql(Dialect::Postgres, KillAction::Query),
            "SELECT pg_cancel_backend(1234)"
        );
        assert_eq!(
            sql(Dialect::Postgres, KillAction::Connection),
            "SELECT pg_terminate_backend(1234)"
        );
        assert_eq!(sql(Dialect::MySql, KillAction::Query), "KILL QUERY 1234");
        assert_eq!(
            sql(Dialect::MySql, KillAction::Connection),
            "KILL CONNECTION 1234"
        );
        // The largest ids each engine accepts.
        assert_eq!(
            kill_sql(Dialect::Postgres, i32::MAX as u64, KillAction::Query).unwrap(),
            "SELECT pg_cancel_backend(2147483647)"
        );
        assert_eq!(
            kill_sql(Dialect::MySql, JS_MAX_SAFE_INTEGER, KillAction::Connection).unwrap(),
            "KILL CONNECTION 9007199254740991"
        );
        for action in [KillAction::Query, KillAction::Connection] {
            let e = kill_sql(Dialect::Sqlite, 1234, action).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, NO_PROCESSES)
            );
            // Not a `KILL` by default: SQL Server is not part of the Process List.
            let e = kill_sql(Dialect::SqlServer, 1234, action).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
        }
    }

    #[tokio::test]
    async fn an_unsupported_dialect_is_sent_nothing() {
        let s = Scripted::new(Dialect::SqlServer, vec![]);
        assert_eq!(list(&s).await.unwrap_err().kind, ErrorKind::Invalid);
        for action in [KillAction::Query, KillAction::Connection] {
            for ids in [vec![1234], vec![]] {
                let e = kill(&s, &ids, action).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid);
            }
        }
        assert!(s.sent().is_empty(), "{:?}", s.sent());
    }

    #[test]
    fn kill_sql_refuses_out_of_range_ids() {
        for action in [KillAction::Query, KillAction::Connection] {
            for (dialect, id) in [
                (Dialect::Postgres, i32::MAX as u64 + 1),
                (Dialect::Postgres, u64::MAX),
                (Dialect::MySql, 1 << 53),
                (Dialect::MySql, u64::MAX),
                // No server process has id 0.
                (Dialect::Postgres, 0),
                (Dialect::MySql, 0),
            ] {
                let e = kill_sql(dialect, id, action).unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{dialect:?} {id}");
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
            let e = kill(s.as_ref(), &[1], action).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, NO_PROCESSES)
            );
            // Even with nothing to kill: the dialect is refused first.
            let e = kill(s.as_ref(), &[], action).await.unwrap_err();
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
                background: true,
            }
        );
        assert_eq!(
            got[1],
            ProcessInfo {
                id: 41,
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
                background: false,
            }
        );
        // `Info` NULL and an empty `State`: no query, no wait; `Sleep` is idle.
        assert_eq!(
            got[2],
            ProcessInfo {
                id: 43,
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
                background: false,
            }
        );
        assert_eq!(
            got[1],
            ProcessInfo {
                id: 102,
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
                background: false,
            }
        );
        assert_eq!(
            got[2],
            ProcessInfo {
                id: 27,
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
                background: true,
            }
        );
        assert_eq!(got[3].host.as_deref(), Some("[::1]:40000"));
        assert_eq!(got[3].query.as_deref(), Some("<insufficient privilege>"));
        assert!(!got[3].idle && !got[3].background);
        assert_eq!(got.len(), 4);
    }

    #[test]
    fn list_statements_are_fixed_text() {
        let sql = pg_list_sql();
        assert!(sql.contains("FROM pg_stat_activity"), "{sql}");
        assert!(sql.contains("pid <> pg_backend_pid()"), "{sql}");
        // The statement text is cut by the server too.
        assert!(
            sql.contains(&format!("left(query, {TEXT_PREVIEW_CHARS})")),
            "{sql}"
        );
    }

    /// What the fake server answers to one statement.
    enum Answer {
        Rows(Vec<Vec<CellValue>>),
        Table(&'static [&'static str], Vec<Vec<CellValue>>),
        Done,
        Fail(ErrorKind, &'static str),
    }

    /// A session that records every statement it is sent and answers from a script
    /// (first entry whose prefix matches; anything else is a test bug).
    struct Scripted {
        dialect: Dialect,
        script: Vec<(&'static str, Answer)>,
        sent: Mutex<Vec<String>>,
    }

    impl Scripted {
        fn new(dialect: Dialect, script: Vec<(&'static str, Answer)>) -> Self {
            Self {
                dialect,
                script,
                sent: Mutex::new(Vec::new()),
            }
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
            let answer = self
                .script
                .iter()
                .find(|(prefix, _)| sql.starts_with(prefix))
                .map(|(_, a)| a)
                .unwrap_or_else(|| panic!("unscripted statement: {sql}"));
            match answer {
                Answer::Rows(rows) => Ok(StatementOutcome {
                    result: Some(result_set(&["v"], rows.clone())),
                    rows_affected: None,
                    elapsed_ms: 0,
                }),
                Answer::Table(columns, rows) => Ok(StatementOutcome {
                    result: Some(result_set(columns, rows.clone())),
                    rows_affected: None,
                    elapsed_ms: 0,
                }),
                Answer::Done => Ok(StatementOutcome {
                    result: None,
                    rows_affected: Some(0),
                    elapsed_ms: 0,
                }),
                Answer::Fail(kind, message) => Err(AppError::new(*kind, *message)),
            }
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            stub()
        }
    }

    fn one(v: CellValue) -> Answer {
        Answer::Rows(vec![vec![v]])
    }

    fn outcome(id: u64, sql: &str, error: Option<&str>) -> KillOutcome {
        KillOutcome {
            id,
            sql: sql.into(),
            error: error.map(String::from),
        }
    }

    #[tokio::test]
    async fn own_connection_is_refused_and_nothing_is_sent_for_it() {
        let pg = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_backend_pid()", one(CellValue::Int(77))),
                (
                    "SELECT pg_terminate_backend(78)",
                    one(CellValue::Bool(true)),
                ),
            ],
        );
        let got = kill(&pg, &[77, 78], KillAction::Connection).await.unwrap();
        assert_eq!(
            got,
            vec![
                outcome(77, "SELECT pg_terminate_backend(77)", Some(OWN_CONNECTION)),
                outcome(78, "SELECT pg_terminate_backend(78)", None),
            ]
        );
        // The session's id is read once; no statement names it.
        assert_eq!(
            pg.sent(),
            vec!["SELECT pg_backend_pid()", "SELECT pg_terminate_backend(78)"]
        );

        let my = Scripted::new(
            Dialect::MySql,
            vec![("SELECT CONNECTION_ID()", one(CellValue::Int(9)))],
        );
        let got = kill(&my, &[9], KillAction::Query).await.unwrap();
        assert_eq!(got, vec![outcome(9, "KILL QUERY 9", Some(OWN_CONNECTION))]);
        assert_eq!(my.sent(), vec!["SELECT CONNECTION_ID()"]);
    }

    /// The confirmation shows `kill_sql`'s text and the interface compares it with each
    /// outcome: what `kill` reports, and what it sends, is that text byte for byte.
    #[tokio::test]
    async fn kill_reports_and_sends_exactly_the_kill_sql_text() {
        let targets = [
            (
                Dialect::Postgres,
                "SELECT pg_backend_pid()",
                i32::MAX as u64,
            ),
            (
                Dialect::MySql,
                "SELECT CONNECTION_ID()",
                JS_MAX_SAFE_INTEGER,
            ),
        ];
        for (dialect, own_sql, max) in targets {
            for action in [KillAction::Query, KillAction::Connection] {
                // Its own id (7) in the middle: reported with the same text, never sent.
                let ids = [1, 10, 7, 1234, 100, max];
                let (answer, prefix) = match dialect {
                    Dialect::Postgres => (one(CellValue::Bool(true)), "SELECT pg_"),
                    _ => (Answer::Done, "KILL "),
                };
                let s = Scripted::new(
                    dialect,
                    vec![(own_sql, one(CellValue::Int(7))), (prefix, answer)],
                );
                let got = kill(&s, &ids, action).await.unwrap();
                let shown: Vec<String> = ids
                    .iter()
                    .map(|&id| kill_sql(dialect, id, action).unwrap())
                    .collect();
                assert_eq!(got.len(), ids.len());
                for ((outcome, &id), shown) in got.iter().zip(&ids).zip(&shown) {
                    assert_eq!(outcome.id, id);
                    assert_eq!(outcome.sql.as_bytes(), shown.as_bytes(), "{dialect:?} {id}");
                    let error = (id == 7).then(|| OWN_CONNECTION.to_string());
                    assert_eq!(outcome.error, error, "{dialect:?} {id}");
                }
                let sent: Vec<String> = ids
                    .iter()
                    .zip(&shown)
                    .filter(|(id, _)| **id != 7)
                    .map(|(_, sql)| sql.clone())
                    .collect();
                assert_eq!(s.sent()[0], own_sql);
                assert_eq!(s.sent()[1..], sent[..], "{dialect:?}");
            }
        }

        // A refused, an unknown and an unsent target keep the text too.
        let my = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(7))),
                (
                    "KILL CONNECTION 10",
                    Answer::Fail(ErrorKind::Query, "Unknown thread id: 10"),
                ),
                (
                    "KILL CONNECTION 11",
                    Answer::Fail(ErrorKind::Cancelled, "query cancelled"),
                ),
            ],
        );
        let got = kill(&my, &[10, 11, 12], KillAction::Connection)
            .await
            .unwrap();
        for outcome in &got {
            let shown = kill_sql(Dialect::MySql, outcome.id, KillAction::Connection).unwrap();
            assert_eq!(outcome.sql.as_bytes(), shown.as_bytes());
            assert!(outcome.error.is_some());
        }
    }

    /// `KillOutcome::error` has no kind: these three texts are what a caller can compare.
    #[test]
    fn kill_outcome_texts_are_fixed() {
        assert_eq!(OWN_CONNECTION, "this is the process list's own connection");
        assert_eq!(NO_SUCH_PROCESS, "no such process (it may have ended)");
        assert_eq!(NOT_SENT, "not sent: the kill was cancelled");
    }

    #[tokio::test]
    async fn each_kill_is_reported_on_its_own() {
        let pg = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_backend_pid()", one(CellValue::Int(1))),
                ("SELECT pg_cancel_backend(10)", one(CellValue::Bool(false))),
                (
                    "SELECT pg_cancel_backend(11)",
                    Answer::Fail(ErrorKind::Query, "permission denied to cancel query"),
                ),
                ("SELECT pg_cancel_backend(12)", one(CellValue::Bool(true))),
                ("SELECT pg_cancel_backend(13)", one(CellValue::Null)),
                // The same booleans, untyped.
                ("SELECT pg_cancel_backend(14)", one(txt("t"))),
                ("SELECT pg_cancel_backend(15)", one(txt("f"))),
                ("SELECT pg_cancel_backend(16)", one(txt("true"))),
            ],
        );
        let got = kill(&pg, &[10, 11, 12, 13, 14, 15, 16], KillAction::Query)
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "SELECT pg_cancel_backend(10)", Some(NO_SUCH_PROCESS)),
                outcome(
                    11,
                    "SELECT pg_cancel_backend(11)",
                    Some("permission denied to cancel query")
                ),
                outcome(12, "SELECT pg_cancel_backend(12)", None),
                outcome(
                    13,
                    "SELECT pg_cancel_backend(13)",
                    Some("unexpected answer from the server")
                ),
                outcome(14, "SELECT pg_cancel_backend(14)", None),
                outcome(15, "SELECT pg_cancel_backend(15)", Some(NO_SUCH_PROCESS)),
                outcome(
                    16,
                    "SELECT pg_cancel_backend(16)",
                    Some("unexpected answer from the server")
                ),
            ]
        );

        let my = Scripted::new(
            Dialect::MySql,
            vec![
                ("SELECT CONNECTION_ID()", one(CellValue::Int(1))),
                (
                    "KILL CONNECTION 10",
                    Answer::Fail(ErrorKind::Query, "Unknown thread id: 10"),
                ),
                (
                    "KILL CONNECTION 11",
                    Answer::Fail(ErrorKind::Query, "You are not owner of thread 11"),
                ),
                ("KILL CONNECTION 12", Answer::Done),
                ("KILL CONNECTION 13", Answer::Fail(ErrorKind::Query, "")),
            ],
        );
        let got = kill(&my, &[10, 11, 12, 13], KillAction::Connection)
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL CONNECTION 10", Some(NO_SUCH_PROCESS)),
                outcome(
                    11,
                    "KILL CONNECTION 11",
                    Some("You are not owner of thread 11")
                ),
                outcome(12, "KILL CONNECTION 12", None),
                outcome(
                    13,
                    "KILL CONNECTION 13",
                    Some("the server refused the statement")
                ),
            ]
        );
    }

    #[tokio::test]
    async fn an_invalid_id_refuses_the_whole_request_before_anything_is_sent() {
        let pg = Scripted::new(Dialect::Postgres, vec![]);
        let e = kill(&pg, &[10, i32::MAX as u64 + 1, 11], KillAction::Connection)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(pg.sent().is_empty(), "{:?}", pg.sent());
        // Nothing to kill: nothing is sent either.
        assert_eq!(kill(&pg, &[], KillAction::Query).await.unwrap(), vec![]);
        assert!(pg.sent().is_empty());
    }

    #[tokio::test]
    async fn an_unreadable_own_id_fails_closed() {
        for answer in [
            one(CellValue::Null),
            Answer::Rows(vec![]),
            Answer::Done,
            Answer::Fail(ErrorKind::Query, "boom"),
        ] {
            let my = Scripted::new(Dialect::MySql, vec![("SELECT CONNECTION_ID()", answer)]);
            let e = kill(&my, &[10], KillAction::Connection).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Query);
            assert_eq!(my.sent(), vec!["SELECT CONNECTION_ID()"]);
        }
    }

    #[tokio::test]
    async fn a_lost_list_session_is_an_error() {
        let pg = Scripted::new(
            Dialect::Postgres,
            vec![
                ("SELECT pg_backend_pid()", one(CellValue::Int(1))),
                ("SELECT pg_cancel_backend(10)", one(CellValue::Bool(true))),
                (
                    "SELECT pg_cancel_backend(11)",
                    Answer::Fail(ErrorKind::ConnectionLost, "connection lost"),
                ),
            ],
        );
        let e = kill(&pg, &[10, 11, 12], KillAction::Query)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
        // Nothing is sent after the loss.
        assert_eq!(pg.sent().len(), 3);
    }

    #[tokio::test]
    async fn a_cancel_stops_the_remaining_kills() {
        let my = Scripted::new(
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
        let got = kill(&my, &[10, 11, 12, 13], KillAction::Query)
            .await
            .unwrap();
        assert_eq!(
            got,
            vec![
                outcome(10, "KILL QUERY 10", None),
                outcome(11, "KILL QUERY 11", Some("query cancelled")),
                outcome(12, "KILL QUERY 12", Some(NOT_SENT)),
                outcome(13, "KILL QUERY 13", Some(NOT_SENT)),
            ]
        );
        assert_eq!(
            my.sent(),
            vec!["SELECT CONNECTION_ID()", "KILL QUERY 10", "KILL QUERY 11"]
        );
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
