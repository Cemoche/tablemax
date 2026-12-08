//! Server processes (Process List): the wire types of the list and of the kill actions.
//! The reads and kills themselves (PostgreSQL `pg_stat_activity`, MySQL / MariaDB
//! `SHOW FULL PROCESSLIST`) run on a dedicated SQL session, never the browse connection.

use serde::{Deserialize, Serialize};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
