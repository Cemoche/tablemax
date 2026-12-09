//! macOS only: the termination hook of `terminate::macos` on a real AppKit application that
//! Tauri builds on tao, as the app does (#526). The Portability workflow's macOS job runs it;
//! on other systems this test is empty.
//!
//! What it shows on the runner's macOS:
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
//! What it does not show: the Dock, Apple events and log out themselves (AppKit turns each
//! into this `terminate:`; checked by hand, see the PR), nor the pages and the close gate
//! (no webview here; `close_gate` tests the decisions on every system).
//!
//! No libtest harness (`harness = false` in Cargo.toml): AppKit needs the main thread, which
//! libtest keeps for itself. A failure exits with status 1 and says why; a watchdog ends a
//! run that hangs.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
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

    fn fail(why: &str) -> ! {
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
        let class = macos::install(Box::new(move || handler(&handle)))
            .unwrap_or_else(|e| fail(&format!("not installed: {e}")));
        check(
            class == "TaoAppDelegateParent",
            &format!("added to {class}, not to tao's delegate"),
        );
        check(
            macos::install(Box::new(|| TerminateReply::Now)) == Err(InstallError::AlreadyInstalled),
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
                println!("macos_terminate: ok (cancel, later + cancel twice, later + terminate)");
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
}
