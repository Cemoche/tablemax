//! A command that panics (#579): the call is rejected by the panic boundary
//! (`ipc_boundary`), the manager stays usable even when the panic held its state lock, and
//! what the call named is quarantined. A Tauri app on the mock runtime, a SQLite workspace.

use serde_json::{Value, json};
use tauri::{Manager, State};

use super::*;
use crate::ipc_boundary::tests::mock_app::{PAYLOAD, app, internal, json_call, window};

/// Panics while it holds the manager's state lock, as a bug in a map update would.
#[tauri::command]
async fn panic_holding_state(
    state: State<'_, SessionManager>,
    workspace_id: String,
    session_id: String,
) -> AppResult<()> {
    let _st = state.state();
    panic!("{PAYLOAD} {workspace_id} {session_id}")
}

/// A call on the SQL session, through the manager's state lock.
#[tauri::command]
async fn cancel(state: State<'_, SessionManager>, session_id: String) -> AppResult<()> {
    state.cancel(&session_id).await
}

#[tauri::command]
async fn open_and_run(state: State<'_, SessionManager>, workspace_id: String) -> AppResult<usize> {
    let session = state.open_sql_session(&workspace_id).await?;
    let events = Arc::new(Mutex::new(0));
    let seen = events.clone();
    state
        .execute_batch(&session, vec!["SELECT name FROM items".into()], false, move |_| {
            *seen.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        })
        .await?;
    let n = *events.lock().unwrap_or_else(|e| e.into_inner());
    Ok(n)
}

#[test]
fn a_panic_holding_the_state_lock_is_answered_and_leaves_the_manager_usable() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fx = fixture();
    let mgr = manager(&fx._dir, fx.secrets.clone());
    let (workspace, session) = runtime.block_on(async {
        let mut c = cfg(DriverKind::Sqlite, PasswordMode::None);
        c.sqlite_path = Some(fx.db_path.to_string_lossy().into_owned());
        let saved = mgr.save_connection(c, None, None).await.unwrap();
        let ws = mgr
            .open_workspace_for(crate::windows::MAIN, &saved.id, None, None, None)
            .await
            .unwrap();
        let session = mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        (ws.workspace_id, session)
    });
    let app = app(
        Some(mgr),
        tauri::generate_handler![panic_holding_state, cancel, open_and_run],
    );
    let window = window(&app);
    let mgr = app.state::<SessionManager>();
    assert!(mgr.usable_browse(&workspace).unwrap().is_some());

    // The call is rejected with the fixed error, and no text of the panic.
    let named = json!({ "workspaceId": workspace, "sessionId": session });
    let answer = json_call(&window, "panic_holding_state", named);
    assert_eq!(answer, Some(Err(internal())));
    assert!(!format!("{answer:?}").contains(&session));
    // The lock is poisoned, and recovered by its owner (`SessionManager::state`).
    assert!(mgr.state.is_poisoned());

    // What the call named is quarantined: the SQL session is lost for every later call…
    assert_eq!(
        json_call(&window, "cancel", json!({ "sessionId": session })),
        Some(Err(json!({ "kind": "connectionLost", "message": SESSION_QUARANTINED })))
    );
    // …and the browse connection is rebuilt by the next read.
    assert!(mgr.usable_browse(&workspace).unwrap().is_none());
    // A new session on the same workspace runs statements (two rows, one result set).
    let Some(Ok(Value::Number(events))) =
        json_call(&window, "open_and_run", json!({ "workspaceId": workspace }))
    else {
        panic!("a new session runs");
    };
    assert!(events.as_u64().unwrap() > 0);
    // What the boundary keeps of a call in case it panics: only the open ids it names,
    // never a copy of a multi-megabyte argument.
    let big = "x".repeat(1 << 20);
    let args = json!({
        "changes": [big, big, { "cell": big, "deep": [[{ "workspaceId": workspace }]] }, big],
        "byId": { (session.clone()): big },
        "notOpen": [uuid::Uuid::new_v4().to_string(), "main", ""],
    });
    let webview: &tauri::Webview<_> = window.as_ref();
    let mut named = crate::ipc_boundary::named_by(webview, &tauri::ipc::InvokeBody::Json(args));
    named.sort();
    let mut expected = vec![workspace.clone(), session.clone()];
    expected.sort();
    assert_eq!(named, expected);
    assert!(crate::ipc_boundary::named_by(webview, &tauri::ipc::InvokeBody::Raw(big.into_bytes())).is_empty());

    runtime.block_on(async {
        let schemas = mgr
            .on_browse_any(&workspace, |b| async move { b.base().list_schemas().await })
            .await
            .unwrap();
        assert!(!schemas.is_empty());
        assert!(mgr.usable_browse(&workspace).unwrap().is_some(), "rebuilt");
        // The page closes the lost session (`QueryTab`'s `dropLostSession`), then the
        // workspace.
        mgr.close_sql_session(&session).await.unwrap();
        mgr.close_workspace(&workspace).await.unwrap();
    });
}
