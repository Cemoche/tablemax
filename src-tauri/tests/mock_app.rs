//! Tests that build a Tauri app on the mock runtime (`tauri::test`), on every system.
//!
//! They are integration tests, not unit tests, on purpose: on Windows a binary that builds a
//! Tauri app needs the Common Controls v6 manifest (tauri's menu code imports entry points
//! by name that only v6 exports), and `build.rs` gives that manifest to integration test
//! binaries (`rustc-link-arg-tests`, `tests/windows-test.manifest`), never to the lib's own
//! unit-test binary (#753, CLAUDE.md, Tests). No database, no display.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tablemax_lib::manager::{NOT_THIS_WINDOW, SessionManager};
use tablemax_lib::page_started;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore};
use tablemax_lib::window_guard::{GuardedCommands, RAW_BODY_REFUSED};
use tablemax_lib::windows::MAIN;
use tauri::Manager;
use tauri::ipc::InvokeBody;

const OTHER: &str = "window-1";
/// In the connection names and file names of the fixture.
const MARK: &str = "payroll";

fn manager(dir: &tempfile::TempDir) -> SessionManager {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    SessionManager::new(Arc::new(store), Arc::new(MemorySecretStore::new()), known_hosts)
}

/// Saves a SQLite connection on a file of its own and opens a workspace and a SQL session
/// of it for `label`. Returns the connection id and the workspace id.
async fn hold(mgr: &SessionManager, dir: &tempfile::TempDir, label: &str) -> (String, String) {
    let path = dir.path().join(format!("{MARK}-{label}.db"));
    rusqlite::Connection::open(&path).unwrap();
    // From JSON, as the page sends it: fields added later have their defaults.
    let config: ConnectionConfig = serde_json::from_value(json!({
        "id": "", "name": format!("{MARK} of {label}"), "color": "#888", "envTag": "local",
        "kind": "sqlite", "host": "", "port": 0, "user": "", "database": null,
        "sqlitePath": path.to_string_lossy(), "passwordMode": "none", "group": null,
    }))
    .unwrap();
    let saved = mgr.save_connection(config, None, None).await.unwrap();
    let ws = mgr.open_workspace_for(label, &saved.id, None, None, None).await.unwrap();
    mgr.open_sql_session(&ws.workspace_id).await.unwrap();
    (saved.id, ws.workspace_id)
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
}

/// A new page in a window of a real Tauri app (mock runtime): what the window held is out
/// of the manager as soon as `page_started` returns (before the new page can run anything),
/// the other window keeps its workspace, and the connection opens again for the new page. A
/// second start, or the first page of a window that holds nothing, does nothing.
#[test]
fn a_new_page_releases_what_its_window_held() {
    let runtime = runtime();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let ((ours, _), (theirs, _)) =
        runtime.block_on(async { (hold(&mgr, &dir, MAIN).await, hold(&mgr, &dir, OTHER).await) });
    let app = tauri::test::mock_builder()
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(mgr);
    let window = |label: &str| {
        tauri::WebviewWindowBuilder::new(&app, label, Default::default()).build().unwrap()
    };
    let (main, _other) = (window(MAIN), window(OTHER));
    let mgr = app.state::<SessionManager>();

    page_started(&main.as_ref().window());
    assert_eq!(mgr.owner_of_connection(&ours), None);
    assert!(mgr.ids_of_other_windows(OTHER).is_empty(), "nothing of main is left");
    assert_eq!(mgr.owner_of_connection(&theirs).as_deref(), Some(OTHER));
    assert!(!mgr.ids_of_other_windows(MAIN).is_empty(), "the other window keeps its own");

    // Again, and a window that never held anything: nothing to take.
    page_started(&main.as_ref().window());
    page_started(&window("window-2").as_ref().window());
    assert_eq!(mgr.owner_of_connection(&theirs).as_deref(), Some(OTHER));

    // The new page opens the connection again.
    let again = runtime.block_on(mgr.open_workspace_for(MAIN, &ours, None, None, None));
    assert!(again.is_ok(), "{:?}", again.err());
}

/// Stands for any command: it answers with the id it was handed.
#[tauri::command]
fn probe(workspace_id: String) -> String {
    workspace_id
}

/// Stands for a command with a request struct.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProbeRequest {
    workspace_id: String,
    limit: u32,
}

#[tauri::command]
fn probe_request(request: ProbeRequest) -> String {
    format!("{}:{}", request.workspace_id, request.limit)
}

fn invoke(
    window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: InvokeBody,
) -> Result<String, Value> {
    let request = tauri::webview::InvokeRequest {
        cmd: cmd.into(),
        callback: tauri::ipc::CallbackFn(0),
        error: tauri::ipc::CallbackFn(1),
        url: if cfg!(any(windows, target_os = "android")) {
            "http://tauri.localhost"
        } else {
            "tauri://localhost"
        }
        .parse()
        .unwrap(),
        body,
        headers: Default::default(),
        invoke_key: tauri::test::INVOKE_KEY.to_string(),
    };
    tauri::test::get_ipc_response(window, request).map(|body| body.deserialize().unwrap())
}

/// Two windows of a real Tauri app (mock runtime), commands registered behind the guard as
/// in `lib.rs`: the caller is the window the call came from, a foreign id is refused before
/// the command runs, and a bytes body is refused.
#[test]
fn guard_in_a_tauri_app() {
    let runtime = runtime();
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let ((_, main_ws), (_, other_ws)) =
        runtime.block_on(async { (hold(&mgr, &dir, MAIN).await, hold(&mgr, &dir, OTHER).await) });
    let app = tauri::test::mock_builder()
        .guarded_invoke_handler(tauri::generate_handler![probe, probe_request])
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    app.manage(mgr);
    let window = |label: &str| {
        tauri::WebviewWindowBuilder::new(&app, label, Default::default()).build().unwrap()
    };
    let (main_window, other_window) = (window(MAIN), window(OTHER));
    let refused = json!({ "kind": "openInOtherWindow", "message": NOT_THIS_WINDOW });

    for (caller, own, foreign) in
        [(&main_window, &main_ws, &other_ws), (&other_window, &other_ws, &main_ws)]
    {
        let ws = |id: &String| json!({ "workspaceId": id });
        assert_eq!(invoke(caller, "probe", InvokeBody::Json(ws(own))).as_ref(), Ok(own));
        assert_eq!(invoke(caller, "probe", InvokeBody::Json(ws(foreign))), Err(refused.clone()));
        // A request struct, as an object and as an array of its fields.
        for (form, held, expected) in [
            (json!({ "workspaceId": own, "limit": 3 }), own, None),
            (json!([own, 3]), own, None),
            (json!({ "workspaceId": foreign, "limit": 3 }), foreign, Some(&refused)),
            (json!([foreign, 3]), foreign, Some(&refused)),
        ] {
            let answer = invoke(caller, "probe_request", InvokeBody::Json(json!({ "request": form })));
            match expected {
                None => assert_eq!(answer, Ok(format!("{held}:3"))),
                Some(refusal) => assert_eq!(answer.as_ref(), Err(refusal)),
            }
        }
        // A bytes body: refused by the guard, with its own error.
        assert_eq!(
            invoke(caller, "probe", InvokeBody::Raw(foreign.clone().into_bytes())),
            Err(json!({ "kind": "invalid", "message": RAW_BODY_REFUSED }))
        );
    }
    // An id that names nothing open reaches the command, which answers it.
    assert_eq!(
        invoke(&main_window, "probe", InvokeBody::Json(json!({ "workspaceId": "nope" }))),
        Ok("nope".to_string())
    );
}
