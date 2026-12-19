//! The system asks the app to terminate. On macOS that is `applicationShouldTerminate:`:
//! Dock ▸ Quit, Q in the app switcher, an Apple event `quit` (AppleScript, `osascript -e
//! 'quit app "TableMax"'`), log out, restart and shut down. Spec distribution decision 9
//! (#526): the same close gate as ⌘Q, so the session is saved and pending changes are asked
//! about whatever ends the app.
//!
//! [`on_terminate`] is the whole decision and compiles everywhere (tested on Tauri's mock
//! runtime): every open window goes through its gate as for a Quit (`quitting: true`: the
//! page flushes its session, asks when changes are pending, or the 2 s fallback closes a
//! page that does not answer), and the reply is `close_gate::terminate_requested`'s.
//! `Later` is answered once, through the `answer` it was given: "terminate" when the last
//! window is gone (`lib.rs`, `close_gate::exit_through_pending_terminate`), "cancel" as soon
//! as a page asks its user (`close_gate::hold_close`) or when
//! [`TERMINATE_DEADLINE`](close_gate::TERMINATE_DEADLINE) passes first (the windows are then
//! brought forward). A cancelled log out, restart or shut down is interrupted, and macOS
//! tells the user that TableMax stopped it: the documented outcome of `NSTerminateCancel`.
//! It does not resume after the user's choice, so a page that asks says so (#585): the
//! request is the system's when the quit Apple event AppKit is answering carries a log out,
//! restart or shut down reason ([`requested_by_the_system`]), and every page is told
//! (`FlushPayload::system_request`).
//!
//! [`install`] hooks it up on macOS (`terminate/macos.rs`, the only platform code).
//! Elsewhere no system asks first: on Windows tao ends the process on `WM_ENDSESSION`
//! (`RunEvent::Exit`; it does not process `WM_QUERYENDSESSION`), on Linux a session end
//! stops the process; both without the question, the session keeping its 1 s autosave.

use tauri::{AppHandle, Manager, Runtime};

use crate::close_gate::{self, CloseGate, TerminateAnswer, TerminateReply};

#[cfg(target_os = "macos")]
pub mod macos;

/// A four-character code of the Apple Event Manager (`'quit'`), as the `u32` its API uses.
const fn four_cc(code: &[u8; 4]) -> u32 {
    u32::from_be_bytes(*code)
}

/// The codes of the quit Apple event, from the SDK's `AERegistry.h` / `AppleEvents.h`.
pub mod apple_event {
    use super::four_cc;
    /// `kCoreEventClass`.
    pub const CORE_EVENT_CLASS: u32 = four_cc(b"aevt");
    /// `kAEQuitApplication`.
    pub const QUIT_APPLICATION: u32 = four_cc(b"quit");
    /// `kAEQuitReason`: "in a kAEQuitApplication event, this parameter if present is the
    /// reason the quit is being sent. The possible values are kAEQuitAll, kAEShutDown,
    /// kAERestart, kAEReallyLogOut" (`AERegistry.h`). loginwindow sends it as an attribute.
    pub const QUIT_REASON: u32 = four_cc(b"why?");
    /// `kAEQuitAll`: loginwindow quits every app.
    pub const QUIT_ALL: u32 = four_cc(b"quia");
    /// `kAEShutDown`.
    pub const SHUT_DOWN: u32 = four_cc(b"shut");
    /// `kAERestart`.
    pub const RESTART: u32 = four_cc(b"rest");
    /// `kAEReallyLogOut`.
    pub const REALLY_LOG_OUT: u32 = four_cc(b"rlgo");
    /// `kAELogOut`, `kAEShowRestartDialog`, `kAEShowShutdownDialog`: the requests sent to
    /// loginwindow; not documented as a reason, taken as one should a system send them.
    pub const LOG_OUT: u32 = four_cc(b"logo");
    pub const SHOW_RESTART_DIALOG: u32 = four_cc(b"rrst");
    pub const SHOW_SHUTDOWN_DIALOG: u32 = four_cc(b"rsdn");
}

/// The Apple event AppKit is handling when it asks `applicationShouldTerminate:`
/// (`NSAppleEventManager.currentAppleEvent`; none for ⌘Q or `terminate:` called in-process).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentAppleEvent {
    pub class: u32,
    pub id: u32,
    /// The `kAEQuitReason` code, 0 when the event has none.
    pub reason: u32,
}

/// Whether the termination is the system's own (log out, restart, shut down) rather than
/// the user's Quit (Dock, app switcher, AppleScript `quit`, which send the quit event with
/// no reason). Only a quit event with a known reason is the system's: an unknown code or
/// any other event is the user's, and the question then says nothing more.
pub fn requested_by_the_system(event: Option<CurrentAppleEvent>) -> bool {
    use apple_event::*;
    let Some(event) = event else { return false };
    event.class == CORE_EVENT_CLASS
        && event.id == QUIT_APPLICATION
        && matches!(
            event.reason,
            QUIT_ALL
                | SHUT_DOWN
                | RESTART
                | REALLY_LOG_OUT
                | LOG_OUT
                | SHOW_RESTART_DIALOG
                | SHOW_SHUTDOWN_DIALOG
        )
}

/// The system asks the app to terminate: the reply to give it. `system_request`: for a log
/// out, restart or shut down ([`requested_by_the_system`]), which the pages are told. A
/// [`TerminateReply::Later`] is answered through `answer`, once; its deadline is armed here.
pub fn on_terminate<R: Runtime>(
    app: &AppHandle<R>,
    system_request: bool,
    answer: TerminateAnswer,
) -> TerminateReply {
    // Before `setup` managed the gate no window is open: nothing can be lost.
    let Some(gate) = app.try_state::<CloseGate>() else {
        return TerminateReply::Now;
    };
    let reply = close_gate::terminate_requested(
        &gate,
        &crate::windows::open_windows(app),
        system_request,
        answer,
    );
    if let TerminateReply::Later(id) = reply {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(close_gate::TERMINATE_DEADLINE).await;
            if let Some(gate) = app.try_state::<CloseGate>() {
                close_gate::terminate_deadline(&gate, id, &crate::windows::open_windows(&app));
            }
        });
    }
    reply
}

/// How long an exit handed to the system ([`exit_through_the_system`]) may take before the
/// app exits by itself: AppKit ends the process at once once answered "terminate"; past this
/// it no longer waited for that answer, and a process without a window must not stay.
pub const SYSTEM_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// An exit Tauri would let through (`lib.rs`) while a termination of the system waits: the
/// system is answered "terminate" (`close_gate::exit_through_pending_terminate`) and true is
/// returned, Tauri's exit to be held. Should the process still run after
/// [`SYSTEM_EXIT_GRACE`], the app exits by itself (`AppHandle::exit`, with no window left
/// nothing holds it).
pub fn exit_through_the_system<R: Runtime>(app: &AppHandle<R>, code: Option<i32>) -> bool {
    let handed = app
        .try_state::<CloseGate>()
        .is_some_and(|gate| close_gate::exit_through_pending_terminate(&gate, code));
    if handed {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(SYSTEM_EXIT_GRACE).await;
            app.exit(0);
        });
    }
    handed
}

/// Hooks [`on_terminate`] to the system's request, on macOS: in `setup`, on the main thread,
/// once tao set its application delegate. Elsewhere it does nothing (module docs). A failure
/// is said on stderr and leaves those routes as tao has them: the app still starts.
pub fn install<R: Runtime>(app: &AppHandle<R>) {
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        let app = app.clone();
        let handler: macos::Handler =
            Box::new(move |system| on_terminate(&app, system, Box::new(macos::answer)));
        if let Err(e) = macos::install(handler) {
            let _ = writeln!(
                std::io::stderr(),
                "tablemax: Dock ▸ Quit, Apple events and log out will quit without the close question: {e}"
            );
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}

#[cfg(test)]
mod tests {
    /// The Objective-C code of the app, all of it in `terminate/macos.rs`.
    const MACOS: &str = include_str!("terminate/macos.rs");

    #[test]
    fn the_objective_c_code_is_four_commented_unsafe_blocks_on_macos_only() {
        // The whole unsafe surface of #526: the function pointer handed to the runtime, the
        // `class_addMethod` call and the run loop block of an answer; and of #585 the reads
        // of the current Apple event. Each with its safety comment. Nothing is swizzled,
        // replaced or subclassed.
        assert_eq!(MACOS.matches("unsafe {").count(), 4, "{MACOS}");
        assert_eq!(MACOS.matches("unsafe").count(), 4, "no other unsafe word");
        for (at, _) in MACOS.match_indices("unsafe {") {
            let before = &MACOS[..at];
            let comment = before.rfind("// SAFETY:").expect("a safety comment");
            // From the comment to the block: comment lines, then the block's own line.
            let code_lines = before[comment..]
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .count();
            assert_eq!(code_lines, 1, "a SAFETY comment right above each block");
        }
        assert_eq!(MACOS.matches("class_addMethod(").count(), 1);
        // The Apple event is only read: the messages sent are the documented getters of
        // NSAppleEventManager and NSAppleEventDescriptor, in the one block that reads it.
        let sent: Vec<&str> = MACOS
            .match_indices("msg_send![")
            .map(|(at, _)| {
                let rest = &MACOS[at..];
                let call = &rest[..rest.find(']').unwrap()];
                call.split(", ").nth(1).unwrap().split(':').next().unwrap()
            })
            .collect();
        assert_eq!(
            sent,
            [
                "sharedAppleEventManager",
                "currentAppleEvent",
                "eventClass",
                "eventID",
                "attributeDescriptorForKeyword",
                "paramDescriptorForKeyword",
                "enumCodeValue",
                "typeCodeValue",
                "int32Value",
            ],
            "{MACOS}"
        );
        for forbidden in [
            "method_exchangeImplementations",
            "method_setImplementation",
            "class_replaceMethod",
            "object_setClass",
            "objc_allocateClassPair",
            "ClassBuilder",
            "setDelegate",
        ] {
            assert!(!MACOS.contains(forbidden), "{forbidden}");
        }
        // Compiled on macOS only, and hooked from `setup` once.
        let this = include_str!("terminate.rs");
        assert!(this.contains("#[cfg(target_os = \"macos\")]\npub mod macos;"));
        assert_eq!(
            this[..this.find("#[cfg(test)]").unwrap()]
                .matches("unsafe")
                .count(),
            0
        );
        let lib = include_str!("lib.rs");
        assert_eq!(lib.matches("terminate::install(app.handle());").count(), 1);
        assert!(lib.contains("|| terminate::exit_through_the_system(app, *code);"));
        // The system is answered "terminate" by the gate, and the app exits by itself if the
        // process outlives the grace period.
        let handed = &this[this.find("pub fn exit_through_the_system").unwrap()..];
        let handed = &handed[..handed.find("\n}\n").unwrap()];
        assert!(handed.contains("close_gate::exit_through_pending_terminate(&gate, code)"));
        assert!(
            handed
                .contains("tokio::time::sleep(SYSTEM_EXIT_GRACE).await;\n            app.exit(0);")
        );
        assert!(super::SYSTEM_EXIT_GRACE >= std::time::Duration::from_secs(1));
    }

    #[test]
    fn only_a_quit_event_with_a_system_reason_is_the_systems() {
        use super::apple_event::*;
        use super::{CurrentAppleEvent, requested_by_the_system};
        let quit = |reason| {
            Some(CurrentAppleEvent {
                class: CORE_EVENT_CLASS,
                id: QUIT_APPLICATION,
                reason,
            })
        };
        // The four-character codes, as the SDK spells them.
        assert_eq!(QUIT_REASON, 0x7768_793f, "'why?'");
        assert_eq!(REALLY_LOG_OUT, 0x726c_676f, "'rlgo'");
        assert_eq!(QUIT_APPLICATION, 0x7175_6974, "'quit'");
        // Log out, restart, shut down: the system's.
        for reason in [
            QUIT_ALL,
            SHUT_DOWN,
            RESTART,
            REALLY_LOG_OUT,
            LOG_OUT,
            SHOW_RESTART_DIALOG,
            SHOW_SHUTDOWN_DIALOG,
        ] {
            assert!(requested_by_the_system(quit(reason)), "{reason:#x}");
        }
        // ⌘Q (no Apple event), the Dock's Quit and AppleScript (no reason), an unknown
        // reason, or another event carrying that code: the user's.
        assert!(!requested_by_the_system(None));
        assert!(!requested_by_the_system(quit(0)));
        assert!(!requested_by_the_system(quit(u32::from_be_bytes(*b"zzzz"))));
        assert!(!requested_by_the_system(Some(CurrentAppleEvent {
            class: CORE_EVENT_CLASS,
            id: u32::from_be_bytes(*b"oapp"),
            reason: REALLY_LOG_OUT,
        })));
        assert!(!requested_by_the_system(Some(CurrentAppleEvent {
            class: u32::from_be_bytes(*b"GURL"),
            id: QUIT_APPLICATION,
            reason: SHUT_DOWN,
        })));
    }

    #[test]
    fn the_macos_crates_are_those_already_in_the_tree() {
        // No new crate: the macOS crates of terminate/macos.rs and its test came with tao, one
        // version each.
        let lock = include_str!("../Cargo.lock");
        for name in [
            "objc2",
            "objc2-app-kit",
            "objc2-core-foundation",
            "block2",
            "dispatch2",
            "objc2-foundation",
        ] {
            assert_eq!(
                lock.matches(&format!("\nname = \"{name}\"\n")).count(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn a_failing_handler_cancels_and_answers_go_through_a_run_loop_block() {
        // A panic in the handler keeps the app (nothing dropped unasked). A reply to AppKit is
        // never sent from inside a tao callback (a "terminate" re-enters tao's handler) nor
        // through the main dispatch queue (not served inside one of its own blocks): a block
        // of the main run loop in its common modes, and the run loop woken up.
        let handler_call = &MACOS[MACOS.find("extern \"C\" fn should_terminate(").unwrap()..];
        let handler_call = &handler_call[..handler_call.find("\n}\n").unwrap()];
        assert!(handler_call.contains("catch_unwind"), "{handler_call}");
        assert!(
            handler_call.contains("TerminateReply::Cancel\n"),
            "{handler_call}"
        );
        // The reason is read inside the guarded call too: a failed read cancels as well.
        assert!(
            handler_call.contains("handler(requested_by_the_system(current_apple_event()))"),
            "{handler_call}"
        );
        let answer = &MACOS[MACOS.find("pub fn answer(terminate: bool)").unwrap()..];
        assert!(
            answer.contains("main.perform_block(kCFRunLoopCommonModes"),
            "{answer}"
        );
        assert!(answer.contains("main.wake_up();"), "{answer}");
        assert!(!MACOS.contains("DispatchQueue"));
        assert_eq!(
            MACOS.matches("replyToApplicationShouldTerminate(").count(),
            1
        );
    }

    /// Linux only: Tauri's mock runtime, as in `menu.rs`.
    #[cfg(target_os = "linux")]
    mod on_linux {
        use std::sync::{Arc, Mutex};

        use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};
        use tauri::{Listener, Manager, WebviewUrl, WebviewWindowBuilder};

        use super::super::*;
        use crate::close_gate::FLUSH_EVENT;
        use crate::windows::{MAIN, WindowRegistry};

        fn app() -> tauri::App<MockRuntime> {
            let app = mock_builder()
                .build(mock_context(noop_assets()))
                .expect("the mock app builds");
            app.manage(CloseGate::default());
            app.manage(WindowRegistry::default());
            app
        }

        #[test]
        fn on_terminate_hands_the_open_windows_to_their_gates() {
            let app = app();
            let answers: Arc<Mutex<Vec<bool>>> = Arc::default();
            let answer = || -> TerminateAnswer {
                let answers = answers.clone();
                Box::new(move |terminate| answers.lock().unwrap().push(terminate))
            };
            // No window open: the system terminates the app at once.
            assert_eq!(on_terminate(app.handle(), false, answer()), TerminateReply::Now);

            let window = WebviewWindowBuilder::new(&app, MAIN, WebviewUrl::default())
                .build()
                .unwrap();
            let flushes = Arc::new(Mutex::new(Vec::<String>::new()));
            {
                let flushes = flushes.clone();
                window.listen(FLUSH_EVENT, move |event| {
                    flushes.lock().unwrap().push(event.payload().to_owned());
                });
            }
            // A window Tauri has but the registry does not list yet is not waited for.
            assert_eq!(on_terminate(app.handle(), false, answer()), TerminateReply::Now);
            assert!(flushes.lock().unwrap().is_empty());

            app.state::<WindowRegistry>().opened(MAIN);
            assert!(matches!(
                on_terminate(app.handle(), false, answer()),
                TerminateReply::Later(_)
            ));
            assert_eq!(
                *flushes.lock().unwrap(),
                [r#"{"quitting":true,"systemRequest":false}"#]
            );
            assert!(app.state::<CloseGate>().terminate_pending());
            // A second request while that one waits: cancelled, the page not asked again.
            assert_eq!(on_terminate(app.handle(), true, answer()), TerminateReply::Cancel);
            assert_eq!(flushes.lock().unwrap().len(), 1);
            // The page asks its user (`window_close_hold`): the system is told "cancel".
            assert!(close_gate::hold_close(&window.as_ref().window()));
            assert_eq!(*answers.lock().unwrap(), [false]);
            assert!(!app.state::<CloseGate>().terminate_pending());
            // A log out (#585): the page is told it is the system's.
            assert!(close_gate::cancel_close(&window.as_ref().window()));
            assert!(matches!(
                on_terminate(app.handle(), true, answer()),
                TerminateReply::Later(_)
            ));
            assert_eq!(
                flushes.lock().unwrap().last().unwrap(),
                r#"{"quitting":true,"systemRequest":true}"#
            );
        }

        #[test]
        fn install_does_nothing_off_macos() {
            // No hook, no state, no thread: the same app as before.
            let app = app();
            install(app.handle());
            assert!(!app.state::<CloseGate>().terminate_pending());
            // Nothing waits: Tauri's own exit goes on, no timer is armed.
            assert!(!exit_through_the_system(app.handle(), None));
        }
    }
}
