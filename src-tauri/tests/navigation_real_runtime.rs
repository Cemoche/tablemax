//! Linux only: the navigation handler (`navigation`, #748) on the REAL runtime (wry and
//! WebKitGTK, not `tauri::test`'s mock). The window is built by the app's own
//! `commands::build_window_watched` (what `build_window` does, with a watcher that records
//! each decision instead of logging refusals), and the app counts the page loads that start
//! (`on_page_load`, which also runs the app's own hook).
//!
//! Once the app's page (`tauri://localhost/index.html`, no assets: an empty page) has loaded,
//! the test evaluates a script in it that clicks an `<a href="https://example.invalid/">`,
//! sets `location.href` to an outside URL and to a `mailto:` one, calls `window.open`, clicks a
//! `target=_blank` link and sets `location.hash`. After each step the page reports a counter
//! it keeps through IPC: the same page keeps answering. The test thread checks, within
//! [`BOUND`]: every step answered by the same page in order; two page loads started in all (the first and the reload at the end);
//! `window.open` returned no window; the decisions recorded are exactly the expected ones
//! (the first load, seen as `tauri://localhost` with no `about:blank` before it, and the
//! fragment stay; the link, `location.href` and `mailto:` are refused), then the reload (`location.reload()`) is allowed: one more decision, a Stay for the app origin. The pop-ups reach no
//! handler: WebKitGTK blocks a script's pop-up without a user gesture before it asks for a
//! new window, so the new-window handler (always refuse) is not exercised here.
//!
//! Opt-in: it needs a display and WebKitGTK. Run it with
//! `TABLEMAX_REAL_RUNTIME=1 xvfb-run -a cargo test --test navigation_real_runtime`; without
//! the variable it prints a skip line and passes. No libtest harness (`harness = false` in
//! Cargo.toml): GTK needs the main thread. A failure exits with status 1 and says why.
//!
//! Not shown here: WebView2 (Windows) and WKWebView (macOS); a file or URL dropped on the
//! window (Xvfb has no drag source; a dropped URL that reaches the engine is a navigation like
//! the ones above).

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tablemax_lib::navigation::{Decision, Request, Seen};
    use tablemax_lib::window_guard::GuardedCommands;
    use tauri::webview::PageLoadEvent;
    use tauri::{Manager, State, WebviewUrl};

    /// The whole run, page load included.
    const BOUND: Duration = Duration::from_secs(30);
    const OPT_IN: &str = "TABLEMAX_REAL_RUNTIME";

    /// Page loads that started, in every webview.
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    /// Page loads that finished: the script is evaluated after the first.
    static FINISHED: AtomicUsize = AtomicUsize::new(0);

    struct Reports(Mutex<mpsc::Sender<(String, String)>>);

    #[tauri::command]
    fn report(state: State<'_, Reports>, name: String, outcome: String) {
        let _ = state
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send((name, outcome));
    }

    /// Each step, then the page's counter through `report`; `done` last.
    const SCRIPT: &str = r#"
(async () => {
  if (window.__tmxRan) return;
  window.__tmxRan = true;
  while (!window.__TAURI_INTERNALS__ || !window.__TAURI_INTERNALS__.invoke) {
    await new Promise((r) => setTimeout(r, 10));
  }
  const I = window.__TAURI_INTERNALS__;
  const report = (name, outcome) => I.invoke('report', { name, outcome: JSON.stringify(outcome) });
  const pause = () => new Promise((r) => setTimeout(r, 400));
  let count = 0;
  const alive = (step, extra) => report('alive', Object.assign({ step, count: ++count }, extra || {}));
  const link = (href, target) => {
    const a = document.createElement('a');
    a.href = href;
    if (target) a.target = target;
    a.textContent = href;
    document.body.appendChild(a);
    a.click();
  };
  await alive('start');
  link('https://example.invalid/');
  await pause();
  await alive('link');
  location.href = 'https://example.invalid/page';
  await pause();
  await alive('location');
  location.href = 'mailto:x@example.invalid';
  await pause();
  await alive('mailto');
  const opened = window.open('https://example.invalid/open');
  await pause();
  await alive('window_open', { opened: opened !== null });
  link('https://example.invalid/blank', '_blank');
  await pause();
  await alive('target_blank');
  location.hash = '#/moved';
  await pause();
  await alive('hash', { href: location.href });
  // The last step: a reload is allowed. The new page has no script of ours: the app's
  // `on_page_load` reports `done` when it has loaded.
  await report('reloading', true);
  location.reload();
})();
"#;

    pub fn main() {
        if std::env::var(OPT_IN).as_deref() != Ok("1") {
            println!("navigation_real_runtime: skipped (set {OPT_IN}=1 and run under a display, e.g. xvfb-run)");
            return;
        }
        let (tx, rx) = mpsc::channel::<(String, String)>();
        let decisions = tx.clone();
        let app = tauri::Builder::default()
            .manage(Reports(Mutex::new(tx)))
            .on_page_load(|webview, payload| {
                match payload.event() {
                    PageLoadEvent::Started => {
                        STARTED.fetch_add(1, Ordering::SeqCst);
                    }
                    PageLoadEvent::Finished => match FINISHED.fetch_add(1, Ordering::SeqCst) {
                        0 => {
                            if let Err(e) = webview.eval(SCRIPT) {
                                fail(&format!("cannot run the page script: {e}"));
                            }
                        }
                        // The page loaded again after `location.reload()`.
                        1 => {
                            let reports = webview.state::<Reports>();
                            let _ = reports
                                .0
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .send(("done".into(), "true".into()));
                        }
                        _ => {}
                    },
                }
                tablemax_lib::on_page_load(webview, payload);
            })
            .guarded_invoke_handler(tauri::generate_handler![report])
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap_or_else(|e| fail(&format!("cannot build the app: {e}")));
        let config = tauri::utils::config::WindowConfig {
            label: "main".into(),
            url: WebviewUrl::App("index.html".into()),
            ..Default::default()
        };
        let watch = Arc::new(move |seen: Seen<'_>| {
            let request = match seen.request {
                Request::Navigation => "navigation",
                Request::NewWindow => "new_window",
            };
            let decision = match seen.decision {
                Decision::Stay => "stay",
                Decision::Refuse => "refuse",
            };
            let _ = decisions.send(("decision".into(), format!("{request} {decision} {}", seen.url)));
        });
        tablemax_lib::commands::build_window_watched(&app, &config, watch)
            .unwrap_or_else(|e| fail(&format!("cannot open the window: {e}")));
        let handle = app.handle().clone();
        std::thread::spawn(move || {
            check(collect(rx));
            println!("navigation_real_runtime: ok");
            handle.exit(0);
        });
        app.run(|_, _| {});
    }

    /// Every report and decision until `done`, or until [`BOUND`], in order.
    fn collect(rx: mpsc::Receiver<(String, String)>) -> Vec<(String, String)> {
        let deadline = Instant::now() + BOUND;
        let mut all = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((name, outcome)) = rx.recv_timeout(left) else {
                fail(&format!(
                    "no `done` within {BOUND:?}; page loads started: {}; so far: {all:#?}",
                    STARTED.load(Ordering::SeqCst)
                ));
            };
            println!("navigation_real_runtime: {name} -> {outcome}");
            let done = name == "done";
            all.push((name, outcome));
            if done {
                // Late decisions (none expected) have time to show.
                std::thread::sleep(Duration::from_millis(500));
                all.extend(rx.try_iter());
                return all;
            }
        }
    }

    fn check(all: Vec<(String, String)>) {
        let mut problems = Vec::new();
        let steps: Vec<Value> = all
            .iter()
            .filter(|(name, _)| name == "alive")
            .map(|(_, outcome)| serde_json::from_str(outcome).unwrap_or(Value::Null))
            .collect();
        let names = ["start", "link", "location", "mailto", "window_open", "target_blank", "hash"];
        for (i, name) in names.iter().enumerate() {
            match steps.get(i) {
                Some(step) if step["step"] == json!(name) && step["count"] == json!(i + 1) => {}
                other => problems.push(format!("step {name}: expected count {}, got {other:?}", i + 1)),
            }
        }
        if steps.len() != names.len() {
            problems.push(format!("{} steps reported, {} expected", steps.len(), names.len()));
        }
        if let Some(open) = steps.get(4)
            && open["opened"] != json!(false)
        {
            problems.push(format!("window.open returned a window: {open}"));
        }
        let started = STARTED.load(Ordering::SeqCst);
        if started != 2 {
            problems.push(format!("{started} page loads started, 2 expected (the first, the reload)"));
        }
        let decisions: Vec<&str> = all
            .iter()
            .filter(|(name, _)| name == "decision")
            .map(|(_, d)| d.as_str())
            .collect();
        // The first load and the fragment stay on the app's page; the link, both `location`
        // changes are refused. `window.open` and the `target=_blank` click reach no handler:
        // WebKitGTK blocks a script's pop-up without a user gesture before asking for a new
        // window (`opened: false` above); the new-window handler refuses the others.
        let expected = [
            "navigation stay tauri://localhost",
            "navigation refuse https://example.invalid/",
            "navigation refuse https://example.invalid/page",
            "navigation refuse mailto:x@example.invalid",
            "navigation stay tauri://localhost#/moved",
        ];
        // `location.reload()` is allowed: the app's origin stays, and the page loads again.
        let reload_stays = decisions.len() == expected.len() + 1
            && decisions[expected.len()].starts_with("navigation stay tauri://localhost");
        if decisions[..decisions.len().min(expected.len())] != expected || !reload_stays {
            problems.push(format!("decisions: expected {expected:#?}, got {decisions:#?}"));
        }
        println!("navigation_real_runtime: decisions {decisions:#?}");
        if !problems.is_empty() {
            fail(&problems.join("\n"));
        }
    }

    fn fail(why: &str) -> ! {
        eprintln!("navigation_real_runtime: FAILED\n{why}");
        std::process::exit(1)
    }
}
