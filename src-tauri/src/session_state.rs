//! The restorable session (open tabs, layout) as one JSON document in `app.db`. The
//! frontend validates the JSON and its version, and it holds no secret. The backend only
//! reads it to forget a deleted connection's workspaces (`forget_connection`): their tabs
//! may hold SQL text the user typed.

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::history::now_ms;
use crate::store::ConnectionStore;

const MAX_SESSION_BYTES: usize = 5 * 1024 * 1024;
/// Layout version of the `session_state` row itself (the document has its own).
const ROW_VERSION: i64 = 1;

fn db_err(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Io, format!("session: {e}"))
}

pub fn save_session(store: &ConnectionStore, json: &str) -> AppResult<()> {
    if json.len() > MAX_SESSION_BYTES {
        return Err(AppError::new(ErrorKind::Invalid, "session too large"));
    }
    store.with_conn(|conn| write(conn, json))
}

fn write(conn: &Connection, json: &str) -> AppResult<()> {
    conn.execute(
        "INSERT INTO session_state(id, version, json, saved_at) VALUES(1, ?1, ?2, ?3)
         ON CONFLICT(id) DO UPDATE SET version = excluded.version, json = excluded.json,
             saved_at = excluded.saved_at",
        params![ROW_VERSION, json, now_ms()],
    )
    .map_err(db_err)?;
    Ok(())
}

/// The stored text as is; `None` when nothing was saved (or the table is missing).
pub fn load_session(store: &ConnectionStore) -> AppResult<Option<String>> {
    store.with_conn(read)
}

fn read(conn: &Connection) -> AppResult<Option<String>> {
    let table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'session_state')",
            [],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if !table {
        return Ok(None);
    }
    conn.query_row("SELECT json FROM session_state WHERE id = 1", [], |r| {
        r.get::<_, String>(0)
    })
    .optional()
    .map_err(db_err)
}

/// What deleting a connection does to the stored session text.
#[derive(Debug, PartialEq, Eq)]
enum Purge {
    /// Nothing of that connection in it.
    Unchanged,
    /// The text without the connection's workspaces.
    Rewrite(String),
    /// Not a session this version can filter, and it mentions the connection: drop it.
    Delete,
}

/// `json` without the workspaces (`workspaces[].connectionId`) of connection `id`; the
/// active workspace index follows (null when the active one goes). The rest of the
/// document is kept, unknown fields included.
fn purge(json: &str, id: &str) -> Purge {
    let unreadable = || {
        if json.contains(id) {
            Purge::Delete
        } else {
            Purge::Unchanged
        }
    };
    let Ok(mut doc) = serde_json::from_str::<Value>(json) else {
        return unreadable();
    };
    let active = doc.get("activeWorkspaceIndex").and_then(Value::as_u64);
    let Some(list) = doc.get_mut("workspaces").and_then(Value::as_array_mut) else {
        return unreadable();
    };
    let before = list.len();
    let mut kept = Vec::with_capacity(before);
    let mut new_active = None;
    for (i, w) in std::mem::take(list).into_iter().enumerate() {
        if w.get("connectionId").and_then(Value::as_str) == Some(id) {
            continue;
        }
        if Some(i as u64) == active {
            new_active = Some(kept.len());
        }
        kept.push(w);
    }
    if kept.len() == before {
        return Purge::Unchanged;
    }
    *list = kept;
    doc["activeWorkspaceIndex"] = new_active.map_or(Value::Null, Value::from);
    Purge::Rewrite(doc.to_string())
}

/// Removes the workspaces of connection `id` from the stored session (their tabs may hold
/// SQL text). Called on the store's connection when that connection is deleted.
pub(crate) fn forget_connection(conn: &Connection, id: &str) -> AppResult<()> {
    let Some(json) = read(conn)? else {
        return Ok(());
    };
    match purge(&json, id) {
        Purge::Unchanged => Ok(()),
        Purge::Rewrite(text) => write(conn, &text),
        Purge::Delete => {
            conn.execute("DELETE FROM session_state WHERE id = 1", [])
                .map_err(db_err)?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(json: &str, id: &str) -> Value {
        match purge(json, id) {
            Purge::Rewrite(t) => serde_json::from_str(&t).unwrap(),
            other => panic!("expected a rewrite, got {other:?}"),
        }
    }

    const DOC: &str = r#"{"version":1,"activeWorkspaceIndex":2,"future":{"x":1},"workspaces":[
        {"connectionId":"a","tabs":[{"kind":"query","title":"Q","sql":"select 'secret a'"}]},
        {"connectionId":"b","tabs":[]},
        {"connectionId":"c","tabs":[]},
        {"connectionId":"a","tabs":[]}]}"#;

    #[test]
    fn purge_drops_the_connection_workspaces_and_shifts_the_active_index() {
        let doc = rewritten(DOC, "a");
        let ids: Vec<&str> = doc["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["connectionId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["b", "c"]);
        assert_eq!(doc["activeWorkspaceIndex"], 1, "c stays active");
        assert_eq!(doc["version"], 1);
        assert_eq!(doc["future"]["x"], 1, "unknown fields are kept");
        assert!(!doc.to_string().contains("secret a"));
    }

    #[test]
    fn purge_of_the_active_workspace_leaves_none_active() {
        assert_eq!(rewritten(DOC, "c")["activeWorkspaceIndex"], Value::Null);
    }

    #[test]
    fn purge_without_that_connection_changes_nothing() {
        assert_eq!(purge(DOC, "zz"), Purge::Unchanged);
        assert_eq!(purge(r#"{"version":1}"#, "a"), Purge::Unchanged);
        assert_eq!(purge("{not json", "a"), Purge::Unchanged);
    }

    #[test]
    fn an_unreadable_session_naming_the_connection_is_dropped() {
        assert_eq!(purge(r#"{not json "conn-1""#, "conn-1"), Purge::Delete);
        assert_eq!(
            purge(r#"{"version":9,"windows":[{"connectionId":"conn-1"}]}"#, "conn-1"),
            Purge::Delete
        );
    }
}
