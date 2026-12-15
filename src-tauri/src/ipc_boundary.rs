//! The panic boundary: every command call is answered, even when its command panics.
//!
//! Without it (tauri 2.12, #579), a panic leaves the page's `invoke` in one of two states:
//!
//! - **An `async` command** runs in a task that `InvokeResolver::respond_async_serialized`
//!   spawns on the async runtime and never joins. Tokio catches the panic and drops the
//!   task's future, and with it the resolver, which has no `Drop` that answers: the IPC
//!   responder (wry's custom-protocol responder, which has none either) is dropped and the
//!   page's request stays pending for ever.
//! - **A sync command** runs inside the invoke handler, called from the webview's IPC
//!   callback on the main thread; the panic would unwind into the webview library's
//!   `extern "C"` callback, where Rust aborts the whole process.
//!
//! Tauri builds an invoke's resolver in one place only, `Webview::on_message`, around a
//! responder it is handed. So the handler does not run the command on the call Tauri gave
//! it: it sends the same command again through `on_message` with a responder of its own
//! ([`Pending`]), on the same webview, with the same body and headers. That responder
//! passes the command's answer on to the page's call unchanged; dropped without an answer
//! (the command's task panicked, or dropped its resolver for any reason), it answers the
//! page's call with [`AppError::internal`] instead. The second pass is recognised by a flag
//! of the calling thread ([`SECOND_PASS`]: `on_message` runs the handler synchronously) and
//! runs the command table under `catch_unwind`, so a sync command's panic stops there.
//!
//! - **What the page gets**: `{kind: "io", message: INTERNAL_ERROR}`, at once (the reject
//!   happens while the panicking task is torn down). Never the panic's text, which can
//!   quote SQL, server data, a path or a secret; nothing is logged here (the app keeps no
//!   log; Rust's default panic hook still prints the panic on stderr, as before).
//! - **The state the command was working on**: [`SessionManager::quarantine`] marks the
//!   browse connection of every workspace the call named lost, and every SQL session it
//!   named lost and closes it. The std locks the panic may have poisoned are recovered by
//!   their owners (`unwrap_or_else(PoisonError::into_inner)`, each with its reason); the
//!   tokio locks are released by the unwinding.
//! - **What is not covered**: work a command hands to a task of its own and does not wait
//!   for (a transfer job: it reports its own final event, `transfer::export::FinalEvent`),
//!   and a panic in a plugin's command (they do not go through the app's handler).
//! - **Second pass**: `on_message` checks the invoke key and the command's access again;
//!   the URL it is given is the app's own (`LOCAL_URL`), as the first pass already found
//!   the caller's (the app loads no remote content). The window guard and the command run
//!   in the second pass, on the webview Tauri received the call from.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use tauri::ipc::{CallbackFn, Invoke, InvokeBody, InvokeResolver, InvokeResponse};
use tauri::webview::InvokeRequest;
use tauri::{Manager, Runtime, Webview};

use crate::error::AppError;
use crate::manager::SessionManager;

thread_local! {
    /// Set while this thread sends a call through `on_message` a second time: the handler
    /// it reaches then runs the command instead of sending it again.
    static SECOND_PASS: Cell<bool> = const { Cell::new(false) };
}

/// The app's own URL, which `on_message` reads as local (`tauri://localhost`, or
/// `http://tauri.localhost` where custom protocols are served over http).
const LOCAL_URL: &str = if cfg!(any(windows, target_os = "android")) {
    "http://tauri.localhost"
} else {
    "tauri://localhost"
};

/// `commands` (a `generate_handler!` table, behind the window guard) behind the panic
/// boundary: every call is answered, a panicking one with [`AppError::internal`].
pub fn answered<R, F>(commands: F) -> impl Fn(Invoke<R>) -> bool + Send + Sync + 'static
where
    R: Runtime,
    F: Fn(Invoke<R>) -> bool + Send + Sync + 'static,
{
    move |invoke| {
        if SECOND_PASS.replace(false) {
            // A sync command's panic stops here; the call's `Pending` answers it once the
            // resolver it was given is dropped (by the unwinding, or by `on_message`).
            return catch_unwind(AssertUnwindSafe(|| commands(invoke))).unwrap_or(true);
        }
        send_again(invoke);
        // Answered by the second pass, an unknown command included ("not found").
        true
    }
}

/// Sends `invoke` through `on_message` again, its answer going to `invoke`'s resolver.
fn send_again<R: Runtime>(invoke: Invoke<R>) {
    let Invoke {
        message, resolver, ..
    } = invoke;
    let webview = message.webview();
    let named = named_by(&webview, message.payload());
    let request = InvokeRequest {
        cmd: message.command().to_string(),
        // The page's own callbacks stay with `resolver`; these are never used.
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: LOCAL_URL.parse().expect("a valid URL"),
        body: message.payload().clone(),
        headers: message.headers().clone(),
        invoke_key: webview.app_handle().invoke_key().to_string(),
    };
    let pending = Pending {
        resolver: Some(resolver),
        webview: webview.clone(),
        named,
    };
    SECOND_PASS.set(true);
    // `on_message` returns before the handler only on an invoke key it does not expect or
    // a command access it refuses. Neither happens here: the key is the app's own, and the
    // access is resolved for the app's own URL, as the first pass resolved it for the
    // caller's (an app command is checked only for a remote URL or with an app ACL
    // manifest, which `build.rs` does not make). If it ever did, the dropped `Pending`
    // would answer "internal error" and quarantine what the call named: wrong for a call
    // that did not panic, but never a call left pending.
    webview.on_message(
        request,
        Box::new(move |_, _, response, _, _| pending.answer(response)),
    );
    // Left set only when `on_message` returned before the handler.
    SECOND_PASS.set(false);
}

/// What a call names that [`SessionManager::quarantine`] would act on: only the ids of
/// open workspaces and SQL sessions found in its JSON arguments
/// ([`SessionManager::ids_named`]), never a copy of the arguments (a bulk paste, a large
/// cell); nothing for a bytes body.
pub(crate) fn named_by<R: Runtime>(webview: &Webview<R>, body: &InvokeBody) -> Vec<String> {
    match (body, webview.try_state::<SessionManager>()) {
        (InvokeBody::Json(args), Some(manager)) => manager.ids_named(args),
        _ => Vec::new(),
    }
}

/// The page's call, until the command answers it. Dropped unanswered: the command panicked.
struct Pending<R: Runtime> {
    resolver: Option<InvokeResolver<R>>,
    webview: Webview<R>,
    /// What the call named ([`named_by`]), for [`SessionManager::quarantine`].
    named: Vec<String>,
}

impl<R: Runtime> Pending<R> {
    fn answer(mut self, response: InvokeResponse) {
        if let Some(resolver) = self.resolver.take() {
            match response {
                InvokeResponse::Ok(body) => resolver.resolve(body),
                InvokeResponse::Err(error) => resolver.invoke_error(error),
            }
        }
    }
}

impl<R: Runtime> Drop for Pending<R> {
    fn drop(&mut self) {
        let Some(resolver) = self.resolver.take() else {
            return;
        };
        // Before the answer: a call the page sends next on the same session must already
        // find it lost.
        if let Some(manager) = self.webview.try_state::<SessionManager>() {
            tauri::async_runtime::spawn(manager.quarantine(&self.named));
        }
        resolver.reject(AppError::internal());
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn the_local_url_is_valid() {
        let url: tauri::Url = LOCAL_URL.parse().unwrap();
        assert!(url.scheme() == "tauri" || url.scheme() == "http");
    }

    /// The boundary in a Tauri app (mock runtime), through Tauri's own IPC entry point.
    /// Not on Windows: see `window_guard::tests::mock_app`.
    #[cfg(not(windows))]
    pub(crate) mod mock_app {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        use serde_json::json;

        use super::*;
        use crate::error::{AppResult, ErrorKind, INTERNAL_ERROR};

        /// What a panic could carry: it must never reach the page.
        pub(crate) const PAYLOAD: &str = "SELECT password FROM users -- /home/demo/secret";

        /// The page's whole wait for an answer: far above what a prompt answer takes.
        const BOUND: Duration = Duration::from_secs(10);

        #[tauri::command]
        fn ok_sync(n: u32) -> u32 {
            n + 1
        }

        #[tauri::command]
        async fn ok_async(n: u32) -> AppResult<u32> {
            Ok(n + 1)
        }

        #[tauri::command]
        fn err_sync() -> AppResult<()> {
            Err(AppError::new(ErrorKind::Invalid, "refused"))
        }

        #[tauri::command]
        fn panic_sync() -> u32 {
            panic!("{PAYLOAD}")
        }

        #[tauri::command]
        async fn panic_async(n: u32) -> AppResult<u32> {
            tokio::task::yield_now().await;
            if n > 0 {
                panic!("{PAYLOAD}");
            }
            Ok(n)
        }

        #[tauri::command]
        async fn panic_blocking() -> AppResult<u32> {
            crate::manager::blocking(|| -> AppResult<u32> { panic!("{PAYLOAD}") }).await
        }

        /// Streams on a channel, then answers or panics (`sql_execute`'s shape).
        #[tauri::command]
        async fn stream(on_event: tauri::ipc::Channel<u32>, n: u32) -> AppResult<u32> {
            for i in 0..n {
                on_event
                    .send(i)
                    .map_err(|_| AppError::new(ErrorKind::Io, "channel"))?;
            }
            if n > 2 {
                panic!("{PAYLOAD}");
            }
            Ok(n)
        }

        /// Under the name of the command the window guard lets a bytes body reach.
        #[tauri::command(rename = "diagram_export_save")]
        fn raw_len(request: tauri::ipc::Request<'_>) -> usize {
            match request.body() {
                InvokeBody::Raw(bytes) => bytes.len(),
                InvokeBody::Json(_) => 0,
            }
        }

        /// A mock app with `commands` behind the guard and the boundary, as in `lib.rs`, and
        /// `manager` in its state.
        pub(crate) fn app<F>(
            manager: Option<SessionManager>,
            commands: F,
        ) -> tauri::App<tauri::test::MockRuntime>
        where
            F: Fn(Invoke<tauri::test::MockRuntime>) -> bool + Send + Sync + 'static,
        {
            use crate::window_guard::GuardedCommands;
            let app = tauri::test::mock_builder()
                .guarded_invoke_handler(commands)
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            if let Some(manager) = manager {
                app.manage(manager);
            }
            app
        }

        pub(crate) fn window(
            app: &tauri::App<tauri::test::MockRuntime>,
        ) -> tauri::WebviewWindow<tauri::test::MockRuntime> {
            tauri::WebviewWindowBuilder::new(app, crate::windows::MAIN, Default::default())
                .build()
                .unwrap()
        }

        /// One call as the page sends it, and its answer, or `None` when none came within
        /// [`BOUND`] (the call would hang in the app).
        pub(crate) fn call(
            window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
            cmd: &str,
            body: InvokeBody,
        ) -> Option<Result<Value, Value>> {
            let request = InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(7),
                error: CallbackFn(8),
                url: LOCAL_URL.parse().unwrap(),
                body,
                headers: Default::default(),
                invoke_key: tauri::test::INVOKE_KEY.to_string(),
            };
            let (tx, rx) = mpsc::channel();
            let webview: &Webview<_> = window.as_ref();
            webview.clone().on_message(
                request,
                Box::new(move |_, _, response, _, _| {
                    let _ = tx.send(response);
                }),
            );
            let answer = match rx.recv_timeout(BOUND) {
                Ok(InvokeResponse::Ok(body)) => Ok(body.deserialize().unwrap()),
                Ok(InvokeResponse::Err(e)) => Err(e.0),
                // Dropped without an answer (the mock's stand-in for a request left
                // pending), or no answer in time.
                Err(_) => return None,
            };
            // Exactly once: the page's responder is consumed by its one answer, and
            // nothing else holds the channel.
            assert_eq!(
                rx.recv_timeout(BOUND).err(),
                Some(mpsc::RecvTimeoutError::Disconnected),
                "{cmd}: a second answer, or the responder kept alive"
            );
            Some(answer)
        }

        pub(crate) fn json_call(
            window: &tauri::WebviewWindow<tauri::test::MockRuntime>,
            cmd: &str,
            args: Value,
        ) -> Option<Result<Value, Value>> {
            call(window, cmd, InvokeBody::Json(args))
        }

        pub(crate) fn internal() -> Value {
            json!({ "kind": "io", "message": INTERNAL_ERROR })
        }

        /// The command table without the boundary, as before #579: the reproduction.
        #[test]
        fn without_the_boundary_a_panicking_async_call_is_never_answered() {
            let app = tauri::test::mock_builder()
                .invoke_handler(tauri::generate_handler![panic_async, ok_async])
                .build(tauri::test::mock_context(tauri::test::noop_assets()))
                .unwrap();
            let window = window(&app);
            assert_eq!(json_call(&window, "ok_async", json!({ "n": 1 })), Some(Ok(json!(2))));
            assert_eq!(json_call(&window, "panic_async", json!({ "n": 1 })), None);
        }

        #[test]
        fn every_panicking_call_is_rejected_promptly_with_the_fixed_error() {
            let app = app(
                None,
                tauri::generate_handler![panic_sync, panic_async, panic_blocking, ok_async, ok_sync],
            );
            let window = window(&app);
            for (cmd, args) in [
                ("panic_async", json!({ "n": 1 })),
                ("panic_sync", json!({})),
                ("panic_blocking", json!({})),
            ] {
                let started = Instant::now();
                let answer = json_call(&window, cmd, args);
                assert_eq!(answer, Some(Err(internal())), "{cmd}");
                assert!(started.elapsed() < Duration::from_secs(5), "{cmd}: {:?}", started.elapsed());
                let shown = format!("{answer:?}");
                for part in ["password", "/home/demo", "panicked", "task"] {
                    assert!(!shown.contains(part), "{cmd}: {part} in {shown}");
                }
                // The next calls, of any kind, are served as usual.
                assert_eq!(json_call(&window, "ok_async", json!({ "n": 1 })), Some(Ok(json!(2))));
                assert_eq!(json_call(&window, "ok_sync", json!({ "n": 4 })), Some(Ok(json!(5))));
            }
            // The same command, when it does not panic, answers as usual.
            assert_eq!(json_call(&window, "panic_async", json!({ "n": 0 })), Some(Ok(json!(0))));
        }

        /// Answers pass through the second pass unchanged: values, errors, a refusal of the
        /// command's arguments, an unknown command, a bytes body.
        #[test]
        fn answers_pass_through_unchanged() {
            let app = app(
                None,
                tauri::generate_handler![ok_sync, ok_async, err_sync, raw_len, stream],
            );
            let window = window(&app);
            assert_eq!(json_call(&window, "ok_sync", json!({ "n": 1 })), Some(Ok(json!(2))));
            assert_eq!(json_call(&window, "ok_async", json!({ "n": 2 })), Some(Ok(json!(3))));
            assert_eq!(
                json_call(&window, "err_sync", json!({})),
                Some(Err(json!({ "kind": "invalid", "message": "refused" })))
            );
            let Some(Err(Value::String(bad_args))) = json_call(&window, "ok_async", json!({ "n": "x" }))
            else {
                panic!("a bad argument is refused by tauri, as a string");
            };
            assert!(bad_args.contains("invalid type"), "{bad_args}");
            assert_eq!(
                json_call(&window, "nope", json!({})),
                Some(Err(json!("Command nope not found")))
            );
            // A channel argument works on the second pass; a panic after some events still
            // answers the call.
            let channel = |n: u32| json!({ "onEvent": "__CHANNEL__:42", "n": n });
            assert_eq!(json_call(&window, "stream", channel(2)), Some(Ok(json!(2))));
            assert_eq!(json_call(&window, "stream", channel(3)), Some(Err(internal())));
            // A bytes body reaches its command whole.
            assert_eq!(
                call(&window, "diagram_export_save", InvokeBody::Raw(vec![1, 2, 3])),
                Some(Ok(json!(3)))
            );
            assert!(!SECOND_PASS.get());
        }
    }
}
