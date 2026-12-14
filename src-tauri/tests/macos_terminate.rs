//! macOS only: the termination hook of `terminate::macos` on a real AppKit application that
//! Tauri builds on tao, as the app does (#526, #585). The Portability workflow's macOS job
//! runs it; on other systems this test is empty.
//!
//! Three scenarios, each in a process of its own (the binary runs itself again with
//! `MACOS_TERMINATE_SCENARIO` set: a process ends with its termination): `hook`, then
//! `chain-quit` and `chain-log-out` ([`chain`]). The parent checks that each exits with
//! status 0 and printed its "ok" line, within a bound.
//!
//! `hook` shows on the runner's macOS:
//! - the method is added to tao's application delegate (`TaoAppDelegateParent`) after tao set
//!   that delegate, which is when the app installs it, and a second install is refused;
//! - `-[NSApplication terminate:]` asks it, every time;
//! - `NSTerminateCancel`: `terminate:` returns, the app runs on;
//! - `NSTerminateLater`: AppKit waits while a task Tauri runs on the main thread still runs
//!   (Tauri's messages, hence the pages' answers, get through during the wait), until
//!   `answer(false)` (`terminate:` returns, the app runs on) or `answer(true)` (the app ends
//!   through `applicationWillTerminate:`: Tauri's `RunEvent::Exit`, then the process exits
//!   with status 0);
//! - the answer also arrives when `terminate:` came in while the main thread was inside a
//!   block of the main dispatch queue (where rfd runs its file dialogs), which GCD does not
//!   serve again until that block returns.
//!
//! The two `chain` scenarios show the whole chain of the app (#585): a real window (no page
//! listens to its close request), the app's own handlers (`tablemax_lib::on_window_event`,
//! `on_run_event`) and `terminate::install`. `terminate:` comes from a run loop timer
//! (`chain-quit`, as the Dock's Quit) or from a quit Apple event the process sends itself
//! with the reason `kAEReallyLogOut` (`chain-log-out`, as loginwindow does). Then: the
//! window's close is requested with `{"quitting":true,"systemRequest":…}` (true only for the
//! log out), its 2 s fallback closes it while AppKit waits, Tauri's `ExitRequested { code:
//! None }` is held and answers "terminate", and `RunEvent::Exit` follows with no other exit
//! request (the grace exit of `terminate::SYSTEM_EXIT_GRACE` would add one): status 0.
//!
//! What it does not show: the Dock and a real log out themselves (AppKit turns each into
//! this `terminate:`; checked by hand, see the PR), nor a page answering (`close_gate` and
//! the frontend test the decisions on every system).
//!
//! No libtest harness (`harness = false` in Cargo.toml): AppKit needs the main thread, which
//! libtest keeps for itself. A failure exits with status 1 and says why; a watchdog ends a
//! run that hangs.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    match std::env::var(mac::SCENARIO).as_deref() {
        Err(_) => mac::all(),
        Ok("hook") => mac::run(),
        Ok("chain-quit") => mac::chain(false),
        Ok("chain-log-out") => mac::chain(true),
        Ok(other) => mac::fail(&format!("unknown scenario {other:?}")),
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::io::Write;
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use block2::RcBlock;
    use dispatch2::DispatchQueue;
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;
    use objc2_foundation::NSTimer;
    use tablemax_lib::close_gate::TerminateReply;
    use tablemax_lib::terminate::macos::{self, InstallError};

    /// How many times the added method was called.
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    /// The `terminate:` under way (1 to 4).
    static STEP: AtomicUsize = AtomicUsize::new(0);
    /// A task Tauri ran on the main thread while AppKit waited.
    static TASK_RAN: AtomicBool = AtomicBool::new(false);

    pub fn fail(why: &str) -> ! {
        let _ = writeln!(
            std::io::stderr(),
            "macos_terminate: FAIL at terminate: #{}: {why}",
            STEP.load(Ordering::SeqCst)
        );
        std::process::exit(1)
    }

    fn check(ok: bool, why: &str) {
        if !ok {
            fail(why);
        }
    }

    /// The variable that names the scenario a child process runs.
    pub const SCENARIO: &str = "MACOS_TERMINATE_SCENARIO";

    /// Runs every scenario in a process of its own, one after the other. A scenario ends
    /// itself (or its watchdog does) well within the bound; past it the child is killed.
    pub fn all() {
        let exe = std::env::current_exe().unwrap_or_else(|e| fail(&format!("current_exe: {e}")));
        for scenario in ["hook", "chain-quit", "chain-log-out"] {
            let mut child = std::process::Command::new(&exe)
                .env(SCENARIO, scenario)
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap_or_else(|e| fail(&format!("{scenario}: not started: {e}")));
            let bound = std::time::Instant::now() + Duration::from_secs(150);
            let status = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status,
                    Ok(None) if std::time::Instant::now() < bound => {
                        std::thread::sleep(Duration::from_millis(100))
                    }
                    Ok(None) => {
                        let _ = child.kill();
                        fail(&format!("{scenario}: still running after 150 s"));
                    }
                    Err(e) => fail(&format!("{scenario}: {e}")),
                }
            };
            let mut out = String::new();
            if let Some(mut stdout) = child.stdout.take() {
                let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
            }
            print!("{out}");
            check(status.success(), &format!("{scenario}: exited with {status}"));
            check(
                out.contains(&format!("macos_terminate[{scenario}]: ok")),
                &format!("{scenario}: ended without its ok line"),
            );
        }
        println!("macos_terminate: ok (hook, chain-quit, chain-log-out)");
    }

    pub fn run() {
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(120));
            fail("timed out after 120 s");
        });
        let app = tauri::Builder::default()
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap_or_else(|e| fail(&format!("the app does not build: {e}")));
        let handle = app.handle().clone();
        // As the app does in `setup`: tao's delegate is set, the run loop not started yet.
        let class = macos::install(Box::new(move |_system| handler(&handle)))
            .unwrap_or_else(|e| fail(&format!("not installed: {e}")));
        check(
            class == "TaoAppDelegateParent",
            &format!("added to {class}, not to tao's delegate"),
        );
        check(
            macos::install(Box::new(|_| TerminateReply::Now)) == Err(InstallError::AlreadyInstalled),
            "a second install must be refused",
        );
        app.run(|_, event| match event {
            tauri::RunEvent::Ready => from_a_timer(1),
            tauri::RunEvent::Exit => {
                check(
                    STEP.load(Ordering::SeqCst) == 4,
                    "the app ended before the answer",
                );
                check(
                    CALLS.load(Ordering::SeqCst) == 4,
                    "the method was not asked four times",
                );
                check(
                    TASK_RAN.load(Ordering::SeqCst),
                    "the last answer did not come from Tauri",
                );
                println!(
                    "macos_terminate[hook]: ok (cancel, later + cancel twice, later + terminate)"
                );
            }
            _ => {}
        });
        fail("Tauri's run loop returned: AppKit did not terminate the app");
    }

    /// The added method's handler: Cancel, then Later answered "cancel" twice, then Later
    /// answered "terminate". Each later answer comes from a task Tauri runs on the main
    /// thread, sent from another thread: it runs only if Tauri's messages get through while
    /// AppKit waits.
    fn handler(handle: &tauri::AppHandle) -> TerminateReply {
        let call = CALLS.fetch_add(1, Ordering::SeqCst) + 1;
        check(
            call == STEP.load(Ordering::SeqCst),
            "asked once per terminate:",
        );
        match call {
            1 => TerminateReply::Cancel,
            2..=4 => {
                let terminate = call == 4;
                let handle = handle.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(200));
                    let sent = handle.run_on_main_thread(move || {
                        TASK_RAN.store(true, Ordering::SeqCst);
                        macos::answer(terminate);
                    });
                    if let Err(e) = sent {
                        fail(&format!("run_on_main_thread: {e}"));
                    }
                });
                TerminateReply::Later(call as u64)
            }
            _ => fail("asked more than four times"),
        }
    }

    /// Sends `terminate:` number `step` from a run loop timer: outside any tao callback and
    /// outside the main dispatch queue, as AppKit does for the Dock's Quit, an Apple event or
    /// a log out.
    fn from_a_timer(step: usize) {
        let block = RcBlock::new(move |_: NonNull<NSTimer>| send_terminate(step));
        // SAFETY: called on the main thread (the `Ready` callback, then a step that runs
        // there), so the timer is scheduled on the main run loop and its block runs there,
        // once; the block owns one integer, nothing that is not `Send`.
        let _scheduled =
            unsafe { NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.05, false, &block) };
    }

    /// Sends `terminate:` number `step` from a block of the main dispatch queue: GCD serves
    /// none of its other blocks until this one returns, so an answer sent through the main
    /// queue would never arrive.
    fn from_the_main_queue(step: usize) {
        DispatchQueue::main().exec_async(move || send_terminate(step));
    }

    fn send_terminate(step: usize) {
        STEP.store(step, Ordering::SeqCst);
        let Some(mtm) = MainThreadMarker::new() else {
            fail("the step runs off the main thread");
        };
        NSApplication::sharedApplication(mtm).terminate(None);
        // `terminate:` returned: the termination was cancelled.
        check(
            CALLS.load(Ordering::SeqCst) == step,
            "terminate: did not ask the method",
        );
        match step {
            1 => {
                check(
                    !TASK_RAN.load(Ordering::SeqCst),
                    "nothing to answer after a cancel",
                );
                from_a_timer(2);
            }
            2 => {
                check(
                    TASK_RAN.swap(false, Ordering::SeqCst),
                    "returned before the answer",
                );
                from_the_main_queue(3);
            }
            3 => {
                check(
                    TASK_RAN.swap(false, Ordering::SeqCst),
                    "returned before the answer",
                );
                from_a_timer(4);
            }
            _ => fail("terminate: returned after the answer \"terminate\""),
        }
    }

    /// What the chain scenario saw, in order: the close requests of the window (their
    /// payloads), its destruction, and the exit requests with whether the app held them.
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    fn saw(what: String) {
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(what);
    }

    /// The whole chain, as the app runs it (module docs). `log_out`: `terminate:` comes from
    /// a quit Apple event with the reason `kAEReallyLogOut`, else from a run loop timer.
    pub fn chain(log_out: bool) {
        use tablemax_lib::close_gate::{CloseGate, FLUSH_EVENT};
        use tablemax_lib::windows::{MAIN, WindowRegistry};
        use tauri::{Listener, Manager, WebviewUrl, WebviewWindowBuilder};

        let scenario = if log_out { "chain-log-out" } else { "chain-quit" };
        // Generous: the fallback closes the window after 2 s, the termination's deadline is
        // 5 s; nothing here waits on a clock otherwise.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(60));
            fail("timed out after 60 s");
        });
        let app = tauri::Builder::default()
            .setup(|app| {
                // As `lib.rs`'s setup: the gate and the registry, the main window, the hook.
                app.manage(CloseGate::default());
                app.manage(WindowRegistry::default());
                let blank = tauri::Url::parse("about:blank").expect("a URL");
                let window =
                    WebviewWindowBuilder::new(app, MAIN, WebviewUrl::External(blank)).build()?;
                app.state::<WindowRegistry>().opened(window.label());
                tablemax_lib::terminate::install(app.handle());
                Ok(())
            })
            .on_window_event(|window, event| {
                if let tauri::WindowEvent::Destroyed = event {
                    saw(format!("destroyed {}", window.label()));
                }
                tablemax_lib::on_window_event(window, event);
            })
            .build(tauri::test::mock_context(tauri::test::noop_assets()))
            .unwrap_or_else(|e| fail(&format!("the app does not build: {e}")));
        // No page: the backend's close request is only recorded here, and nobody answers it.
        app.listen_any(FLUSH_EVENT, |event| saw(format!("flush {}", event.payload())));
        app.run(move |app, event| {
            let held = tablemax_lib::on_run_event(app, &event);
            match event {
                tauri::RunEvent::Ready => {
                    let block = RcBlock::new(move |_: NonNull<NSTimer>| {
                        if log_out {
                            // Handled before it returns, or queued and handled next: either
                            // way the app must end as checked at `RunEvent::Exit`.
                            quit_apple_event_with_log_out_reason();
                        } else {
                            let Some(mtm) = MainThreadMarker::new() else {
                                fail("the timer runs off the main thread");
                            };
                            NSApplication::sharedApplication(mtm).terminate(None);
                            fail("terminate: returned: the termination was cancelled");
                        }
                    });
                    // SAFETY: on the main thread (the `Ready` callback), so the timer is
                    // scheduled on the main run loop and its block runs there, once; the
                    // block owns one bool.
                    let _scheduled = unsafe {
                        NSTimer::scheduledTimerWithTimeInterval_repeats_block(0.2, false, &block)
                    };
                }
                tauri::RunEvent::ExitRequested { code, .. } => {
                    saw(format!("exit requested {code:?}, held {held}"));
                }
                tauri::RunEvent::Exit => {
                    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let expected = [
                        format!(r#"flush {{"quitting":true,"systemRequest":{log_out}}}"#),
                        format!("destroyed {MAIN}"),
                        "exit requested None, held true".to_owned(),
                    ];
                    check(
                        seen == expected,
                        &format!("{scenario}: saw {seen:?}, expected {expected:?}"),
                    );
                    check(
                        !app.state::<CloseGate>().terminate_pending(),
                        "the termination was not answered",
                    );
                    println!("macos_terminate[{scenario}]: ok");
                }
                _ => {}
            }
        });
        fail("Tauri's run loop returned: AppKit did not terminate the app");
    }

    /// Sends this process the quit Apple event loginwindow sends for a log out: `'aevt'
    /// 'quit'` with the attribute `kAEQuitReason` = `kAEReallyLogOut`. An event sent to the
    /// current process is handed to its handler directly (AppKit's: `terminate:`).
    fn quit_apple_event_with_log_out_reason() {
        use objc2::msg_send;
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject};
        use tablemax_lib::terminate::apple_event::{
            CORE_EVENT_CLASS, QUIT_APPLICATION, QUIT_REASON, REALLY_LOG_OUT,
        };
        let Some(descriptor) = AnyClass::get(c"NSAppleEventDescriptor") else {
            fail("no NSAppleEventDescriptor class");
        };
        // `kAutoGenerateReturnID`, `kAnyTransactionID`, `NSAppleEventSendNoReply` (kAENoReply).
        let (return_id, transaction_id, no_reply): (i16, i32, usize) = (-1, 0, 1);
        // SAFETY: on the main thread (a run loop timer). Documented class methods and
        // getters of NSAppleEventDescriptor with their header types: `currentProcessDescriptor`,
        // `descriptorWithEnumCode:` (OSType) and `appleEventWithEventClass:eventID:
        // targetDescriptor:returnID:transactionID:` (UInt32, UInt32, object, SInt16, SInt32)
        // return objects, `-setAttributeDescriptor:forKeyword:` (object, UInt32) returns
        // nothing, `-sendEventWithOptions:timeout:error:` (NSUInteger, double, a nullable
        // `NSError **` given as null) returns a nullable object. Every object is checked
        // for nil, and each is released when this block ends.
        unsafe {
            let target: Option<Retained<AnyObject>> =
                msg_send![descriptor, currentProcessDescriptor];
            let Some(target) = target else {
                fail("no descriptor of the current process");
            };
            let event: Option<Retained<AnyObject>> = msg_send![
                descriptor,
                appleEventWithEventClass: CORE_EVENT_CLASS,
                eventID: QUIT_APPLICATION,
                targetDescriptor: &*target,
                returnID: return_id,
                transactionID: transaction_id
            ];
            let Some(event) = event else {
                fail("the quit Apple event was not built");
            };
            let reason: Option<Retained<AnyObject>> =
                msg_send![descriptor, descriptorWithEnumCode: REALLY_LOG_OUT];
            let Some(reason) = reason else {
                fail("the reason descriptor was not built");
            };
            let _: () = msg_send![&*event, setAttributeDescriptor: &*reason, forKeyword: QUIT_REASON];
            let _reply: Option<Retained<AnyObject>> = msg_send![
                &*event,
                sendEventWithOptions: no_reply,
                timeout: 30.0f64,
                error: std::ptr::null_mut::<*mut AnyObject>()
            ];
        }
    }
}
