//! Linux, Windows and macOS: the panic boundary (`ipc_boundary`, #579) on the REAL runtime
//! (wry with WebKitGTK, WebView2 or WKWebView, not `tauri::test`'s mock), with the production composition of the invoke
//! handler (`GuardedCommands::guarded_invoke_handler`: the boundary in front of the window
//! guard in front of a `generate_handler!` table).
//!
//! A window loads the app's own URL (`tauri://localhost/index.html`, no assets: the page is
//! empty) with an initialization script that calls each test command through the page's own
//! `window.__TAURI_INTERNALS__.invoke` (the custom-protocol IPC, `postMessage` if that
//! fails) and reports each outcome through one more command (`report`). The test thread
//! checks, within [`BOUND`]: the ok commands resolve with their value; each panicking
//! command (sync, async, `spawn_blocking`) rejects with the fixed internal error and no
//! panic text, and the call after it resolves; a `Channel` receives its messages; a bytes
//! body reaches its command; every outcome is reported once; no answer arrives for a
//! callback already answered (Tauri's JS warns "Couldn't find callback id"); whether the
//! page fell back to `postMessage`.
//!
//! Opt-in: it needs a display and the system's web view. Run it with
//! `TABLEMAX_REAL_RUNTIME=1 xvfb-run -a cargo test --test ipc_real_runtime` on Linux (WebKitGTK),
//! `TABLEMAX_REAL_RUNTIME=1 cargo test --test ipc_real_runtime` from a desktop session on
//! Windows (WebView2) and macOS (WKWebView); without the variable it prints a skip line and
//! passes. CI runs it everywhere: the Backend job under Xvfb, the Portability jobs on the
//! runners' desktop session (#730). No libtest harness (`harness = false` in Cargo.toml): GTK
//! and AppKit need the main thread, which libtest keeps for itself (same reason as
//! `macos_terminate.rs`). A failure exits with status 1 and says why.
//!
//! Not shown here: a window closed or an app exiting while a call is pending.

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn main() {}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn main() {
    real::main();
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
mod real {
    use std::collections::BTreeMap;
    use std::sync::{Mutex, mpsc};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tablemax_lib::error::{AppError, AppResult, ErrorKind, INTERNAL_ERROR};
    use tablemax_lib::window_guard::GuardedCommands;
    use tauri::{State, WebviewUrl, WebviewWindowBuilder};

    /// What a panic could carry: it must never reach the page.
    const PAYLOAD: &str = "SELECT password FROM users -- /home/demo/secret";
    /// The whole run, page load included.
    const BOUND: Duration = Duration::from_secs(30);
    const OPT_IN: &str = "TABLEMAX_REAL_RUNTIME";

    struct Reports(Mutex<mpsc::Sender<(String, String)>>);

    #[tauri::command]
    fn ok_sync(n: u32) -> u32 {
        n + 1
    }

    #[tauri::command]
    async fn ok_async(n: u32) -> AppResult<u32> {
        Ok(n + 1)
    }

    #[tauri::command]
    fn panic_sync() -> u32 {
        panic!("{PAYLOAD}")
    }

    #[tauri::command]
    async fn panic_async() -> AppResult<u32> {
        tokio::task::yield_now().await;
        panic!("{PAYLOAD}")
    }

    #[tauri::command]
    async fn panic_blocking() -> AppResult<u32> {
        tokio::task::spawn_blocking(|| -> u32 { panic!("{PAYLOAD}") })
            .await
            .map_err(AppError::from)
    }

    #[tauri::command]
    async fn stream(on_event: tauri::ipc::Channel<u32>, n: u32) -> AppResult<u32> {
        for i in 0..n {
            on_event
                .send(i)
                .map_err(|_| AppError::new(ErrorKind::Io, "channel"))?;
        }
        Ok(n)
    }

    /// Under the name of the command the window guard lets a bytes body reach.
    #[tauri::command(rename = "diagram_export_save")]
    fn raw_len(request: tauri::ipc::Request<'_>) -> usize {
        match request.body() {
            tauri::ipc::InvokeBody::Raw(bytes) => bytes.len(),
            tauri::ipc::InvokeBody::Json(_) => 0,
        }
    }

    #[tauri::command]
    fn report(state: State<'_, Reports>, name: String, outcome: String) {
        let _ = state
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((name, outcome));
    }

    /// The page: each call, then its outcome through `report`; `done` last.
    const SCRIPT: &str = r#"
(async () => {
  if (window.top !== window || window.__tmxRan) return;
  window.__tmxRan = true;
  const warns = [];
  const warn = console.warn.bind(console);
  console.warn = (...a) => { warns.push(a.map(String).join(' ')); warn(...a); };
  while (!window.__TAURI_INTERNALS__ || !window.__TAURI_INTERNALS__.invoke) {
    await new Promise((r) => setTimeout(r, 10));
  }
  const I = window.__TAURI_INTERNALS__;
  const report = (name, outcome) => I.invoke('report', { name, outcome: JSON.stringify(outcome) });
  const run = async (name, cmd, args, extra) => {
    let out;
    try { out = { ok: await I.invoke(cmd, args) }; } catch (e) { out = { err: e }; }
    if (extra) Object.assign(out, await extra());
    await report(name, out);
  };
  await run('ok_sync', 'ok_sync', { n: 1 });
  await run('ok_async', 'ok_async', { n: 2 });
  for (const cmd of ['panic_sync', 'panic_async', 'panic_blocking']) {
    await run(cmd, cmd, {});
    await run('after_' + cmd, 'ok_async', { n: 2 });
  }
  // Tauri's channel protocol: each message, then `{end: true, index}` once the Rust side
  // drops the channel (the `Channel` class of `@tauri-apps/api` reads it the same way).
  const got = [];
  let ended = false;
  const id = I.transformCallback((m) => {
    if (m && typeof m === 'object' && m.end === true) ended = true;
    else got.push(m && typeof m === 'object' && 'message' in m ? m.message : m);
  });
  await run('stream', 'stream', { onEvent: '__CHANNEL__:' + id, n: 3 }, async () => {
    for (let i = 0; i < 200 && !ended; i++) await new Promise((r) => setTimeout(r, 10));
    return { got, ended };
  });
  await run('raw', 'diagram_export_save', new Uint8Array([1, 2, 3]));
  // Late answers (a second one would come after the first) have time to show.
  await new Promise((r) => setTimeout(r, 500));
  await report('warnings', warns);
  await report('done', true);
})();
"#;

    pub fn main() {
        if std::env::var(OPT_IN).as_deref() != Ok("1") {
            println!("ipc_real_runtime: skipped (set {OPT_IN}=1 and run under a display, e.g. xvfb-run)");
            return;
        }
        let (tx, rx) = mpsc::channel();
        let app = tauri::Builder::default()
            .manage(Reports(Mutex::new(tx)))
            .guarded_invoke_handler(tauri::generate_handler![
                ok_sync,
                ok_async,
                panic_sync,
                panic_async,
                panic_blocking,
                stream,
                raw_len,
                report,
            ])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap_or_else(|e| fail(&format!("cannot build the app: {e}")));
        WebviewWindowBuilder::new(&app, "main", WebviewUrl::App("index.html".into()))
            .initialization_script(SCRIPT)
            .build()
            .unwrap_or_else(|e| fail(&format!("cannot open the window: {e}")));
        let handle = app.handle().clone();
        std::thread::spawn(move || {
            check(collect(rx));
            println!("ipc_real_runtime: ok");
            handle.exit(0);
        });
        app.run(|_, _| {});
    }

    /// Every report until `done`, or until [`BOUND`]: name → outcomes, in order.
    fn collect(rx: mpsc::Receiver<(String, String)>) -> BTreeMap<String, Vec<Value>> {
        let deadline = Instant::now() + BOUND;
        let mut all: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((name, outcome)) = rx.recv_timeout(left) else {
                fail(&format!("no `done` within {BOUND:?}; reports so far: {all:?}"));
            };
            println!("ipc_real_runtime: {name} -> {outcome}");
            let value = serde_json::from_str(&outcome).unwrap_or(Value::String(outcome));
            let done = name == "done";
            all.entry(name).or_default().push(value);
            if done {
                return all;
            }
        }
    }

    fn check(all: BTreeMap<String, Vec<Value>>) {
        let internal = json!({ "err": { "kind": "io", "message": INTERNAL_ERROR } });
        let mut expected: Vec<(&str, Value)> = vec![
            ("ok_sync", json!({ "ok": 2 })),
            ("ok_async", json!({ "ok": 3 })),
            ("stream", json!({ "ok": 3, "got": [0, 1, 2], "ended": true })),
            ("raw", json!({ "ok": 3 })),
            ("done", json!(true)),
        ];
        for cmd in ["panic_sync", "panic_async", "panic_blocking"] {
            expected.push((cmd, internal.clone()));
        }
        let afters = ["after_panic_sync", "after_panic_async", "after_panic_blocking"];
        for after in afters {
            expected.push((after, json!({ "ok": 3 })));
        }
        let mut problems = Vec::new();
        for (name, want) in &expected {
            match all.get(*name).map(Vec::as_slice) {
                Some([got]) if got == want => {}
                other => problems.push(format!("{name}: expected once {want}, got {other:?}")),
            }
        }
        // Each outcome once, and nothing else reported but the warnings.
        for (name, outcomes) in &all {
            let known = *name == "warnings" || expected.iter().any(|(n, _)| n == name);
            if !known || outcomes.len() != 1 {
                problems.push(format!("{name}: reported {} times", outcomes.len()));
            }
        }
        let warnings = all.get("warnings").and_then(|w| w.first()).cloned().unwrap_or_default();
        let shown = format!("{all:?}");
        for part in ["password", "/home/demo", "panicked"] {
            if shown.contains(part) {
                problems.push(format!("panic text {part:?} reached the page"));
            }
        }
        if warnings.to_string().contains("Couldn't find callback") {
            problems.push(format!("an answer for a callback already answered: {warnings}"));
        }
        let fallback = warnings.to_string().contains("IPC custom protocol failed");
        println!("ipc_real_runtime: postMessage fallback used: {fallback}; page warnings: {warnings}");
        if !problems.is_empty() {
            fail(&problems.join("\n"));
        }
    }

    fn fail(why: &str) -> ! {
        eprintln!("ipc_real_runtime: FAILED\n{why}");
        std::process::exit(1)
    }
}
