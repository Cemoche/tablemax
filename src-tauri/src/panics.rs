//! Panics outside the command boundary (#723).
//!
//! A command call that panics is answered by `ipc_boundary` (#579). Two things stay outside
//! it, and are handled here:
//!
//! - **The panic's text.** Rust's default hook prints the payload on stderr, and a payload can
//!   quote SQL, server data, a path or a secret; started from a desktop launcher, stderr can
//!   end up on disk (the session journal). [`install_hook`] replaces it, first thing in
//!   `run()`, with one fixed line ([`panic_line`]): the thread's name and the panic's location
//!   in the source, never the payload. It keeps `panicked at`, which the macOS release smoke
//!   test looks for (`scripts/release-smoke-macos.sh`). Debug builds then call the previous
//!   hook too: a developer keeps the message and the backtrace.
//! - **Panics in the callbacks the app gives Tauri.** The release profile unwinds (no
//!   `panic = "abort"` in `Cargo.toml`), but these run on the main thread under the windowing
//!   library, and a panic there ends the process, unsaved edits of every window with it: on
//!   Linux a page load (`on_page_load`) runs inside a WebKitGTK signal, an `extern "C"`
//!   callback, where an unwind aborts; window and run events unwind out of tao's loop and out
//!   of `run()` (tao on macOS and Windows catches the panic, stops the loop and resumes it
//!   there). [`contain`] runs each body under `catch_unwind` and takes a fixed fallback
//!   instead. The hooks that go through it: `setup`, `on_window_event`, `on_page_load` and
//!   `on_run_event` (`lib.rs`), `on_menu_event` (`menu.rs`, macOS); the macOS
//!   `applicationShouldTerminate:` method catches its own before the Objective-C edge
//!   (`terminate/macos.rs`). `tests::every_main_thread_hook_is_contained` fails when a new
//!   hook is registered without it.
//!
//! Not here, and why: a spawned tokio task's panic is caught by tokio (the `JoinHandle` reports
//! it, as the fixed `AppError::internal`; a task nobody awaits reports its own failure, as
//! transfers do with `FinalEvent`); a `std::thread` that panics ends alone (its `join` returns
//! the error), the process goes on; `plugin:*` commands do not go through the app's handler.

use std::panic::{AssertUnwindSafe, catch_unwind};

/// Installs the panic hook of the app: [`panic_line`] on stderr, then, in a debug build only,
/// the hook that was there before.
pub fn install_hook() {
    install_hook_with(cfg!(debug_assertions));
}

fn install_hook_with(keep_previous: bool) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map(|l| (l.file(), l.line(), l.column()));
        crate::stderr::notice(&panic_line(std::thread::current().name(), location));
        if keep_previous {
            previous(info);
        }
    }));
}

/// The one line a panic writes on stderr: the thread and the location in the source. It is
/// given neither the payload nor anything computed at run time but the thread's name (the
/// app's and its libraries' threads are named in code).
pub fn panic_line(thread: Option<&str>, location: Option<(&str, u32, u32)>) -> String {
    let thread = thread.unwrap_or("<unnamed>");
    match location {
        Some((file, line, column)) => {
            format!("tablemax: thread '{thread}' panicked at {file}:{line}:{column} (message not shown)")
        }
        None => format!("tablemax: thread '{thread}' panicked (message not shown)"),
    }
}

/// Runs `body`, a main-thread hook of the app, and returns its value; if it panics, the panic
/// stops here, a fixed line names the hook (`site`, a constant), and `fallback` gives the
/// value instead. `AssertUnwindSafe`: what a hook touches outside its arguments is the app's
/// managed state, whose std locks are recovered by their owners after a poisoning
/// (`unwrap_or_else(PoisonError::into_inner)`) and whose tokio locks the unwinding releases,
/// as for a command that panics (`ipc_boundary`).
pub fn contain<T>(site: &'static str, fallback: impl FnOnce() -> T, body: impl FnOnce() -> T) -> T {
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(value) => value,
        Err(_) => {
            crate::stderr::notice(&format!("tablemax: a panic in the {site} was contained"));
            fallback()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a panic could carry: it must never reach stderr.
    const PAYLOAD: &str = "SELECT password FROM users -- /home/demo/secret";

    #[test]
    fn the_line_names_the_thread_and_the_location_only() {
        assert_eq!(
            panic_line(Some("main"), Some(("src/lib.rs", 12, 5))),
            "tablemax: thread 'main' panicked at src/lib.rs:12:5 (message not shown)"
        );
        assert_eq!(
            panic_line(None, None),
            "tablemax: thread '<unnamed>' panicked (message not shown)"
        );
    }

    #[test]
    fn a_contained_body_gives_its_value_or_the_fallback() {
        assert_eq!(contain("test hook", || 0, || 7), 7);
        let mut fallback_ran = false;
        let value = contain(
            "test hook",
            || {
                fallback_ran = true;
                -1
            },
            || -> i32 { panic!("{PAYLOAD}") },
        );
        assert_eq!(value, -1);
        assert!(fallback_ran);
        // A body that panics after a side effect: the effect stays, the panic does not leave.
        let mut steps = Vec::new();
        contain("test hook", || (), || {
            steps.push(1);
            if steps.len() == 1 {
                panic!("{PAYLOAD}");
            }
        });
        assert_eq!(steps, [1]);
    }

    /// The installed hook, in a child process (the hook is global): a panic on a named
    /// thread writes the fixed line and nothing of the payload. Run as the child when
    /// `TABLEMAX_PANIC_HOOK_CHILD` is set; the parent runs this test binary again for it.
    #[test]
    fn the_hook_writes_no_payload() {
        if std::env::var_os("TABLEMAX_PANIC_HOOK_CHILD").is_some() {
            install_hook_with(false);
            let joined = std::thread::Builder::new()
                .name("hook-test".into())
                .spawn(|| panic!("{PAYLOAD}"))
                .unwrap()
                .join();
            assert!(joined.is_err());
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "panics::tests::the_hook_writes_no_payload", "--nocapture", "--test-threads=1"])
            .env("TABLEMAX_PANIC_HOOK_CHILD", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}\n{stderr}");
        let expected = format!("tablemax: thread 'hook-test' panicked at {}:", file!());
        assert!(stderr.contains(&expected), "{stderr}");
        for part in ["password", "/home/demo", PAYLOAD] {
            assert!(!stderr.contains(part) && !stdout.contains(part), "{part}:\n{stdout}\n{stderr}");
        }
    }

    /// The hook is the first thing `run()` installs.
    #[test]
    fn the_hook_is_installed_first() {
        let lib = include_str!("lib.rs");
        let run = &lib[lib.find("pub fn run() {").unwrap()..];
        let first = run.lines().nth(1).unwrap().trim();
        assert_eq!(first, "panics::install_hook();");
    }

    /// The body of `fn <name>` in `source`, from its opening brace to the first line that is
    /// a lone `}` at the function's indentation.
    fn body_of<'a>(source: &'a str, name: &str) -> &'a str {
        let at = source
            .find(&format!("fn {name}"))
            .unwrap_or_else(|| panic!("no fn {name}"));
        let rest = &source[at..];
        let open = rest.find("{\n").unwrap();
        let end = rest.find("\n}\n").unwrap_or_else(|| rest.find("\n    }\n").unwrap());
        &rest[open..end]
    }

    /// The app's sources without their test modules (the `#[cfg(test)]` module at the end).
    fn app_sources() -> Vec<(std::path::PathBuf, String)> {
        let mut out = Vec::new();
        let mut stack = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    let tests = source.match_indices("#[cfg(test)]\n").map(|(at, _)| at).find(|&at| {
                        let next = source[at..].lines().nth(1).unwrap_or("");
                        next.contains("mod tests")
                    });
                    let code = match tests {
                        Some(at) => source[..at].to_string(),
                        None => source,
                    };
                    out.push((path, code));
                }
            }
        }
        out
    }

    /// Every hook the app registers on the main thread runs its body through [`contain`]: a
    /// registration (`.setup(`, `.on_window_event(`, `.on_page_load(`, `.on_menu_event(`,
    /// `.on_webview_event(`, `.on_tray_icon_event(`, `run_on_main_thread(`) names one of the
    /// functions below, whose first statement goes through `contain(`; `run`'s closure calls
    /// `on_run_event`, contained too. A new hook: write it as such a function and add it here.
    #[test]
    fn every_main_thread_hook_is_contained() {
        const REGISTRATIONS: [&str; 7] = [
            ".setup(",
            ".on_window_event(",
            ".on_page_load(",
            ".on_menu_event(",
            ".on_webview_event(",
            ".on_tray_icon_event(",
            "run_on_main_thread(",
        ];
        const CONTAINED: [(&str, &str); 5] = [
            ("lib.rs", "setup"),
            ("lib.rs", "on_window_event"),
            ("lib.rs", "on_page_load"),
            ("lib.rs", "on_run_event"),
            ("menu.rs", "on_menu_event"),
        ];
        let sources = app_sources();
        let mut seen = 0;
        for (path, code) in &sources {
            for needle in REGISTRATIONS {
                for (at, _) in code.match_indices(needle) {
                    seen += 1;
                    let arg = &code[at + needle.len()..];
                    // A closure hook contains its own body, as its first statement.
                    if arg.starts_with("move || {") {
                        let body = arg.lines().skip(1).map(str::trim).find(|l| !l.starts_with("//"));
                        assert!(
                            body.is_some_and(|l| l.starts_with("crate::panics::contain(")),
                            "{}: `{needle}{}…`: a closure hook must start with `panics::contain(`",
                            path.display(),
                            arg.lines().next().unwrap_or("")
                        );
                        continue;
                    }
                    let arg = &arg[..arg.find(')').unwrap()];
                    assert!(
                        CONTAINED.iter().any(|(_, name)| *name == arg),
                        "{}: `{needle}{arg}…`: a main-thread hook must be a function of \
                         `CONTAINED` whose body runs through `panics::contain`",
                        path.display()
                    );
                }
            }
        }
        assert!(seen >= 4, "{seen}");
        for (file, name) in CONTAINED {
            let (_, code) = sources
                .iter()
                .find(|(p, _)| p.ends_with(file) && p.parent().is_some_and(|d| d.ends_with("src")))
                .unwrap();
            let body = body_of(code, name);
            let first = body
                .lines()
                .skip(1)
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with("//"))
                .unwrap();
            assert!(first.contains("panics::contain("), "{file}: {name}: {first}");
        }
        let lib = &sources.iter().find(|(p, _)| p.ends_with("src/lib.rs")).unwrap().1;
        let run = &lib[lib.find(".run(|app, event| {").unwrap()..];
        assert!(run[..run.find("});").unwrap()].contains("on_run_event(app, &event);"), "{run}");
    }
}
