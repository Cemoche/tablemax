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
//! - **What is refused**: a call whose JSON arguments contain, anywhere, a string equal to
//!   an id another window holds ([`SessionManager::ids_of_other_windows`]: its open
//!   workspaces, their SQL sessions, their running transfer jobs). Any string: the value of
//!   any key, an object key, an array item at any depth. The name of the argument does not
//!   matter, nor whether a struct was sent as an object or, as serde also accepts, as an
//!   array of its fields. Ids are random UUIDs the backend makes: no other argument equals
//!   one by accident, and if one did the call would be refused, not let through.
//! - **What is not seen**: an id inside a string (a JSON document passed as text, a SQL
//!   statement), and anything that is not one of those three ids (a connection id: its
//!   commands work with nothing open, and `workspace_open` has its own rule). A session
//!   kind kept outside `SessionManager`'s session table would not be known either: it must
//!   register there, or `ids_of_other_windows` must learn it.
//! - **A bytes body** (`InvokeBody::Raw`, which a command reads through
//!   `tauri::ipc::Request`) cannot be inspected: it is refused, except for the commands of
//!   [`RAW_BODY_COMMANDS`], each listed there because it carries no such id in its body or
//!   its headers. `tests::every_registered_command_is_guarded` holds every registered
//!   command that takes a `Request` to that list.
//! - An id that names nothing open passes: the command then answers as it always did
//!   (`NotFound`, or nothing to do).
//!
//! The refusal is `OpenInOtherWindow` with a fixed text (`manager::NOT_THIS_WINDOW`).
//!
//! Tauri: `tauri::ipc::Invoke` is documented as not stable, and `InvokeBody` is matched
//! here without a catch-all arm, so `Cargo.toml` pins tauri to the exact version this was
//! written and tested against. Moving it is a deliberate change: a new body kind then fails
//! to compile here until it is given a rule, and `tests::mock_app::guard_in_a_tauri_app`
//! runs the guard through Tauri's own IPC entry point with two windows.

use serde_json::Value;
use tauri::ipc::{Invoke, InvokeBody};
use tauri::{Manager, Runtime};

use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{NOT_THIS_WINDOW, SessionManager};

/// The commands that may be called with a bytes body (they take a `tauri::ipc::Request`),
/// which the guard cannot read. A command goes here only when neither its body nor its
/// headers carry a workspace, SQL session or transfer job id; say why next to its name.
pub const RAW_BODY_COMMANDS: &[&str] = &[
    // The body is a diagram image (PNG or SVG bytes); the headers are the image format and
    // a suggested file name (`transfer::image::parse_headers` reads nothing else). It takes
    // no workspace, SQL session or transfer job id and opens no connection, so there is
    // nothing of another window's to reach; its save dialog opens over the calling window.
    "diagram_export_save",
];

/// A bytes body sent to a command that is not in [`RAW_BODY_COMMANDS`].
pub const RAW_BODY_REFUSED: &str = "this command does not take a bytes body";

/// Checks the JSON arguments of one call from the window `label`: no string in them, at
/// any depth, is an id another window holds.
pub fn check(manager: &SessionManager, label: &str, args: &Value) -> AppResult<()> {
    let foreign = manager.ids_of_other_windows(label);
    // One window holds everything (the usual case): nothing to look for.
    let Some(longest) = foreign.iter().map(String::len).max() else {
        return Ok(());
    };
    let is_foreign = |text: &str| text.len() <= longest && foreign.contains(text);
    if any_string(args, is_foreign) {
        return Err(AppError::new(
            ErrorKind::OpenInOtherWindow,
            NOT_THIS_WINDOW,
        ));
    }
    Ok(())
}

/// Whether `f` holds for a string of `args`: a value, an object key or an array item, at
/// any depth. Stops at the first one. Also how `ipc_boundary` reads what a call names.
pub(crate) fn any_string(args: &Value, mut f: impl FnMut(&str) -> bool) -> bool {
    // A stack, not recursion: the depth of the arguments is the caller's choice.
    let mut pending = vec![args];
    while let Some(value) = pending.pop() {
        let found = match value {
            Value::String(text) => f(text),
            Value::Array(items) => {
                pending.extend(items);
                false
            }
            Value::Object(fields) => {
                pending.extend(fields.values());
                fields.keys().any(|key| f(key))
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => false,
        };
        if found {
            return true;
        }
    }
    false
}

/// The rule for a bytes body: only the commands of `allowed` may be called with one.
fn check_raw_body(command: &str, allowed: &[&str]) -> AppResult<()> {
    if allowed.contains(&command) {
        Ok(())
    } else {
        Err(AppError::new(ErrorKind::Invalid, RAW_BODY_REFUSED))
    }
}

/// Why this call must not run, if it must not.
fn refusal<R: Runtime>(invoke: &Invoke<R>) -> Option<AppError> {
    // No catch-all arm: a body kind Tauri adds must be given its rule here.
    match invoke.message.payload() {
        InvokeBody::Raw(_) => check_raw_body(invoke.message.command(), RAW_BODY_COMMANDS).err(),
        InvokeBody::Json(args) => {
            let webview = invoke.message.webview_ref();
            // Not managed yet (the app is still starting): no workspace is open.
            let manager = webview.try_state::<SessionManager>()?;
            let window = webview.window();
            check(&manager, window.label(), args).err()
        }
    }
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

/// [`tauri::Builder::invoke_handler`] behind the window guard and the panic boundary.
pub trait GuardedCommands<R: Runtime> {
    /// Registers `commands` (a `tauri::generate_handler!` table) behind [`guarded`], itself
    /// behind [`crate::ipc_boundary::answered`]: every call is answered, even when its
    /// command panics.
    fn guarded_invoke_handler<F>(self, commands: F) -> Self
    where
        F: Fn(Invoke<R>) -> bool + Send + Sync + 'static;
}

impl<R: Runtime> GuardedCommands<R> for tauri::Builder<R> {
    fn guarded_invoke_handler<F>(self, commands: F) -> Self
    where
        F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
    {
        self.invoke_handler(crate::ipc_boundary::answered(guarded(commands)))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;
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

    impl Held {
        fn ids(&self) -> [&str; 3] {
            [&self.workspace, &self.session, &self.job.id]
        }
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
            for (own_id, foreign_id) in own.ids().into_iter().zip(foreign.ids()) {
                // Under the name the commands use, in both spellings, and under any other.
                for key in [
                    "workspaceId",
                    "workspace_id",
                    "sessionId",
                    "session_id",
                    "jobId",
                    "job_id",
                    "id",
                    "connectionId",
                    "target",
                    "",
                ] {
                    check(&fx.mgr, caller, &json!({ key: own_id, "schema": null }))
                        .unwrap_or_else(|e| panic!("{caller} on its own id as {key:?}: {e:?}"));
                    assert_refused(
                        check(&fx.mgr, caller, &json!({ key: foreign_id, "schema": null })),
                        &format!("{caller} on a foreign id as {key:?}"),
                    );
                }
                // Wherever the id sits in the arguments: nested, in a list, alone, as a key.
                for args in [
                    json!({ "request": { "workspaceId": foreign_id } }),
                    json!({ "requests": [{ "limit": 1 }, { "target": foreign_id }] }),
                    json!([[{ "a": { "b": [{ "c": foreign_id }] } }]]),
                    json!({ "request": [foreign_id, 10] }),
                    json!({ "ids": [own_id, foreign_id] }),
                    json!(foreign_id),
                    json!({ foreign_id: true }),
                    json!({ "byId": { foreign_id: { "limit": 1 } } }),
                ] {
                    assert_refused(check(&fx.mgr, caller, &args), &format!("{caller}: {args}"));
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

    /// serde builds a derived struct from a JSON array as well as from an object, by
    /// position, and `deny_unknown_fields` says nothing about arrays: a request struct that
    /// carries a workspace id must be covered in both forms.
    #[tokio::test]
    async fn a_struct_sent_as_an_array_is_covered_too() {
        #[derive(Debug, Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Request {
            workspace_id: String,
            limit: u32,
        }
        let fx = fixture().await;
        let foreign = &fx.other.workspace;
        for args in [
            json!({ "request": [foreign, 10] }),
            json!({ "request": { "workspaceId": foreign, "limit": 10 } }),
            json!({ "outer": { "request": [foreign, 10] } }),
        ] {
            // What a command taking `request: Request` would be handed…
            let sent = args.get("request").unwrap_or(&args["outer"]["request"]);
            let request = Request::deserialize(sent).unwrap();
            assert_eq!((&request.workspace_id, request.limit), (foreign, 10));
            // …never reaches it from another window, and does from the owner.
            assert_refused(check(&fx.mgr, MAIN, &args), &args.to_string());
            check(&fx.mgr, OTHER, &args).unwrap();
        }
    }

    #[tokio::test]
    async fn ids_that_name_nothing_open_pass() {
        let fx = fixture().await;
        let inside_text = format!("SELECT '{}'", fx.other.workspace);
        for args in [
            json!({}),
            json!(null),
            json!("text"),
            json!({ "workspaceId": "nope", "sessionId": "nope", "jobId": "nope" }),
            json!({ "workspaceId": "" }),
            json!({ "workspaceId": null, "sessionId": 7, "jobId": true }),
            // The other window's label and the caller's own ids are not foreign ids.
            json!({ "label": OTHER, "ids": fx.main.ids() }),
            // Known limit: an id inside a longer string is not looked for.
            json!({ "statements": [inside_text] }),
        ] {
            check(&fx.mgr, MAIN, &args).unwrap_or_else(|e| panic!("{args}: {e:?}"));
        }
        // Once the other window's workspace is closed, its ids name nothing any more, and
        // with one window left nothing is foreign.
        let Held {
            workspace,
            session,
            job,
        } = fx.other;
        let job_id = job.id.clone();
        // Its transfer ended: the close does not wait for it.
        drop(job);
        fx.mgr.close_workspace(&workspace).await.unwrap();
        check(
            &fx.mgr,
            MAIN,
            &json!({ "workspaceId": workspace, "sessionId": session, "jobId": job_id }),
        )
        .unwrap();
        assert!(fx.mgr.ids_of_other_windows(MAIN).is_empty());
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
                for id in held.ids() {
                    assert_refused(check(&fx.mgr, label, &json!({ "id": id })), &format!("{label:?}"));
                }
            }
        }
    }

    /// The refusal tells the caller nothing it did not send, and not even that: no id, no
    /// connection name, no file, no window label.
    #[tokio::test]
    async fn the_refusal_tells_nothing_about_the_other_window() {
        let fx = fixture().await;
        for id in fx.other.ids() {
            let refused = check(&fx.mgr, MAIN, &json!({ "workspaceId": id })).unwrap_err();
            let wire = serde_json::to_string(&refused).unwrap();
            assert_eq!(
                wire,
                r#"{"kind":"openInOtherWindow","message":"This workspace is open in another window."}"#
            );
            let shown = format!("{wire} {refused} {refused:?}");
            for secret in fx.other.ids().into_iter().chain([MARK, OTHER, ".db"]) {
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

    /// The parameters of the command function `name` in `source`, as (name, type).
    fn parameters_in(source: &str, name: &str) -> Vec<(String, String)> {
        let from = ["pub async fn ", "pub fn "]
            .iter()
            .find_map(|prefix| source.find(&format!("{prefix}{name}(")).map(|at| at + prefix.len()))
            .unwrap_or_else(|| panic!("{name}: no such function in commands.rs"));
        let list = &source[from + name.len() + 1..];
        // Up to the parenthesis that closes the list; commas inside `<…>` or `(…)` belong
        // to a type.
        let (mut depth, mut current, mut all) = (0usize, String::new(), Vec::new());
        for c in list.chars() {
            match c {
                ')' if depth == 0 => break,
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    all.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
            current.push(c);
        }
        all.push(current);
        all.iter()
            .filter_map(|p| p.split_once(':'))
            .map(|(name, ty)| {
                let name = name.trim().trim_start_matches("mut ").to_string();
                (name, ty.split_whitespace().collect::<String>())
            })
            .collect()
    }

    fn parameters(name: &str) -> Vec<(String, String)> {
        parameters_in(include_str!("commands.rs"), name)
    }

    /// The type is Tauri's `Request` (the raw call: bytes body and headers), under any path.
    fn is_raw_request(ty: &str) -> bool {
        let base = ty.trim_start_matches('&').split('<').next().unwrap_or_default();
        base.rsplit("::").next() == Some("Request")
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
        ("workspace_reconnect", "workspace_id"),
        ("workspace_throughput", "workspace_id"),
        ("schemas_list", "workspace_id"),
        ("objects_list", "workspace_id"),
        ("table_page", "workspace_id"),
        ("table_count", "workspace_id"),
        ("table_count_cancel", "workspace_id"),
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

    /// For every command of the table in `lib.rs` and every parameter it reads from the
    /// call, whatever its name: the call as the page sends it (camelCase key) with another
    /// window's workspace, session or job id there is refused, and passes for its owner. And
    /// no registered command takes the raw call (`tauri::ipc::Request`, which the guard
    /// cannot read) unless it is in `RAW_BODY_COMMANDS`.
    #[tokio::test]
    async fn every_registered_command_is_guarded() {
        let fx = fixture().await;
        let commands = registered_commands();
        assert!(commands.len() >= 60, "{} commands read from lib.rs", commands.len());
        let mut named = Vec::new();
        let mut raw = Vec::new();
        for command in &commands {
            for (param, ty) in parameters(command) {
                if is_raw_request(&ty) {
                    raw.push(*command);
                    continue;
                }
                let key = camel(&param);
                for foreign in fx.other.ids() {
                    let args = json!({ key.as_str(): foreign });
                    assert_refused(check(&fx.mgr, MAIN, &args), &format!("{command}: {args}"));
                    check(&fx.mgr, OTHER, &args).unwrap_or_else(|e| panic!("{command}: {e:?}"));
                }
                if ["workspace_id", "session_id", "job_id"].contains(&param.as_str()) {
                    named.push((*command, param));
                }
            }
        }
        for (command, param) in GUARDED_WHEN_WRITTEN {
            assert!(
                named.iter().any(|(c, p)| c == command && p == param),
                "{command}({param}) is no longer read from commands.rs: {named:?}"
            );
        }
        // A bytes body is refused for every command but the listed ones, and the list
        // holds exactly the registered commands that take the raw call.
        assert_eq!(
            raw, RAW_BODY_COMMANDS,
            "a command that takes tauri::ipc::Request is invisible to the window guard: add it \
             to window_guard::RAW_BODY_COMMANDS only if neither its body nor its headers carry \
             a workspace, SQL session or transfer job id (and remove it when it goes)"
        );
        for command in &commands {
            let refused = check_raw_body(command, RAW_BODY_COMMANDS).is_err();
            assert_eq!(refused, !raw.contains(command), "{command}");
        }
        // Opening is not a command on a workspace: its own rule is in the manager, and the
        // window it opens for is the caller's.
        assert_eq!(parameters("workspace_open")[0].0, "window");
        assert_eq!(camel("workspace_id"), "workspaceId");
    }

    /// The rule the test above applies, on signatures it would have to catch.
    #[test]
    fn a_command_taking_the_raw_call_needs_the_allowlist() {
        let source = "\
pub async fn diagram_export_save(\n    state: State<'_, SessionManager>,\n    request: tauri::ipc::Request<'_>,\n) -> AppResult<()> {\n}\n\
pub fn upload(request: Request<'_>, name: String) {}\n\
pub fn borrowed(request: &ipc::Request) {}\n\
pub async fn table_page(state: State<'_, SessionManager>, workspace_id: String, request: PageRequest) {}\n";
        let raw = |name: &str| {
            parameters_in(source, name)
                .iter()
                .filter(|(_, ty)| is_raw_request(ty))
                .map(|(param, _)| param.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(raw("diagram_export_save"), ["request"]);
        assert_eq!(raw("upload"), ["request"]);
        assert_eq!(raw("borrowed"), ["request"]);
        // A request struct of the project is JSON: the guard reads it.
        assert!(raw("table_page").is_empty());
        assert_eq!(
            parameters_in(source, "table_page")[2],
            ("request".to_string(), "PageRequest".to_string())
        );

        // Listed: let through. Anything else: refused, whatever the bytes.
        check_raw_body("diagram_export_save", &["diagram_export_save"]).unwrap();
        for command in ["diagram_export_save", "table_page", "", "Diagram_export_save"] {
            let e = check_raw_body(command, &["upload"]).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, RAW_BODY_REFUSED)
            );
            assert!(check_raw_body(command, &[]).is_err());
        }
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
        // tauri is pinned: the guard matches `InvokeBody` without a catch-all arm and uses
        // `ipc::Invoke`, which Tauri does not promise to keep.
        let manifest = include_str!("../Cargo.toml");
        assert_eq!(manifest.matches("\ntauri = { version = \"=").count(), 2, "exact, twice");
    }

    // ---- The guard in a Tauri app (mock runtime): invoke → window label → refusal ----
    //
    // Not on Windows: a test binary that builds a Tauri app imports entry points of the
    // Common Controls library version 6, which only the manifest tauri-build embeds in the
    // app binary selects; without it the test binary does not start at all
    // (STATUS_ENTRYPOINT_NOT_FOUND). The guard and Tauri's IPC entry are the same code on
    // every platform, and Linux and macOS run this.
    #[cfg(not(windows))]
    mod mock_app {
        use super::*;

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

        /// Two windows of a real Tauri app (mock runtime), commands registered behind the
        /// guard as in `lib.rs`: the caller is the window the call came from, a foreign id is
        /// refused before the command runs, and a bytes body is refused.
        #[test]
        fn guard_in_a_tauri_app() {
            // The fixture needs a runtime; the IPC calls below are synchronous.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let Fx {
                _dir,
                mgr,
                main,
                other,
            } = runtime.block_on(fixture());
            let app = tauri::test::mock_builder()
                .guarded_invoke_handler(tauri::generate_handler![probe, probe_request])
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            app.manage(mgr);
            let window = |label: &str| {
                tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                    .build()
                    .unwrap()
            };
            let (main_window, other_window) = (window(MAIN), window(OTHER));
            let refused = json!({ "kind": "openInOtherWindow", "message": NOT_THIS_WINDOW });

            for (caller, own, foreign) in [(&main_window, &main, &other), (&other_window, &other, &main)] {
                let ws = |held: &Held| json!({ "workspaceId": held.workspace });
                assert_eq!(
                    invoke(caller, "probe", InvokeBody::Json(ws(own))).as_ref(),
                    Ok(&own.workspace)
                );
                assert_eq!(invoke(caller, "probe", InvokeBody::Json(ws(foreign))), Err(refused.clone()));
                // A request struct, as an object and as an array of its fields.
                for (form, held, expected) in [
                    (json!({ "workspaceId": own.workspace, "limit": 3 }), own, None),
                    (json!([own.workspace, 3]), own, None),
                    (json!({ "workspaceId": foreign.workspace, "limit": 3 }), foreign, Some(&refused)),
                    (json!([foreign.workspace, 3]), foreign, Some(&refused)),
                ] {
                    let answer = invoke(caller, "probe_request", InvokeBody::Json(json!({ "request": form })));
                    match expected {
                        None => assert_eq!(answer, Ok(format!("{}:3", held.workspace))),
                        Some(refusal) => assert_eq!(answer.as_ref(), Err(refusal)),
                    }
                }
                // A bytes body: refused by the guard, with its own error.
                assert_eq!(
                    invoke(caller, "probe", InvokeBody::Raw(foreign.workspace.clone().into_bytes())),
                    Err(json!({ "kind": "invalid", "message": RAW_BODY_REFUSED }))
                );
            }
            // An id that names nothing open reaches the command, which answers it.
            assert_eq!(
                invoke(&main_window, "probe", InvokeBody::Json(json!({ "workspaceId": "nope" }))),
                Ok("nope".to_string())
            );
            drop((main, other));
        }
    }
}
