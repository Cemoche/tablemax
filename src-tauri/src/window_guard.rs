//! The window guard: every command passes it before it runs.
//!
//! A workspace belongs to the window that opened it (`manager`, "Windows"), and so do its
//! SQL sessions and its transfers. A command that names one of them is refused when it
//! comes from another window. The check sits in front of the whole command table
//! ([`GuardedCommands::guarded_invoke_handler`]) instead of in each command: a command
//! added later is covered without a line of its own, and none can be forgotten.
//!
//! - **Who calls** is the window Tauri received the call from
//!   (`invoke.message.webview_ref().window()`, exactly what the `tauri::Window` command
//!   argument is made of). Nothing a page sends names a window.
//! - **What it names** are the arguments called `workspaceId`, `sessionId` and `jobId`
//!   (and their snake_case spelling), at any depth of the arguments. The project's commands
//!   take them as `workspace_id`, `session_id` and `job_id`, which Tauri reads from those
//!   camelCase keys; `tests::every_registered_command_is_guarded` holds every registered
//!   command to these names.
//! - An id that names nothing open passes: the command then answers as it always did
//!   (`NotFound`, or nothing to do). So does a call with a bytes body, which no command with
//!   named arguments can be given.
//!
//! The refusal is `OpenInOtherWindow` with a fixed text (`manager::NOT_THIS_WINDOW`).

use serde_json::Value;
use tauri::ipc::{Invoke, InvokeBody};
use tauri::{Manager, Runtime};

use crate::error::{AppError, AppResult};
use crate::manager::SessionManager;

/// Checks the arguments of one call from the window `label`: every workspace, SQL session
/// and transfer job they name must be that window's (or not open at all).
pub fn check(manager: &SessionManager, label: &str, args: &Value) -> AppResult<()> {
    // A stack, not recursion: the depth of the arguments is the caller's choice.
    let mut pending = vec![args];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    match (key.as_str(), value) {
                        ("workspaceId" | "workspace_id", Value::String(id)) => {
                            manager.check_workspace_owner(label, id)?;
                        }
                        ("sessionId" | "session_id", Value::String(id)) => {
                            manager.check_session_owner(label, id)?;
                        }
                        ("jobId" | "job_id", Value::String(id)) => {
                            manager.check_job_owner(label, id)?;
                        }
                        (_, nested) => pending.push(nested),
                    }
                }
            }
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    Ok(())
}

/// Why this call must not run, if it must not.
fn refusal<R: Runtime>(invoke: &Invoke<R>) -> Option<AppError> {
    let InvokeBody::Json(args) = invoke.message.payload() else {
        return None;
    };
    let webview = invoke.message.webview_ref();
    // Not managed yet (the app is still starting): no workspace is open.
    let manager = webview.try_state::<SessionManager>()?;
    let window = webview.window();
    check(&manager, window.label(), args).err()
}

/// `commands` behind the guard: a refused call is rejected with its `AppError`, like an
/// error of the command itself, and never reaches the command.
pub fn guarded<R, F>(commands: F) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static
where
    R: Runtime,
    F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if let Some(refused) = refusal(&invoke) {
            invoke.resolver.reject(refused);
            return true;
        }
        commands(invoke)
    }
}

/// [`tauri::Builder::invoke_handler`] behind the window guard.
pub trait GuardedCommands<R: Runtime> {
    /// Registers `commands` (a `tauri::generate_handler!` table) behind [`guarded`].
    fn guarded_invoke_handler<F>(self, commands: F) -> Self
    where
        F: Fn(Invoke<R>) -> bool + Send + Sync + 'static;
}

impl<R: Runtime> GuardedCommands<R> for tauri::Builder<R> {
    fn guarded_invoke_handler<F>(self, commands: F) -> Self
    where
        F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
    {
        self.invoke_handler(guarded(commands))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::error::ErrorKind;
    use crate::manager::NOT_THIS_WINDOW;
    use crate::secrets::MemorySecretStore;
    use crate::ssh::known_hosts::KnownHosts;
    use crate::store::{ConnectionConfig, ConnectionStore};
    use crate::transfer::jobs::{JobGuard, JobKind};
    use crate::windows::MAIN;

    /// What one window holds: a workspace, a SQL session of it and a transfer job of it.
    struct Held {
        workspace: String,
        session: String,
        job: JobGuard,
    }

    struct Fx {
        _dir: tempfile::TempDir,
        mgr: SessionManager,
        main: Held,
        other: Held,
    }

    const OTHER: &str = "window-1";
    /// In the connection names and file names of the fixture: must never show in a refusal.
    const MARK: &str = "payroll";

    /// Two windows, each with a SQLite workspace (a file of its own), a SQL session and a
    /// running transfer job.
    async fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
        let known_hosts = KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        };
        let mgr = SessionManager::new(
            Arc::new(store),
            Arc::new(MemorySecretStore::new()),
            known_hosts,
        );
        let main = hold(&mgr, &dir, MAIN).await;
        let other = hold(&mgr, &dir, OTHER).await;
        Fx {
            _dir: dir,
            mgr,
            main,
            other,
        }
    }

    async fn hold(mgr: &SessionManager, dir: &tempfile::TempDir, label: &str) -> Held {
        let path = dir.path().join(format!("{MARK}-{label}.db"));
        rusqlite::Connection::open(&path).unwrap();
        // From JSON, as the page sends it: fields added later have their defaults.
        let config: ConnectionConfig = serde_json::from_value(json!({
            "id": "", "name": format!("{MARK} of {label}"), "color": "#888",
            "envTag": "local", "kind": "sqlite", "host": "", "port": 0, "user": "",
            "database": null, "sqlitePath": path.to_string_lossy(),
            "passwordMode": "none", "group": null,
        }))
        .unwrap();
        let saved = mgr.save_connection(config, None, None).await.unwrap();
        let ws = mgr
            .open_workspace_for(label, &saved.id, None, None, None)
            .await
            .unwrap();
        let session = mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let job = mgr
            .transfers()
            .begin(&ws.workspace_id, JobKind::Export)
            .unwrap();
        Held {
            workspace: ws.workspace_id,
            session,
            job,
        }
    }

    fn assert_refused(result: AppResult<()>, what: &str) {
        let e = result.expect_err(what);
        assert_eq!(
            (e.kind, e.message.as_str(), e.host.as_deref()),
            (ErrorKind::OpenInOtherWindow, NOT_THIS_WINDOW, None),
            "{what}"
        );
    }

    #[tokio::test]
    async fn a_window_reaches_only_its_own_workspaces_sessions_and_jobs() {
        let fx = fixture().await;
        for (caller, own, foreign) in [(MAIN, &fx.main, &fx.other), (OTHER, &fx.other, &fx.main)] {
            for (camel, snake, own_id, foreign_id) in [
                ("workspaceId", "workspace_id", &own.workspace, &foreign.workspace),
                ("sessionId", "session_id", &own.session, &foreign.session),
                ("jobId", "job_id", &own.job.id, &foreign.job.id),
            ] {
                for key in [camel, snake] {
                    check(&fx.mgr, caller, &json!({ key: own_id, "schema": null }))
                        .unwrap_or_else(|e| panic!("{caller} on its own {key}: {e:?}"));
                    assert_refused(
                        check(&fx.mgr, caller, &json!({ key: foreign_id, "schema": null })),
                        &format!("{caller} on a foreign {key}"),
                    );
                    // Wherever the id sits in the arguments.
                    for nested in [
                        json!({ "request": { key: foreign_id } }),
                        json!({ "requests": [{ "limit": 1 }, { key: foreign_id }] }),
                        json!([[{ "a": { "b": [{ key: foreign_id }] } }]]),
                    ] {
                        assert_refused(
                            check(&fx.mgr, caller, &nested),
                            &format!("{caller}, nested {key}: {nested}"),
                        );
                    }
                }
            }
            // One foreign id among the caller's own is enough.
            assert_refused(
                check(
                    &fx.mgr,
                    caller,
                    &json!({ "workspaceId": own.workspace, "sessionId": foreign.session }),
                ),
                "own workspace, foreign session",
            );
        }
    }

    #[tokio::test]
    async fn ids_that_name_nothing_open_pass() {
        let fx = fixture().await;
        for args in [
            json!({}),
            json!(null),
            json!("text"),
            json!({ "workspaceId": "nope", "sessionId": "nope", "jobId": "nope" }),
            json!({ "workspaceId": "" }),
            // Not ids: the command's own argument parsing answers these.
            json!({ "workspaceId": null, "sessionId": 7, "jobId": true }),
            // A connection is not a workspace: its commands work with nothing open, and
            // `workspace_open` has its own rule (`open_workspace_for`).
            json!({ "connectionId": fx.other.workspace, "id": fx.other.session }),
        ] {
            check(&fx.mgr, MAIN, &args).unwrap_or_else(|e| panic!("{args}: {e:?}"));
        }
        // Once the other window's workspace is closed, its ids name nothing any more.
        let Held {
            workspace,
            session,
            job,
        } = fx.other;
        // Its transfer ended: the close does not wait for it.
        drop(job);
        fx.mgr.close_workspace(&workspace).await.unwrap();
        check(
            &fx.mgr,
            MAIN,
            &json!({ "workspaceId": workspace, "sessionId": session }),
        )
        .unwrap();
    }

    /// A label is compared whole: nothing that merely looks like the owner's passes, and
    /// no label makes the guard panic.
    #[tokio::test]
    async fn only_the_exact_owner_label_passes() {
        let fx = fixture().await;
        let long = "w".repeat(10_000);
        for label in [
            "", " ", "Main", "MAIN", " main", "main ", "main\0", "mai", "main-1", "*", "window-*",
            "window-", "window-10", "window-1 ", "Window-1", "../main", long.as_str(),
        ] {
            for held in [&fx.main, &fx.other] {
                for args in [
                    json!({ "workspaceId": held.workspace }),
                    json!({ "sessionId": held.session }),
                    json!({ "jobId": held.job.id }),
                ] {
                    assert_refused(check(&fx.mgr, label, &args), &format!("{label:?}: {args}"));
                }
            }
        }
    }

    /// The refusal tells the caller nothing it did not send, and not even that: no id, no
    /// connection name, no file, no window label.
    #[tokio::test]
    async fn the_refusal_tells_nothing_about_the_other_window() {
        let fx = fixture().await;
        for args in [
            json!({ "workspaceId": fx.other.workspace }),
            json!({ "sessionId": fx.other.session }),
            json!({ "jobId": fx.other.job.id }),
        ] {
            let refused = check(&fx.mgr, MAIN, &args).unwrap_err();
            let wire = serde_json::to_string(&refused).unwrap();
            assert_eq!(
                wire,
                r#"{"kind":"openInOtherWindow","message":"This workspace is open in another window."}"#
            );
            let shown = format!("{wire} {refused} {refused:?}");
            for secret in [
                fx.other.workspace.as_str(),
                fx.other.session.as_str(),
                fx.other.job.id.as_str(),
                MARK,
                OTHER,
                ".db",
            ] {
                assert!(!shown.contains(secret), "{secret} in {shown}");
            }
        }
    }

    // ---- Every registered command, read from the sources ----

    /// The commands of the `generate_handler!` table in `lib.rs`, in order.
    fn registered_commands() -> Vec<&'static str> {
        let lib = include_str!("lib.rs");
        let from = lib
            .find("generate_handler![")
            .expect("lib.rs registers its commands with generate_handler!");
        let table = &lib[from + "generate_handler![".len()..];
        let table = &table[..table.find(']').unwrap()];
        table
            .lines()
            .map(|line| line.split("//").next().unwrap_or_default())
            .flat_map(|line| line.split(','))
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(|entry| {
                entry.strip_prefix("commands::").unwrap_or_else(|| {
                    panic!("{entry}: a command outside commands.rs; teach this test where it is")
                })
            })
            .collect()
    }

    /// The parameter names of the command function `name` in `commands.rs`.
    fn parameters(name: &str) -> Vec<String> {
        let source = include_str!("commands.rs");
        let from = ["pub async fn ", "pub fn "]
            .iter()
            .find_map(|prefix| source.find(&format!("{prefix}{name}(")).map(|at| at + prefix.len()))
            .unwrap_or_else(|| panic!("{name}: no such function in commands.rs"));
        let list = &source[from + name.len() + 1..];
        // Up to the parenthesis that closes the list; commas inside `<…>` or `(…)` belong
        // to a type.
        let (mut depth, mut current, mut names) = (0usize, String::new(), Vec::new());
        for c in list.chars() {
            match c {
                ')' if depth == 0 => break,
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    names.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
            current.push(c);
        }
        names.push(current);
        names
            .iter()
            .filter_map(|p| p.split(':').next())
            .map(|p| p.trim().trim_start_matches("mut ").to_string())
            .filter(|p| !p.is_empty())
            .collect()
    }

    fn camel(snake: &str) -> String {
        let mut parts = snake.split('_');
        let mut out = parts.next().unwrap_or_default().to_string();
        for part in parts {
            let mut chars = part.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        }
        out
    }

    /// The commands that named a workspace, a SQL session or a transfer job when the guard
    /// was written, each with the parameter that does. The test below checks every
    /// registered command, listed here or not; this list only makes sure it reads the
    /// sources right. A command added since needs no line here.
    const GUARDED_WHEN_WRITTEN: &[(&str, &str)] = &[
        ("workspace_close", "workspace_id"),
        ("workspace_throughput", "workspace_id"),
        ("schemas_list", "workspace_id"),
        ("objects_list", "workspace_id"),
        ("table_page", "workspace_id"),
        ("table_count", "workspace_id"),
        ("filters_preview_sql", "workspace_id"),
        ("table_info", "workspace_id"),
        ("table_ddl", "workspace_id"),
        ("changes_preview", "workspace_id"),
        ("changes_apply", "workspace_id"),
        ("changes_cancel", "workspace_id"),
        ("cell_value", "workspace_id"),
        ("sql_session_open", "workspace_id"),
        ("sql_session_close", "session_id"),
        ("sql_execute", "session_id"),
        ("sql_cancel", "session_id"),
        ("schema_graph", "session_id"),
        ("catalog_get", "workspace_id"),
        ("routines_list", "workspace_id"),
        ("databases_list", "workspace_id"),
        ("workspace_switch_database", "workspace_id"),
        ("transfer_cancel", "job_id"),
    ];

    /// For every command of the table in `lib.rs`: a parameter that names a workspace, a
    /// SQL session or a transfer job has the name the guard reads, and a call that puts
    /// another window's id there is refused (and passes for its owner). The same call as
    /// the page makes it: the key is the one `src/lib/ipc.ts` sends.
    #[tokio::test]
    async fn every_registered_command_is_guarded() {
        let fx = fixture().await;
        let ipc = include_str!("../../src/lib/ipc.ts");
        let commands = registered_commands();
        assert!(commands.len() >= 58, "{} commands read from lib.rs", commands.len());
        let mut guarded = Vec::new();
        for command in &commands {
            for param in parameters(command) {
                let foreign = match param.as_str() {
                    "workspace_id" => &fx.other.workspace,
                    "session_id" => &fx.other.session,
                    "job_id" => &fx.other.job.id,
                    other => {
                        let lower = other.to_lowercase();
                        assert!(
                            !["workspace", "session", "job"].iter().any(|w| lower.contains(w)),
                            "{command}({other}): a parameter that names a workspace, a SQL session \
                             or a transfer job must be called workspace_id, session_id or job_id: \
                             the window guard (window_guard.rs) reads those names"
                        );
                        continue;
                    }
                };
                let key = camel(&param);
                let args = json!({ key.as_str(): foreign, "confirmed": true });
                assert_refused(check(&fx.mgr, MAIN, &args), &format!("{command}: {args}"));
                check(&fx.mgr, OTHER, &args).unwrap_or_else(|e| panic!("{command}: {e:?}"));
                // The page's wrapper sends that key.
                if let Some(at) = ipc.find(&format!("\"{command}\"")) {
                    let call = &ipc[at..];
                    let call = &call[..call.find(')').unwrap()];
                    assert!(call.contains(&key), "ipc.ts, {command}: no {key} in `{call}`");
                }
                guarded.push((*command, param));
            }
        }
        for (command, param) in GUARDED_WHEN_WRITTEN {
            assert!(
                guarded.iter().any(|(c, p)| c == command && p == param),
                "{command}({param}) is no longer read as guarded: {guarded:?}"
            );
        }
        // Opening is not a command on a workspace: its own rule is in the manager, and the
        // window it opens for is the caller's.
        assert_eq!(parameters("workspace_open")[0], "window");
        assert_eq!(camel("workspace_id"), "workspaceId");
    }

    /// The table is registered behind the guard, and nowhere else.
    #[test]
    fn the_command_table_sits_behind_the_guard() {
        let lib = include_str!("lib.rs");
        assert_eq!(lib.matches("generate_handler![").count(), 1);
        assert_eq!(
            lib.matches(".guarded_invoke_handler(tauri::generate_handler![").count(),
            1,
            "the command table goes through window_guard::GuardedCommands"
        );
        assert!(!lib.contains(".invoke_handler("), "a second handler would bypass the guard");
        // And the guard takes the caller from Tauri, like the `tauri::Window` argument.
        let guard = include_str!("window_guard.rs");
        let refusal = &guard[guard.find("fn refusal<").unwrap()..];
        let refusal = &refusal[..refusal.find("\n}\n").unwrap()];
        assert!(refusal.contains("invoke.message.webview_ref()"), "{refusal}");
        assert!(refusal.contains("check(&manager, window.label(), args)"), "{refusal}");
    }
}
