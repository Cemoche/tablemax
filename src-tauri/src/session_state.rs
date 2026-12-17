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

/// A refused write (read-only data folder, full disk: #593) is said plainly.
fn db_err<E: std::fmt::Display + 'static>(e: E) -> AppError {
    crate::store::data_folder::store_error("session", e)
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

/// `json` without the workspaces of connection `id`, or `None` when nothing changes.
///
/// A version 1 session (a top-level `workspaces` list) loses the workspaces whose
/// `connectionId` is `id`, and its active workspace index follows (null when the active one
/// goes). A document of another shape (a later or earlier layout) loses every array element,
/// at any depth, whose `connectionId` is `id`. The rest is kept, unknown fields included.
/// Text serde_json cannot parse (a lone UTF-16 surrogate `JSON.parse` accepts, say) is left
/// as is: the frontend leaves deleted connections out of its next save, which follows the
/// connection list. The row itself is never dropped: other connections' tabs live there too.
fn purge(json: &str, id: &str) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    let mut doc = serde_json::from_str::<Value>(json).ok()?;
    let changed = if doc.get("workspaces").is_some_and(Value::is_array) {
        purge_v1(&mut doc, id)
    } else {
        strip(&mut doc, id)
    };
    changed.then(|| doc.to_string())
}

/// `v` is an object whose `connectionId` is `id`.
fn names(v: &Value, id: &str) -> bool {
    v.get("connectionId").and_then(Value::as_str) == Some(id)
}

/// Version 1: drops the workspaces of `id` and moves the active workspace index along.
fn purge_v1(doc: &mut Value, id: &str) -> bool {
    let active = doc.get("activeWorkspaceIndex").and_then(Value::as_u64);
    let Some(list) = doc.get_mut("workspaces").and_then(Value::as_array_mut) else {
        return false;
    };
    let before = list.len();
    let mut kept = Vec::with_capacity(before);
    let mut new_active = None;
    for (i, w) in std::mem::take(list).into_iter().enumerate() {
        if names(&w, id) {
            continue;
        }
        if Some(i as u64) == active {
            new_active = Some(kept.len());
        }
        kept.push(w);
    }
    let changed = kept.len() != before;
    *list = kept;
    if changed {
        doc["activeWorkspaceIndex"] = new_active.map_or(Value::Null, Value::from);
    }
    changed
}

/// Another shape: removes, at any depth, every array element naming `id` (serde_json's
/// parse depth limit bounds the recursion). True when something was removed.
fn strip(v: &mut Value, id: &str) -> bool {
    match v {
        Value::Array(items) => {
            let before = items.len();
            items.retain(|item| !names(item, id));
            let mut changed = items.len() != before;
            for item in items.iter_mut() {
                changed |= strip(item, id);
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for item in map.values_mut() {
                changed |= strip(item, id);
            }
            changed
        }
        _ => false,
    }
}

/// Removes the workspaces of connection `id` from the stored session (their tabs may hold
/// SQL text). Called on the store's connection when that connection is deleted.
pub(crate) fn forget_connection(conn: &Connection, id: &str) -> AppResult<()> {
    let Some(json) = read(conn)? else {
        return Ok(());
    };
    match purge(&json, id) {
        Some(text) => write(conn, &text),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewritten(json: &str, id: &str) -> Value {
        let text = purge(json, id).expect("expected a rewrite");
        serde_json::from_str(&text).unwrap()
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
        assert_eq!(purge(DOC, "zz"), None);
        assert_eq!(purge(r#"{"version":1}"#, "a"), None);
        assert_eq!(purge("{not json", "a"), None);
        assert_eq!(purge(DOC, ""), None, "an empty id names nothing");
    }

    #[test]
    fn text_serde_cannot_parse_is_left_as_is() {
        // JSON.stringify writes a lone surrogate as `\ud83d`; JSON.parse reads it back,
        // serde_json refuses it. The other connections' tabs must survive.
        let lone = r#"{"version":1,"activeWorkspaceIndex":0,"workspaces":[
            {"connectionId":"a","tabs":[{"kind":"query","title":"\ud83d","sql":"select 1"}]},
            {"connectionId":"b","tabs":[{"kind":"query","title":"Q","sql":"select 'b text'"}]}]}"#;
        assert!(serde_json::from_str::<Value>(lone).is_err());
        assert_eq!(purge(lone, "a"), None);
        assert_eq!(purge(r#"{not json "conn-1""#, "conn-1"), None);
    }

    #[test]
    fn another_layout_loses_the_connection_at_any_depth_and_keeps_the_rest() {
        let doc = rewritten(
            r#"{"version":2,"windows":[{"workspaces":[
                {"connectionId":"a","tabs":[{"sql":"select 'a text'"}]},
                {"connectionId":"b","tabs":[{"sql":"select 'b text'"}]}]}]}"#,
            "a",
        );
        let text = doc.to_string();
        assert!(!text.contains("a text"), "{text}");
        assert!(text.contains("b text"), "{text}");
        assert_eq!(doc["version"], 2);
        assert_eq!(doc["windows"][0]["workspaces"].as_array().unwrap().len(), 1);
    }
}
