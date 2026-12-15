pub mod boards;
pub mod close_gate;
pub mod commands;
pub mod driver;
pub mod error;
pub mod flags;
pub mod history;
pub mod import;
pub mod manager;
pub mod menu;
pub mod migrate;
pub mod mongo_queries;
pub mod peer;
pub mod private_fs;
pub mod relay;
pub mod safety;
pub mod saved_queries;
pub mod secrets;
pub mod session_state;
pub mod settings;
pub mod ssh;
pub mod store;
pub mod terminate;
pub mod traffic;
pub mod transfer;
pub mod value;
pub mod window_guard;
pub mod windows;

use std::sync::Arc;

use tauri::Manager;

use crate::manager::SessionManager;
use crate::secrets::KeyringSecretStore;
use crate::ssh::known_hosts::KnownHosts;
use crate::store::ConnectionStore;
use crate::window_guard::GuardedCommands;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    driver::tls::install_crypto_provider();
    // The application menu, on macOS only (`menu.rs`): elsewhere the builder comes back
    // untouched.
    menu::install(tauri::Builder::default())
        // File pickers are opened from Rust only (`commands::file_pick`): no dialog
        // permission is granted to the webview.
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            // Before anything opens the data: an install from an earlier identifier keeps its
            // connections, settings and queries. A failure leaves the old directory intact.
            let moved_from = match migrate::migrate_data_dir(&dir, migrate::PREVIOUS_IDENTIFIERS) {
                Ok(migrate::Outcome::Moved { from, left, .. }) => {
                    if left > 0 {
                        eprintln!(
                            "tablemax: moved data from {} ({left} entries already existed and stayed there)",
                            from.display()
                        );
                    }
                    Some(from)
                }
                Ok(migrate::Outcome::NothingToDo) => None,
                Err(e) => {
                    eprintln!("tablemax: could not move the previous data directory: {e}");
                    None
                }
            };
            // Owner-only data directory and files, whatever created them before (an earlier
            // version, the webview, a script) and after the move above, which keeps modes.
            for problem in private_fs::secure_data_dir(&dir) {
                eprintln!("tablemax: could not make private: {problem}");
            }
            settings::remove_stale_temp_files(&dir);
            // A data folder that cannot be written (read-only, full disk, locked, unreadable
            // store) does not stop the app (#593): the store opens read-only, or empty, refuses
            // every change, and the first window says why (`data_folder_notice`).
            let store = ConnectionStore::open_or_degraded(&dir.join("app.db"))?;
            if let Some(problem) = store.problem() {
                eprintln!(
                    "tablemax: the data folder {} cannot be written ({problem:?}): nothing will be saved this session",
                    dir.display()
                );
            }
            // Both rewrite what the store lists: only on a store that can be written (an empty
            // stand-in for an unreadable one would have every parked query deleted). They run
            // at the next start that can.
            if store.problem().is_none() {
                if let Some(from) = moved_from
                    && let Err(e) = migrate::rebase_sqlite_paths(&store, &from, &dir)
                {
                    eprintln!("tablemax: could not update SQLite paths after the move: {}", e.message);
                }
                // Before any command: the saved queries of a connection delete the app did not
                // live to finish go back to their connection, or away with it.
                for problem in saved_queries::recover_parked(&dir.join("queries"), |id| store.exists(id)) {
                    eprintln!("tablemax: could not recover saved queries: {problem}");
                }
            }
            let known_hosts = KnownHosts {
                system: app
                    .path()
                    .home_dir()
                    .ok()
                    .map(|home| home.join(".ssh").join("known_hosts")),
                app: dir.join("known_hosts"),
            };
            app.manage(
                SessionManager::new(Arc::new(store), Arc::new(KeyringSecretStore), known_hosts)
                    .with_queries_dir(dir.join("queries")),
            );
            app.manage(close_gate::CloseGate::default());
            app.manage(windows::WindowRegistry::default());
            // The main window, built here rather than by Tauri (`"create": false`), last so
            // its page finds the state managed: with the saved title bar from its first frame
            // (its page told which, `build_window`) and the saved interface size before the
            // page shows.
            let saved = settings::load(&dir.join("settings.json"));
            let config = commands::main_window_config(&app.config().app.windows, &saved)
                .ok_or("tauri.conf.json has no window labelled \"main\"")?;
            let main = commands::build_window(app.handle(), &config)?;
            app.state::<windows::WindowRegistry>().opened(main.label());
            commands::apply_window_zoom(&main, &saved);
            // On macOS the Dock's Quit, Apple events, log out, restart and shut down ask the
            // pages first, as ⌘Q does (`terminate.rs`); elsewhere this does nothing.
            terminate::install(app.handle());
            Ok(())
        })
        // Closing a window waits for its page to flush its session (`on_window_event`).
        .on_window_event(on_window_event)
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
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            on_run_event(app, &event);
        });
}

/// What every window event does (`run`'s `on_window_event`; also `tests/macos_terminate.rs`).
/// Closing a window waits for its page to flush its session (see `close_gate`, one gate per
/// window); a 2 s fallback closes anyway, unless the page holds the close while it asks
/// about pending grid changes. The registry follows the open windows and their focus; a
/// destroyed window leaves neither an entry nor a gate behind, and what it held is closed:
/// its workspaces, SQL sessions, transfers and tunnels.
pub fn on_window_event<R: tauri::Runtime>(window: &tauri::Window<R>, event: &tauri::WindowEvent) {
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
            window.state::<windows::WindowRegistry>().destroyed(window.label());
            window.state::<close_gate::CloseGate>().forget(window.label());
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
pub fn on_run_event<R: tauri::Runtime>(app: &tauri::AppHandle<R>, event: &tauri::RunEvent) -> bool {
    let mut held = false;
    if let tauri::RunEvent::ExitRequested { api, code, .. } = event {
        let open = windows::open_windows(app);
        held = close_gate::exit_requested(*code, &open)
            || terminate::exit_through_the_system(app, *code);
        if held {
            api.prevent_exit();
        }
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
