pub mod boards;
pub mod close_gate;
pub mod commands;
pub mod driver;
pub mod error;
pub mod flags;
pub mod history;
pub mod import;
pub mod ipc_boundary;
pub mod keyring_sweep;
pub mod manager;
pub mod menu;
pub mod migrate;
pub mod mongo_queries;
pub mod navigation;
pub mod panics;
pub mod peer;
pub mod private_fs;
pub mod relay;
pub mod safety;
pub mod saved_queries;
pub mod secrets;
pub mod session_state;
pub mod settings;
pub mod setup_failure;
pub mod ssh;
pub mod stderr;
pub mod store;
pub mod terminate;
pub mod traffic;
pub mod transfer;
pub mod updates;
pub mod value;
pub mod window_guard;
pub mod window_show;
pub mod windows;

use std::sync::Arc;

use tauri::Manager;

use crate::manager::SessionManager;
use crate::secrets::os_keyring;
use crate::setup_failure::{SetupError, Step};
use crate::ssh::known_hosts::KnownHosts;
use crate::store::ConnectionStore;
use crate::window_guard::GuardedCommands;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    panics::install_hook();
    // The clock of the page-script line (`close_gate::page_script_notice`).
    close_gate::since_app_start();
    driver::tls::install_crypto_provider();
    // The application menu, on macOS only (`menu.rs`): elsewhere the builder comes back
    // untouched.
    menu::install(tauri::Builder::default())
        // File pickers are opened from Rust only (`commands::file_pick`): no dialog
        // permission is granted to the webview.
        .plugin(tauri_plugin_dialog::init())
        // Updates are checked, downloaded and installed from Rust only (`updates.rs`): no
        // `updater:*` permission is granted to the webview, which uses the `update_*` commands.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(setup)
        // Closing a window waits for its page to flush its session (`on_window_event`).
        .on_window_event(on_window_event)
        // A reloaded page leaves nothing open behind it (`on_page_load`).
        .on_page_load(on_page_load)
        // Behind the window guard (`window_guard`): a window never reaches a workspace, a
        // SQL session or a transfer of another one, whatever the command.
        .guarded_invoke_handler(tauri::generate_handler![
            commands::app_flags,
            commands::connections_list,
            commands::connection_save,
            commands::connections_repair_notice,
            commands::data_folder_notice,
            commands::connection_delete,
            commands::connection_test,
            commands::workspace_open,
            commands::ssh_hosts_list,
            commands::file_pick,
            commands::import_tableplus_preview,
            commands::import_tableplus_commit,
            commands::import_tableplus_discard,
            commands::workspace_close,
            commands::workspace_reconnect,
            commands::workspace_throughput,
            commands::schemas_list,
            commands::objects_list,
            commands::table_page,
            commands::table_count,
            commands::table_count_cancel,
            commands::filters_preview_sql,
            commands::documents_filter_with,
            commands::documents_page,
            commands::documents_count,
            commands::documents_fields,
            commands::keyspace_list,
            commands::keys_scan,
            commands::key_info,
            commands::key_delete,
            commands::document_get,
            commands::documents_cancel,
            commands::documents_explain,
            commands::documents_export,
            commands::collection_info,
            commands::database_stats,
            commands::mongo_queries_list,
            commands::mongo_query_favorite,
            commands::mongo_queries_clear,
            commands::table_info,
            commands::table_ddl,
            commands::changes_preview,
            commands::changes_apply,
            commands::changes_cancel,
            commands::structure_preview,
            commands::structure_apply,
            commands::cell_value,
            commands::sql_session_open,
            commands::sql_session_close,
            commands::sql_execute,
            commands::sql_cancel,
            commands::schema_graph,
            commands::diagram_export_save,
            commands::processes_list,
            commands::processes_kill_sql,
            commands::processes_kill,
            commands::settings_get,
            commands::settings_set,
            commands::window_set_title,
            commands::window_set_zoom,
            commands::app_version,
            commands::history_list,
            commands::history_delete,
            commands::history_clear,
            commands::session_save,
            commands::session_load,
            commands::saved_queries_list,
            commands::saved_query_read,
            commands::saved_query_write,
            commands::saved_query_rename,
            commands::saved_query_delete,
            commands::boards_list,
            commands::board_get,
            commands::board_save,
            commands::board_delete,
            commands::board_session_open,
            commands::board_query,
            commands::catalog_get,
            commands::routines_list,
            commands::databases_list,
            commands::workspace_switch_database,
            commands::users_list,
            commands::user_detail,
            commands::users_cancel,
            commands::window_close_confirmed,
            commands::window_close_hold,
            commands::window_close_cancelled,
            commands::window_ready,
            commands::window_show_connection,
            commands::window_minimize,
            commands::window_toggle_maximize,
            commands::window_is_maximized,
            commands::window_is_fullscreen,
            commands::window_start_drag,
            commands::window_start_resize,
            commands::window_close,
            commands::transfer_cancel,
            commands::export_start,
            commands::import_csv_pick,
            commands::import_csv_preview,
            commands::import_csv_sql_preview,
            commands::import_csv_start,
            commands::import_csv_discard,
            commands::update_status,
            commands::update_check,
            commands::update_download,
            commands::update_cancel,
            commands::update_install,
            commands::update_skip,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            on_run_event(app, &event);
        });
}

/// `setup`'s hook: [`start`], contained (`panics`). A failure there, a panic included, ends the
/// start (#736): no window exists yet, so a native message names the cause
/// (`setup_failure`), then the process exits with `setup_failure::EXIT_CODE` once the user
/// dismisses it. The hook itself returns `Ok`: an `Err` makes Tauri panic, which ended the app
/// without a word.
fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let started = panics::contain("app setup", || Err(SetupError::panicked()), || start(app));
    if let Err(error) = started {
        // A panic after the window was built leaves it (and its show fallback) behind the
        // dialog: no window outlives a failed start.
        panics::contain(
            "app setup failure windows",
            || (),
            || {
                for window in app.webview_windows().into_values() {
                    let _ = window.destroy();
                }
            },
        );
        setup_failure::report(&error, || webview_folder_check(app), &setup_failure::NativeDialog);
    }
    Ok(())
}

/// Whether the webview's data folder can be written (`setup_failure::check_folder`): on Linux
/// and Windows the app's local data directory, which Tauri gives the webview of a window that
/// sets none. macOS's WKWebView keeps its data where the system decides: nothing to check.
fn webview_folder_check(app: &tauri::App) -> setup_failure::FolderCheck {
    if cfg!(any(target_os = "linux", target_os = "windows")) {
        match app.path().app_local_data_dir() {
            Ok(dir) => setup_failure::check_folder(&dir),
            Err(_) => setup_failure::FolderCheck::NotChecked,
        }
    } else {
        setup_failure::FolderCheck::NotChecked
    }
}

/// What the app does before its first window: its data directory, its state, its main window.
fn start(app: &mut tauri::App) -> Result<(), SetupError> {
    let dir = app.path().app_data_dir().map_err(SetupError::at(Step::DataFolder))?;
    // Before anything opens the data: an install from an earlier identifier keeps its
    // connections, settings and queries. A failure leaves the old directory intact.
    let moved_from = match migrate::migrate_data_dir(&dir, migrate::PREVIOUS_IDENTIFIERS) {
        Ok(migrate::Outcome::Moved { from, left, .. }) => {
            if left > 0 {
                stderr::notice(&format!(
                    "tablemax: moved data from {} ({left} entries already existed and stayed there)",
                    from.display()
                ));
            }
            Some(from)
        }
        Ok(migrate::Outcome::NothingToDo) => None,
        Err(e) => {
            stderr::notice(&format!("tablemax: could not move the previous data directory: {e}"));
            None
        }
    };
    // Owner-only data directory and files, whatever created them before (an earlier
    // version, the webview, a script) and after the move above, which keeps modes.
    for problem in private_fs::secure_data_dir(&dir) {
        stderr::notice(&format!("tablemax: could not make private: {problem}"));
    }
    settings::remove_stale_temp_files(&dir);
    // A data folder that cannot be written (read-only, full disk, locked, unreadable
    // store) does not stop the app (#593): the store opens read-only, or empty, refuses
    // every change, and the first window says why (`data_folder_notice`).
    let store = ConnectionStore::open_or_degraded(&dir.join("app.db")).map_err(SetupError::at(Step::State))?;
    if let Some(problem) = store.problem() {
        stderr::notice(&format!(
            "tablemax: the data folder {} cannot be written ({problem:?}): nothing will be saved this session",
            dir.display()
        ));
    }
    // Both rewrite what the store lists: only on a store that can be written (an empty
    // stand-in for an unreadable one would have every parked query deleted). They run
    // at the next start that can.
    if store.problem().is_none() {
        if let Some(from) = moved_from
            && let Err(e) = migrate::rebase_sqlite_paths(&store, &from, &dir)
        {
            stderr::notice(&format!("tablemax: could not update SQLite paths after the move: {}", e.message));
        }
        // Before any command: the saved queries of a connection delete the app did not
        // live to finish go back to their connection, or away with it.
        for problem in saved_queries::recover_parked(&dir.join("queries"), |id| store.exists(id)) {
            stderr::notice(&format!("tablemax: could not recover saved queries: {problem}"));
        }
    }
    let known_hosts = KnownHosts {
        // OpenSSH's own files, read only: ~/.ssh/known_hosts{,2} and
        // /etc/ssh/ssh_known_hosts{,2}, unless the ssh config names others.
        system: Some(ssh::known_hosts::SshFiles::defaults(
            app.path().home_dir().ok().as_deref(),
        )),
        app: dir.join("known_hosts"),
    };
    app.manage(
        SessionManager::new(Arc::new(store), os_keyring(), known_hosts)
            .with_queries_dir(dir.join("queries"))
            // The daily keyring cleanup, after the first keyring use (`keyring_sweep`).
            .with_keyring_sweep(),
    );
    app.manage(close_gate::CloseGate::default());
    app.manage(windows::WindowRegistry::default());
    // Windows are built hidden and shown when their page reports in (#804).
    app.manage(window_show::ShowGate::default());
    // Updates: the manager (its state is read on demand). The launch count and the automatic
    // checks wait for the window (below): a failed start counts no launch and makes no request.
    let updates_path = dir.join(updates::STATE_FILE);
    let updates = Arc::new(updates::UpdateManager::new(
        Arc::new(updates::PluginSource::new(app.handle().clone())),
        updates_path.clone(),
        app.package_info().version.to_string(),
        updates::current_install_mode(app.handle()),
    ));
    app.manage(updates.clone());
    // Debug builds only: the end-to-end update test (`updates::e2e`, `TABLEMAX_UPDATE_E2E=1`).
    #[cfg(debug_assertions)]
    updates::e2e::start_if_asked(app.handle(), &dir);
    // The main window, built here rather than by Tauri (`"create": false`), last so
    // its page finds the state managed: with the saved title bar from its first frame
    // (its page told which, `build_window`) and the saved interface size before the
    // page shows. Built hidden: shown when its page script reports in, or by the
    // fallback (`window_show`).
    let saved = settings::load(&dir.join("settings.json"));
    let config = commands::main_window_config(&app.config().app.windows, &saved)
        .ok_or_else(|| SetupError::new(Step::WindowConfig, "tauri.conf.json has no window labelled \"main\""))?;
    let main = commands::build_window(app.handle(), &config).map_err(SetupError::at(Step::Window))?;
    app.state::<windows::WindowRegistry>().opened(main.label());
    commands::apply_window_zoom(&main, &saved);
    // The start succeeded: one more launch counted (the question comes from the second one),
    // and the automatic checks, which make no request unless the user chose "auto".
    updates::record_launch(&updates_path);
    start_auto_checks(app.handle().clone(), updates, dir.join("settings.json"));
    // On macOS the Dock's Quit, Apple events, log out, restart and shut down ask the
    // pages first, as ⌘Q does (`terminate.rs`); elsewhere this does nothing.
    terminate::install(app.handle());
    Ok(())
}

/// The automatic update checks (`updates::run_auto_checks`), with the policy read from the
/// settings file at each turn; a found update goes to every window as `update-available`.
fn start_auto_checks(app: tauri::AppHandle, updates: Arc<updates::UpdateManager>, settings_path: std::path::PathBuf) {
    tauri::async_runtime::spawn(updates::run_auto_checks(
        updates,
        move || {
            let path = settings_path.clone();
            async move {
                tokio::task::spawn_blocking(move || settings::load(&path).update_check)
                    .await
                    .unwrap_or(settings::UpdateCheck::Off)
            }
        },
        updates::now_ms,
        move |info| {
            use tauri::Emitter;
            let _ = app.emit("update-available", info);
        },
    ));
}

/// What every window event does (`run`'s `on_window_event`; also `tests/macos_terminate.rs`).
/// Closing a window waits for its page to flush its session (see `close_gate`, one gate per
/// window); a 2 s fallback closes anyway when no page script runs there, and a page that runs
/// but does not answer gets a native question instead (#795), unless the page holds the close
/// while it asks about pending grid changes. The registry follows the open windows and their focus; a
/// destroyed window leaves neither an entry nor a gate behind, and what it held is closed:
/// its workspaces, SQL sessions, transfers and tunnels.
///
/// Contained (`panics`): a panic leaves the event as Tauri would handle it alone (a close
/// request goes through, as the gate's fallback would let it), and the app runs on. On a
/// destroyed window, the close of what it held is attempted even when the bookkeeping before
/// it panicked.
pub fn on_window_event<R: tauri::Runtime>(window: &tauri::Window<R>, event: &tauri::WindowEvent) {
    panics::contain("window event handler", || (), || window_event(window, event));
}

fn window_event<R: tauri::Runtime>(window: &tauri::Window<R>, event: &tauri::WindowEvent) {
    match event {
        tauri::WindowEvent::CloseRequested { api, .. } => {
            if close_gate::on_close_requested(window) {
                api.prevent_close();
            }
        }
        tauri::WindowEvent::Focused(true) => {
            window.state::<windows::WindowRegistry>().focused(window.label());
        }
        tauri::WindowEvent::Destroyed => {
            panics::contain("window event handler", || (), || {
                window.state::<windows::WindowRegistry>().destroyed(window.label());
                window.state::<close_gate::CloseGate>().forget(window.label());
                if let Some(gate) = window.try_state::<window_show::ShowGate>() {
                    gate.forget(window.label());
                }
            });
            // In a task: closing waits for connections (bounded). Every close is
            // attempted; a failed one has nobody left to be shown to.
            let (app, label) = (window.app_handle().clone(), window.label().to_string());
            tauri::async_runtime::spawn(async move {
                if let Some(manager) = app.try_state::<SessionManager>() {
                    let _ = manager.close_owned_by(&label).await;
                }
            });
        }
        _ => {}
    }
}

/// What every page load does (`run`'s `on_page_load`). `Started` comes when the webview
/// commits a new document (WebKitGTK `Committed`, WKWebView `didCommitNavigation`, WebView2
/// `ContentLoading`): the previous page is gone (F5, the dev server's reload, Reload window,
/// a crashed webview loaded again) and the new one has not run a script yet. Whatever the
/// backend still holds for that window was opened by the page that is gone: see
/// [`page_started`]. `Finished` does nothing: the new page may have opened workspaces by then.
pub fn on_page_load<R: tauri::Runtime>(
    webview: &tauri::Webview<R>,
    payload: &tauri::webview::PageLoadPayload<'_>,
) {
    // Contained (`panics`): WebKitGTK calls this from a C signal, where a panic would abort.
    panics::contain("page load handler", || (), || {
        if releases_the_window(payload.event()) {
            page_started(&webview.window());
        }
    });
}

/// Whether a page load event releases what its window held ([`on_page_load`]): only
/// `Started`. Apart from the hook so that a unit test checks it on every system without
/// building a Tauri app, which a lib test binary cannot do on Windows (see `tests::mock_app`).
fn releases_the_window(event: tauri::webview::PageLoadEvent) -> bool {
    event == tauri::webview::PageLoadEvent::Started
}

/// A new page started in `window`: its workspaces, SQL sessions (a transaction left open
/// ends uncommitted with its connection), transfers and tunnels are taken out of the manager at once,
/// before the new page can open anything, then closed in a task, each within its bounds, as
/// for a destroyed window. Other windows are untouched; a window that holds nothing (its
/// first page) takes nothing. Its close gate learns that no page script runs there. The page's own `window_ready` comes after and closes what the
/// gone page's last requests opened after this.
pub fn page_started<R: tauri::Runtime>(window: &tauri::Window<R>) {
    // No script of the new page runs yet: until its `window_ready`, a close of this window
    // takes the short fallback (#795).
    if let Some(gate) = window.try_state::<close_gate::CloseGate>() {
        gate.page_script_gone(window.label());
    }
    let Some(manager) = window.try_state::<SessionManager>() else {
        return;
    };
    let taken = manager.take_owned_by(window.label());
    if taken.is_empty() {
        return;
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        if let Some(manager) = app.try_state::<SessionManager>() {
            // Every close is attempted; a failed one has nobody left to be shown to.
            let _ = manager.close_taken_window(taken).await;
        }
    });
}

/// What every run event does (`run`; also `tests/macos_terminate.rs`). True when it held an
/// exit request.
///
/// An exit request (`AppHandle::exit`: the macOS menu's Quit and ⌘Q, `menu.rs`) flushes like
/// a window close: it is held, every open window goes through its gate (its page flushes its
/// session, asks about pending changes, or the fallback closes it), and the app exits as its
/// last window closes. Not held: a restart, and Tauri's own request once the last window is
/// gone (`code: None`).
///
/// The system's own request (on macOS the Dock's Quit, an Apple event, a log out, restart or
/// shut down: a native `terminate:`) goes through the same gates (`terminate.rs`) and waits
/// for them. When the exit then goes on (the last window is gone), that waiting request is
/// answered "terminate" and the system ends the process (`applicationWillTerminate:`, then
/// `RunEvent::Exit`); Tauri's own exit is held so that the two do not race, and comes back
/// after `terminate::SYSTEM_EXIT_GRACE` should the system not end the process.
///
/// Contained (`panics`): a panic while deciding on an exit request holds a request of ours
/// (`code: Some`, a Quit) — the windows stay with their pages and edits, each still closes
/// through its gate, and Tauri's own request once the last one is gone (`code: None`) is not
/// held, so the app still ends.
pub fn on_run_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: &tauri::RunEvent) -> bool {
    let held = panics::contain(
        "run event handler",
        || matches!(event, tauri::RunEvent::ExitRequested { code, .. } if exit_held_on_panic(*code)),
        || run_event(app, event),
    );
    if held && let tauri::RunEvent::ExitRequested { api, .. } = event {
        api.prevent_exit();
    }
    held
}

/// Whether an exit request whose handling panicked is held ([`on_run_event`]): a request of
/// ours (`Some` code), not Tauri's own once the last window is gone.
fn exit_held_on_panic(code: Option<i32>) -> bool {
    code.is_some()
}

/// [`on_run_event`]'s body: whether to hold the event (an exit request), and what it does.
fn run_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: &tauri::RunEvent) -> bool {
    // The failure dialog is up (#736): ⌘Q or the Dock's Quit must not end the process with 0.
    if matches!(event, tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit) {
        setup_failure::exit_if_failed();
    }
    let mut held = false;
    if let tauri::RunEvent::ExitRequested { code, .. } = event {
        let open = windows::open_windows(app);
        held = close_gate::exit_requested(*code, &open)
            || terminate::exit_through_the_system(app, *code);
    }
    // No partial export file outlives the app: running transfers are flagged cancelled and
    // their part files removed.
    if let tauri::RunEvent::Exit = event
        && let Some(manager) = app.try_state::<SessionManager>()
    {
        manager.transfers().shutdown();
    }
    held
}

#[cfg(test)]
mod tests {
    use tauri::webview::PageLoadEvent;

    use super::*;

    /// Only a page that starts releases what its window held: when it has finished loading,
    /// the new page may already have opened workspaces of its own.
    #[test]
    fn only_a_page_that_starts_releases_its_window() {
        assert!(releases_the_window(PageLoadEvent::Started));
        assert!(!releases_the_window(PageLoadEvent::Finished));
    }

    /// A panic while deciding on an exit request holds a Quit of ours, never Tauri's own
    /// request once the last window is gone (the app would never end).
    #[test]
    fn a_panicking_exit_decision_holds_only_our_requests() {
        assert!(exit_held_on_panic(Some(0)));
        assert!(!exit_held_on_panic(None));
    }

    /// The hook is installed on the app and asks `releases_the_window` before releasing.
    #[test]
    fn page_loads_are_hooked() {
        let source = include_str!("lib.rs");
        let run = &source[source.find("pub fn run()").unwrap()..source.find("pub fn on_window_event").unwrap()];
        assert!(run.contains(".on_page_load(on_page_load)"), "{run}");
        let hook = &source[source.find("pub fn on_page_load").unwrap()..source.find("fn releases_the_window").unwrap()];
        assert!(hook.contains("if releases_the_window(payload.event()) {"), "{hook}");
        assert!(hook.contains("page_started(&webview.window());"), "{hook}");
    }

    /// A line that opens an inline module: an optional visibility (`pub`, `pub(crate)`,
    /// `pub(super)`, `pub(in …)`), then `mod name {`.
    fn opens_module(line: &str) -> bool {
        let line = line.trim();
        let rest = match line.strip_prefix("pub") {
            Some(r) if r.starts_with(' ') => r.trim_start(),
            Some(r) if r.starts_with('(') => r.find(')').map_or(line, |i| r[i + 1..].trim_start()),
            _ => line,
        };
        rest.starts_with("mod ") && line.ends_with('{')
    }

    #[test]
    fn opens_module_sees_every_visibility() {
        for yes in ["mod x {", "pub mod x {", "pub(crate) mod x {", "pub(super) mod x {", "    pub(in crate::a) mod x {"] {
            assert!(opens_module(yes), "{yes}");
        }
        for no in ["mod x;", "pub mod x;", "// mod x {", "/// pub(crate) mod x {", "model {", "pub model {"] {
            assert!(!opens_module(no), "{no}");
        }
    }

    /// Every unit test that builds a Tauri app sits in a module kept off Windows, where it
    /// would stop the whole lib test binary from starting (see `mock_app` below, #753).
    #[test]
    fn mock_apps_stay_off_windows() {
        const KEPT_OFF: [&str; 3] = [
            "#[cfg(not(windows))]",
            "#[cfg(target_os = \"linux\")]",
            "#[cfg(target_os = \"macos\")]",
        ];
        let needle = concat!("mock_", "builder(");
        let mut stack = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut seen = 0;
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let source = std::fs::read_to_string(&path).unwrap();
                for (at, _) in source.match_indices(needle) {
                    seen += 1;
                    let before: Vec<&str> = source[..at].lines().collect();
                    let module = before
                        .iter()
                        .rposition(|l| opens_module(l))
                        .unwrap_or_else(|| panic!("{}: a mock app outside a test module", path.display()));
                    let gate = module.checked_sub(1).map(|i| before[i].trim());
                    assert!(
                        gate.is_some_and(|g| KEPT_OFF.contains(&g)),
                        "{}: the module of a mock app needs one of {KEPT_OFF:?} right above it",
                        path.display()
                    );
                }
            }
        }
        assert!(seen >= 4, "{seen}");
    }

    // ---- A page that starts, in a Tauri app (mock runtime) ----
    //
    // Not on Windows, like `window_guard::tests::mock_app`: a test binary that builds a Tauri
    // app (Tauri's mock builder and a `WebviewWindowBuilder`) links tauri's Windows menu code
    // (muda), which imports entry points such as `SetWindowSubclass` by name from
    // comctl32.dll. Only Common Controls version 6 exports them by name, and only the
    // manifest tauri-build embeds in the app binary (`rustc-link-arg-bins`, tauri 2.12)
    // selects it: the lib test binary has none, so Windows refuses to start it
    // (STATUS_ENTRYPOINT_NOT_FOUND) and no lib unit test runs at all. The decision above runs
    // on every system; this checks the glue (window → state → take → close task) on Linux
    // and macOS. Follow-up: #753.
    #[cfg(not(windows))]
    mod mock_app {
        use serde_json::json;

        use super::*;
        use crate::secrets::MemorySecretStore;
        use crate::store::ConnectionConfig;
        use crate::windows::MAIN;

        const OTHER: &str = "window-1";

        /// Saves a SQLite connection on a file of its own and opens it for `label`.
        async fn hold(mgr: &SessionManager, dir: &tempfile::TempDir, label: &str) -> String {
            let path = dir.path().join(format!("{label}.db"));
            rusqlite::Connection::open(&path).unwrap();
            let config: ConnectionConfig = serde_json::from_value(json!({
                "id": "", "name": label, "color": "#888", "envTag": "local", "kind": "sqlite",
                "host": "", "port": 0, "user": "", "database": null,
                "sqlitePath": path.to_string_lossy(), "passwordMode": "none", "group": null,
            }))
            .unwrap();
            let saved = mgr.save_connection(config, None, None).await.unwrap();
            let ws = mgr.open_workspace_for(label, &saved.id, None, None, None).await.unwrap();
            mgr.open_sql_session(&ws.workspace_id).await.unwrap();
            saved.id
        }

        /// A new page in a window of a real Tauri app (mock runtime): what the window held is
        /// out of the manager as soon as `page_started` returns (before the new page can run
        /// anything), the other window keeps its workspace, and the connection opens again for
        /// the new page. A second start, or the first page of a window that holds nothing, does
        /// nothing.
        #[test]
        fn a_new_page_releases_what_its_window_held() {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
            let known_hosts = KnownHosts {
                system: None,
                app: dir.path().join("known_hosts"),
            };
            let mgr = SessionManager::new(Arc::new(store), Arc::new(MemorySecretStore::new()), known_hosts);
            let (ours, theirs) = runtime.block_on(async {
                (hold(&mgr, &dir, MAIN).await, hold(&mgr, &dir, OTHER).await)
            });
            let app = tauri::test::mock_builder()
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            app.manage(mgr);
            let window = |label: &str| {
                tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                    .build()
                    .unwrap()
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
    }
}
