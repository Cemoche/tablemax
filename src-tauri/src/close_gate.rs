//! Window close handshake, one gate per window (keyed by the window's label). A window's
//! close is held until its page has flushed its session (event `session-flush-requested`,
//! sent to that window only and answered by the command `window_close_confirmed`), or until
//! [`CLOSE_FALLBACK`] elapsed: a stuck or crashed page never blocks closing.
//!
//! With pending grid changes the page first asks the user (`window_close_hold`: the
//! fallback no longer closes), then confirms the close or cancels it
//! (`window_close_cancelled`: the window stays, a later close asks again). A new close
//! request while the question is shown sends the event again and re-arms the fallback, so
//! a page that died while asking still lets the window close.
//!
//! No window acts on another: every call names its window, and the callers take that label
//! from Tauri (the window of the event, the window that invoked the command), never from a
//! page. A label without a close under way matches nothing and leaves no state behind;
//! rounds are numbered across all windows, so a fallback timer only ever closes the very
//! close request that armed it.
//!
//! An exit requested through `AppHandle::exit` (the macOS menu's Quit, `menu.rs`) goes
//! through the same handshake: [`exit_requested`] holds it and hands every open window to
//! its gate; the app exits as its last window closes. The window side ([`CloseTarget`]) is
//! a trait so the handshake is tested with fake windows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// Event sent to a window when its close is requested (payload: [`FlushPayload`]).
pub const FLUSH_EVENT: &str = "session-flush-requested";

/// How long the frontend has to confirm (or hold) before the window closes anyway.
pub const CLOSE_FALLBACK: Duration = Duration::from_secs(2);

/// Payload of [`FLUSH_EVENT`]. `quitting`: the whole app is quitting, not only this window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlushPayload {
    pub quitting: bool,
}

/// The stderr line written when the fallback, not the page, closed the window `label`.
pub fn fallback_notice(label: &str) -> String {
    format!(
        "tablemax: window {label:?} did not answer its close request within {}s, closed by the fallback",
        CLOSE_FALLBACK.as_secs()
    )
}

/// Where a window's close stands. A window without an entry is idle: no close requested,
/// or the last one was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Close held back, waiting for the frontend (or the fallback timer).
    Pending,
    /// Close held back while the frontend asks the user: the fallback does not close.
    Held,
    /// The real close may go through.
    Allowed,
}

/// What to do with a `CloseRequested` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Let the window close.
    Allow,
    /// Prevent the close. `arm`: a new round started, so send the flush event and arm the
    /// fallback timer for that round (`None` while a round is already pending).
    Defer { arm: Option<u64> },
}

#[derive(Debug)]
struct Gate {
    phase: Phase,
    /// The round (a close request that sends the event) this window is in: a fallback
    /// timer only acts on its own round.
    round: u64,
}

#[derive(Debug, Default)]
struct State {
    /// The windows with a close under way or let through; idle windows have no entry.
    gates: HashMap<String, Gate>,
    /// The last round handed out, over all windows: no two close requests share one, not
    /// even those of two windows that carried the same label one after the other.
    last_round: u64,
}

#[derive(Debug, Default)]
pub struct CloseGate(Mutex<State>);

impl CloseGate {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window `label` was asked to close. The only call that starts tracking a window:
    /// `label` is the label of the window Tauri reports the event for.
    pub fn on_close_requested(&self, label: &str) -> CloseDecision {
        let mut s = self.state();
        match s.gates.get(label).map(|g| g.phase) {
            Some(Phase::Allowed) => CloseDecision::Allow,
            Some(Phase::Pending) => CloseDecision::Defer { arm: None },
            None | Some(Phase::Held) => {
                s.last_round += 1;
                let round = s.last_round;
                s.gates.insert(
                    label.to_owned(),
                    Gate {
                        phase: Phase::Pending,
                        round,
                    },
                );
                CloseDecision::Defer { arm: Some(round) }
            }
        }
    }

    /// The page of `label` asks its user before closing. True when a close of that window
    /// was pending and is now held (the fallback will not close it); false otherwise
    /// (nothing pending, or already allowed).
    pub fn hold(&self, label: &str) -> bool {
        match self.state().gates.get_mut(label) {
            Some(gate) if matches!(gate.phase, Phase::Pending | Phase::Held) => {
                gate.phase = Phase::Held;
                true
            }
            _ => false,
        }
    }

    /// The user chose to keep the window `label`: back to idle, a later close asks again.
    /// Only a held close can be cancelled (one the user was asked about); a pending one
    /// still closes, through the frontend or the fallback. True when a close was cancelled.
    pub fn cancel(&self, label: &str) -> bool {
        let mut s = self.state();
        if s.gates.get(label).is_some_and(|g| g.phase == Phase::Held) {
            s.gates.remove(label);
            true
        } else {
            false
        }
    }

    /// The page of `label` confirmed. True when the caller must now close that window: only
    /// while its close is pending or held (no double close, and a stray confirmation without
    /// a close request does not let every later close through unasked).
    pub fn confirm(&self, label: &str) -> bool {
        match self.state().gates.get_mut(label) {
            Some(gate) if matches!(gate.phase, Phase::Pending | Phase::Held) => {
                gate.phase = Phase::Allowed;
                true
            }
            _ => false,
        }
    }

    /// The fallback timer of `round` fired for the window `label`. True when the caller must
    /// now close that window: only while that round is still pending there (not held,
    /// cancelled, confirmed, superseded, or the round of another window).
    pub fn fallback(&self, label: &str, round: u64) -> bool {
        match self.state().gates.get_mut(label) {
            Some(gate) if gate.phase == Phase::Pending && gate.round == round => {
                gate.phase = Phase::Allowed;
                true
            }
            _ => false,
        }
    }

    /// The window `label` is gone: its gate is dropped. Its late timers and confirmations
    /// find nothing, and a window that carries the label later starts idle.
    pub fn forget(&self, label: &str) {
        self.state().gates.remove(label);
    }

    /// How many windows have a close under way or let through.
    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.state().gates.len()
    }
}

/// What the fallback timer runs when it fires.
pub type Fallback = Box<dyn FnOnce() + Send>;

/// The window side of the handshake.
pub trait CloseTarget: Clone + Send + 'static {
    fn gate(&self) -> &CloseGate;
    /// The window's label, as Tauri knows it: the key of its gate. Everything below acts on
    /// the gate of the target it is given, so no window acts on another.
    fn label(&self) -> &str;
    /// Sends [`FLUSH_EVENT`] to this window's page, and to no other window. `quitting`: the
    /// whole app is quitting, not only this window (the page words its question for it).
    fn request_flush(&self, quitting: bool);
    /// Closes the window for real (its close request comes back, now allowed).
    fn close(&self);
    /// Puts the window in front of its user: unminimised, shown, focused (and the app shown,
    /// where an app can be hidden). Its page is about to ask a question in it.
    fn bring_to_front(&self);
    /// Runs `fire` once [`CLOSE_FALLBACK`] elapsed, off the event loop.
    fn after_fallback(&self, fire: Fallback);
    /// Says on stderr that the fallback, not the page, closed this window. Best effort:
    /// `eprintln!` panics when stderr is a closed pipe, a write whose error is dropped
    /// does not.
    fn fallback_closed(&self) {
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "{}", fallback_notice(self.label()));
    }
}

/// A close request of a window. True when it must be prevented; a new round asks that
/// window's page to flush and arms that round's fallback.
pub fn on_close_requested<T: CloseTarget>(target: &T) -> bool {
    request_close(target, false)
}

/// The app is quitting ([`exit_requested`]) and `target` is one of its open windows: the
/// same handshake as a close request of that window, with its page told that the app quits
/// (`quitting: true` in the event). A quit asked while the page shows its question for a
/// plain close is a new round, so the page hears of it. One asked while a plain close still
/// waits for the page's first answer starts no round (the page was asked a moment ago): if
/// the page then asks its user, it asks about a close, not a quit.
pub fn on_quit_requested<T: CloseTarget>(target: &T) -> bool {
    request_close(target, true)
}

fn request_close<T: CloseTarget>(target: &T, quitting: bool) -> bool {
    match target.gate().on_close_requested(target.label()) {
        CloseDecision::Allow => false,
        CloseDecision::Defer { arm } => {
            if let Some(round) = arm {
                target.request_flush(quitting);
                let t = target.clone();
                target.after_fallback(Box::new(move || fallback_close(&t, round)));
            }
            true
        }
    }
}

/// The page of `target` flushed (`window_close_confirmed`): closes that window, once, and
/// only while its close is pending or held.
pub fn confirm_close<T: CloseTarget>(target: &T) {
    if target.gate().confirm(target.label()) {
        target.close();
    }
}

/// The page of `target` asks its user (`window_close_hold`): true when a close of that
/// window was pending and is now held. The window then comes to the front: a question in a
/// minimised or hidden window (Quit from the menu bar reaches those) is one nobody sees,
/// and with the fallback suspended the app would look stuck.
pub fn hold_close<T: CloseTarget>(target: &T) -> bool {
    let held = target.gate().hold(target.label());
    if held {
        target.bring_to_front();
    }
    held
}

/// The user kept `target` open (`window_close_cancelled`): true when a held close of that
/// window was dropped.
pub fn cancel_close<T: CloseTarget>(target: &T) -> bool {
    target.gate().cancel(target.label())
}

/// The fallback timer of `round` fired: closes the window that armed it, only while that
/// round is still pending there (never while the user is asked, nor for an older round),
/// then says so on stderr: a close that waited for the fallback is a page that did not
/// answer. The close comes first: the fallback is the safety net of a frozen page, and
/// nothing about reporting it may keep the window open.
pub fn fallback_close<T: CloseTarget>(target: &T, round: u64) {
    if target.gate().fallback(target.label(), round) {
        target.close();
        target.fallback_closed();
    }
}

/// What to do with an exit request of the app (`RunEvent::ExitRequested`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Let the app exit.
    Allow,
    /// Hold the exit: the open windows close first, each through its gate (session flushed,
    /// pending changes asked about, fallback); the app exits as the last one closes.
    CloseWindowFirst,
}

/// An exit was requested with `code`, while `windows_open` windows are open.
///
/// In Tauri 2.12 the code tells who asks:
/// - `Some(code)`: `AppHandle::exit(code)`. That is how the user quits (the macOS menu's
///   Quit and ⌘Q, `menu.rs`), so the windows close first.
/// - `Some(RESTART_EXIT_CODE)`: `AppHandle::restart`, never held (an update that restarts
///   the app saved the session itself; holding it would leave the old version running).
/// - `None`: Tauri's own request once the last window is destroyed. Nothing is left to
///   flush, and holding it would leave a process without a window.
///
/// With no window open nothing can answer a close request, so nothing is held either.
pub fn on_exit_requested(code: Option<i32>, windows_open: usize) -> ExitDecision {
    match code {
        Some(code) if code != tauri::RESTART_EXIT_CODE && windows_open > 0 => {
            ExitDecision::CloseWindowFirst
        }
        _ => ExitDecision::Allow,
    }
}

/// An exit request of the app, with its open windows. True when it must be prevented:
/// every window is handed to its gate as for a close request, its page told that the app
/// quits ([`on_quit_requested`]), and the exit is held while at least one close is. A window whose close was
/// already let through holds nothing: once all of them are, the exit goes on.
pub fn exit_requested<T: CloseTarget>(code: Option<i32>, windows: &[T]) -> bool {
    match on_exit_requested(code, windows.len()) {
        ExitDecision::Allow => false,
        ExitDecision::CloseWindowFirst => {
            let mut held = false;
            for window in windows {
                // Every window is asked, also after one already holds the exit.
                held |= on_quit_requested(window);
            }
            held
        }
    }
}

impl<R: tauri::Runtime> CloseTarget for tauri::Window<R> {
    fn gate(&self) -> &CloseGate {
        use tauri::Manager;
        self.state::<CloseGate>().inner()
    }
    fn label(&self) -> &str {
        tauri::Window::label(self)
    }
    fn request_flush(&self, quitting: bool) {
        use tauri::{Emitter, EventTarget};
        // To the page of this window only (`emit` reaches the listeners of every window).
        let _ = self.emit_to(
            EventTarget::webview_window(tauri::Window::label(self)),
            FLUSH_EVENT,
            FlushPayload { quitting },
        );
    }
    fn close(&self) {
        let _ = tauri::Window::close(self);
    }
    fn bring_to_front(&self) {
        // A hidden app (⌘H) shows none of its windows, whatever their own state.
        #[cfg(target_os = "macos")]
        {
            use tauri::Manager;
            let _ = self.app_handle().show();
        }
        let _ = tauri::Window::unminimize(self);
        let _ = tauri::Window::show(self);
        let _ = tauri::Window::set_focus(self);
    }
    fn after_fallback(&self, fire: Fallback) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(CLOSE_FALLBACK).await;
            fire();
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::windows::MAIN;

    const OTHER: &str = "window-1";

    fn arm(d: CloseDecision) -> u64 {
        match d {
            CloseDecision::Defer { arm: Some(r) } => r,
            other => panic!("expected a new round, got {other:?}"),
        }
    }

    #[test]
    fn first_request_defers_and_arms_the_timer() {
        let g = CloseGate::default();
        assert!(matches!(
            g.on_close_requested(MAIN),
            CloseDecision::Defer { arm: Some(_) }
        ));
    }

    #[test]
    fn repeated_requests_while_pending_do_not_rearm() {
        let g = CloseGate::default();
        g.on_close_requested(MAIN);
        assert_eq!(g.on_close_requested(MAIN), CloseDecision::Defer { arm: None });
    }

    #[test]
    fn confirmed_close_is_not_intercepted_again() {
        let g = CloseGate::default();
        g.on_close_requested(MAIN);
        assert!(g.confirm(MAIN));
        assert_eq!(g.on_close_requested(MAIN), CloseDecision::Allow);
    }

    #[test]
    fn confirm_after_fallback_does_not_close_twice() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        assert!(g.fallback(MAIN, r), "the fallback closes");
        assert!(!g.confirm(MAIN), "a late confirmation does nothing");
        assert!(!g.fallback(MAIN, r));
    }

    #[test]
    fn confirm_without_a_close_request_allows_nothing() {
        let g = CloseGate::default();
        assert!(!g.confirm(MAIN));
        assert!(
            matches!(g.on_close_requested(MAIN), CloseDecision::Defer { arm: Some(_) }),
            "the next close still waits for the frontend"
        );
    }

    #[test]
    fn a_held_close_survives_the_fallback_until_confirmed() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        assert!(g.hold(MAIN));
        assert!(!g.fallback(MAIN, r), "the user is being asked");
        assert!(g.confirm(MAIN));
        assert_eq!(g.on_close_requested(MAIN), CloseDecision::Allow);
    }

    #[test]
    fn a_cancelled_close_asks_again_next_time() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        assert!(g.hold(MAIN));
        g.cancel(MAIN);
        assert!(!g.fallback(MAIN, r));
        assert!(!g.confirm(MAIN), "a late confirmation of the cancelled close does nothing");
        let r2 = arm(g.on_close_requested(MAIN));
        assert!(r2 > r);
        // The old round's timer firing during the new round does not close it early.
        assert!(!g.fallback(MAIN, r));
        assert!(g.fallback(MAIN, r2));
    }

    #[test]
    fn only_a_held_close_can_be_cancelled() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        g.cancel(MAIN);
        assert!(g.fallback(MAIN, r), "nobody was asked: the close goes on");
        let g = CloseGate::default();
        g.cancel(MAIN);
        assert!(!g.confirm(MAIN), "nothing to cancel, nothing to confirm");
    }

    #[test]
    fn a_new_request_while_held_rearms_the_fallback() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        assert!(g.hold(MAIN));
        // The user closes again while the question shows: the event is sent again, and a
        // frontend that no longer answers lets the window close.
        let r2 = arm(g.on_close_requested(MAIN));
        assert_ne!(r, r2);
        assert!(g.fallback(MAIN, r2));
    }

    #[test]
    fn hold_needs_a_pending_close() {
        let g = CloseGate::default();
        assert!(!g.hold(MAIN));
        let r = arm(g.on_close_requested(MAIN));
        assert!(g.fallback(MAIN, r));
        assert!(!g.hold(MAIN), "already closing");
    }

    #[test]
    fn fallback_is_short() {
        assert!(CLOSE_FALLBACK <= Duration::from_secs(3));
    }

    /// A fake window: counts flushes and closes, keeps every armed fallback (a new round
    /// arms a new one).
    #[derive(Clone)]
    struct FakeWindow {
        label: &'static str,
        gate: Arc<CloseGate>,
        flushes: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        fallbacks: Arc<Mutex<Vec<Option<Fallback>>>>,
        notices: Arc<AtomicUsize>,
        /// The fallback notice panics, as `eprintln!` does on a closed stderr.
        notice_panics: bool,
        /// What each flush request said: true when the app was quitting.
        quitting: Arc<Mutex<Vec<bool>>>,
        /// How many times the window was brought to the front.
        fronts: Arc<AtomicUsize>,
    }

    impl Default for FakeWindow {
        fn default() -> Self {
            Self::labelled(MAIN, Arc::default())
        }
    }

    impl CloseTarget for FakeWindow {
        fn gate(&self) -> &CloseGate {
            &self.gate
        }
        fn label(&self) -> &str {
            self.label
        }
        fn request_flush(&self, quitting: bool) {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            self.quitting.lock().unwrap().push(quitting);
        }
        fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            // The real window's close comes back as a close request.
            assert!(!on_close_requested(self), "a confirmed close goes through");
        }
        fn bring_to_front(&self) {
            self.fronts.fetch_add(1, Ordering::SeqCst);
        }
        fn after_fallback(&self, fire: Fallback) {
            self.fallbacks.lock().unwrap().push(Some(fire));
        }
        fn fallback_closed(&self) {
            self.notices.fetch_add(1, Ordering::SeqCst);
            assert!(!self.notice_panics, "stderr is a closed pipe");
        }
    }

    impl FakeWindow {
        fn labelled(label: &'static str, gate: Arc<CloseGate>) -> Self {
            Self {
                label,
                gate,
                flushes: Arc::default(),
                closes: Arc::default(),
                fallbacks: Arc::default(),
                notices: Arc::default(),
                notice_panics: false,
                quitting: Arc::default(),
                fronts: Arc::default(),
            }
        }
        /// Another window of the same app: its own label, the app's one gate.
        fn sibling(&self, label: &'static str) -> Self {
            Self::labelled(label, self.gate.clone())
        }
        /// The fallback armed by the `n`-th round of this window (0-based) fires.
        fn fire_fallback(&self, n: usize) {
            let fire = self.fallbacks.lock().unwrap()[n]
                .take()
                .expect("armed, not fired yet");
            fire();
        }
        /// What each flush request of this window said, in order (true: the app quits).
        fn said_quitting(&self) -> Vec<bool> {
            self.quitting.lock().unwrap().clone()
        }
        /// How many times this window was brought to the front.
        fn fronted(&self) -> usize {
            self.fronts.load(Ordering::SeqCst)
        }
        fn counts(&self) -> (usize, usize) {
            (
                self.flushes.load(Ordering::SeqCst),
                self.closes.load(Ordering::SeqCst),
            )
        }
    }

    #[test]
    fn handler_confirm_closes_once() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w), "the first close is held");
        assert!(on_close_requested(&w), "so is a second click");
        assert_eq!(w.counts(), (1, 0), "one flush request");
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
        confirm_close(&w);
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 1), "no second close");
    }

    #[test]
    fn handler_closes_on_the_fallback_when_the_frontend_is_silent() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 1));
        confirm_close(&w);
        assert_eq!(
            w.counts(),
            (1, 1),
            "a late confirmation closes nothing more"
        );
    }

    #[test]
    fn handler_never_closes_a_held_close_on_the_fallback() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(w.gate().hold(MAIN), "the frontend asks the user");
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 0), "the question stays on screen");
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
    }

    #[test]
    fn handler_cancelled_close_asks_again_and_old_rounds_never_close() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(w.gate().hold(MAIN));
        w.gate().cancel(MAIN);
        assert!(on_close_requested(&w), "a later close is held again");
        assert_eq!(w.counts(), (2, 0), "and asks the frontend again");
        w.fire_fallback(0);
        assert_eq!(w.counts(), (2, 0), "the first round's timer closes nothing");
        w.fire_fallback(1);
        assert_eq!(w.counts(), (2, 1), "the current round's timer does");
    }

    #[test]
    fn handler_rearms_while_the_user_is_asked() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(w.gate().hold(MAIN));
        // Closed again while the question shows: a new round, a new timer; a frontend
        // that died while asking still lets the window close.
        assert!(on_close_requested(&w));
        assert_eq!(w.counts(), (2, 0));
        w.fire_fallback(0);
        assert_eq!(w.counts(), (2, 0));
        w.fire_fallback(1);
        assert_eq!(w.counts(), (2, 1));
    }

    // ---- Several windows: no window ever acts on another ----

    #[test]
    fn gates_are_per_window() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        // The other window is idle: nothing of it can be held, cancelled or confirmed, and
        // its confirmation does not release the main window.
        assert!(!g.hold(OTHER));
        assert!(!g.cancel(OTHER));
        assert!(!g.confirm(OTHER));
        assert_eq!(
            g.on_close_requested(MAIN),
            CloseDecision::Defer { arm: None },
            "main is still waiting for its own page"
        );
        // Its own close starts its own round, and its confirmation closes only itself.
        let r_other = arm(g.on_close_requested(OTHER));
        assert_ne!(r, r_other);
        assert!(g.confirm(OTHER));
        assert_eq!(g.on_close_requested(OTHER), CloseDecision::Allow);
        assert_eq!(g.on_close_requested(MAIN), CloseDecision::Defer { arm: None });
        assert!(g.confirm(MAIN));
        assert_eq!(g.on_close_requested(MAIN), CloseDecision::Allow);
    }

    #[test]
    fn hold_suspends_the_fallback() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        let r_other = arm(g.on_close_requested(OTHER));
        assert!(g.hold(MAIN));
        assert!(!g.fallback(MAIN, r), "main asks its user: its fallback no longer closes");
        assert!(g.fallback(OTHER, r_other), "the other window was not held by main's question");
    }

    #[test]
    fn cancel_returns_to_idle_and_rearms() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        let r_other = arm(g.on_close_requested(OTHER));
        assert!(g.hold(MAIN));
        assert!(g.hold(OTHER));
        assert!(g.cancel(MAIN));
        assert!(!g.cancel(MAIN), "already idle");
        assert!(!g.confirm(MAIN), "idle again");
        // The other window's question is still open, and still its own to answer.
        assert!(!g.fallback(OTHER, r_other));
        assert!(g.confirm(OTHER));
        // A later close of main starts over: event sent, fallback armed.
        let r2 = arm(g.on_close_requested(MAIN));
        assert!(r2 > r);
        assert!(g.fallback(MAIN, r2));
    }

    #[test]
    fn confirm_from_idle_does_nothing() {
        // M6 of plan-04-followups: a confirmation without a close under way opened the gate
        // for good. Per window: a stray confirmation opens neither that window nor another.
        let g = CloseGate::default();
        assert!(!g.confirm(MAIN));
        assert!(!g.confirm(OTHER));
        assert!(matches!(g.on_close_requested(MAIN), CloseDecision::Defer { arm: Some(_) }));
        assert!(matches!(g.on_close_requested(OTHER), CloseDecision::Defer { arm: Some(_) }));
        assert_eq!(g.tracked(), 2);
    }

    #[test]
    fn a_fallback_timer_never_closes_another_window() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        let r_other = arm(g.on_close_requested(OTHER));
        // Each timer carries its window and its round: neither the round of another window
        // nor another window's label closes anything.
        assert!(!g.fallback(OTHER, r));
        assert!(!g.fallback(MAIN, r_other));
        assert!(g.confirm(OTHER));
        assert!(!g.fallback(OTHER, r_other), "confirmed meanwhile: its timer does nothing");
        assert!(g.fallback(MAIN, r), "main's own timer still closes main");
    }

    #[test]
    fn forget_drops_the_gate_and_stale_timers() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(OTHER));
        g.forget(OTHER);
        assert_eq!(g.tracked(), 0);
        assert!(!g.fallback(OTHER, r), "the window is gone: its timer closes nothing");
        assert!(!g.confirm(OTHER));
        assert!(!g.hold(OTHER));
        // Forgetting an allowed window (the usual case: destroyed after its close went
        // through) and a window that was never asked to close.
        let r_main = arm(g.on_close_requested(MAIN));
        assert!(g.confirm(MAIN));
        g.forget(MAIN);
        g.forget("window-9");
        assert_eq!(g.tracked(), 0);
        // A window that later carries the same label starts from idle with a round of its
        // own: a timer left over from the window before it cannot close it.
        let r2 = arm(g.on_close_requested(MAIN));
        assert!(r2 > r_main && r2 > r);
        assert!(!g.fallback(MAIN, r_main));
        assert!(!g.fallback(MAIN, r));
        assert!(g.fallback(MAIN, r2));
    }

    #[test]
    fn unknown_labels_are_refused_and_keep_no_state() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested(MAIN));
        // Whatever a label says, only the exact label of a window with a close under way
        // matches; nothing is created for the others.
        let long = "w".repeat(10_000);
        for label in ["", "MAIN", " main", "main ", "main\0", "window-*", "*", "../main", long.as_str()] {
            assert!(!g.hold(label), "{label:?}");
            assert!(!g.cancel(label), "{label:?}");
            assert!(!g.confirm(label), "{label:?}");
            assert!(!g.fallback(label, r), "{label:?}");
            g.forget(label);
        }
        assert_eq!(g.tracked(), 1, "only main, the one window asked to close");
        assert!(g.fallback(MAIN, r), "main's close was left alone");
    }

    #[test]
    fn flush_payload_is_camel_case_json() {
        assert_eq!(
            serde_json::to_value(FlushPayload { quitting: false }).unwrap(),
            serde_json::json!({ "quitting": false })
        );
        assert_eq!(
            serde_json::to_value(FlushPayload { quitting: true }).unwrap(),
            serde_json::json!({ "quitting": true })
        );
    }

    #[test]
    fn fallback_notice_names_the_window_and_the_delay() {
        assert_eq!(
            fallback_notice(MAIN),
            "tablemax: window \"main\" did not answer its close request within 2s, closed by the fallback"
        );
        // A label is printed escaped, on one line.
        assert!(!fallback_notice("a\nb").contains('\n'));
    }

    #[test]
    fn handler_windows_never_close_each_other() {
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(on_close_requested(&main));
        assert_eq!((main.counts(), other.counts()), ((1, 0), (0, 0)), "only main's page is asked");
        // The other window's page confirms, holds and cancels: its own close is not
        // pending, so nothing happens, to it or to main.
        confirm_close(&other);
        assert!(!hold_close(&other));
        assert!(!cancel_close(&other));
        assert_eq!((main.counts(), other.counts()), ((1, 0), (0, 0)));
        // Its own close request asks its own page, and main's confirmation closes main only.
        assert!(on_close_requested(&other));
        assert_eq!((main.counts(), other.counts()), ((1, 0), (1, 0)));
        confirm_close(&main);
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 0)));
        confirm_close(&other);
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 1)));
    }

    #[test]
    fn handler_fallback_closes_its_own_window_only() {
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(on_close_requested(&main));
        assert!(on_close_requested(&other));
        // Main asks its user: the other window's silent page still lets that window close,
        // and that window's timer does not close main.
        assert!(hold_close(&main));
        other.fire_fallback(0);
        assert_eq!((main.counts(), other.counts()), ((1, 0), (1, 1)));
        main.fire_fallback(0);
        assert_eq!(main.counts(), (1, 0), "the question stays on screen");
        // Cancelled in main: the other window, already closing, is not brought back.
        assert!(cancel_close(&main));
        assert_eq!((main.counts(), other.counts()), ((1, 0), (1, 1)));
    }

    #[test]
    fn handler_destroyed_window_leaves_nothing_to_act_on() {
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(on_close_requested(&other));
        // Destroyed before its page answered (`lib.rs` forgets its gate): its timer and a
        // late confirmation close nothing, and main never heard of any of it.
        main.gate().forget(OTHER);
        other.fire_fallback(0);
        confirm_close(&other);
        assert!(!hold_close(&other));
        assert_eq!((main.counts(), other.counts()), ((0, 0), (1, 0)));
        assert!(on_close_requested(&main), "main's close still waits for its own page");
    }

    #[test]
    fn handler_fallback_closes_before_it_reports() {
        // The window is closed even when the notice cannot be written: reporting comes
        // after the close, so a failure there (stderr closed) leaves no frozen window open.
        let w = FakeWindow {
            notice_panics: true,
            ..FakeWindow::default()
        };
        assert!(on_close_requested(&w));
        let fired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.fire_fallback(0)));
        assert!(fired.is_err(), "the fake's notice panicked");
        assert_eq!(w.counts(), (1, 1), "the window was closed first");
        assert_eq!(w.notices.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn handler_reports_only_a_close_by_the_fallback() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        confirm_close(&w);
        w.fire_fallback(0);
        assert_eq!(w.notices.load(Ordering::SeqCst), 0, "the page answered: nothing to report");
        let silent = FakeWindow::default();
        assert!(on_close_requested(&silent));
        silent.fire_fallback(0);
        assert_eq!((silent.counts(), silent.notices.load(Ordering::SeqCst)), ((1, 1), 1));
    }

    fn no_windows() -> [FakeWindow; 0] {
        []
    }

    #[test]
    fn exit_requested_while_idle_closes_window_first() {
        // Quit (`AppHandle::exit(0)`, the macOS menu's item): the exit is held, the page
        // is asked to flush, and the window closes only once it confirmed.
        assert_eq!(on_exit_requested(Some(0), 1), ExitDecision::CloseWindowFirst);
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)), "the exit is held");
        assert_eq!(w.counts(), (1, 0), "flush requested, nothing closed");
        // ⌘Q again while the page flushes: still held, the page is not asked twice.
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.counts(), (1, 0));
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1), "closed after the confirmation, once");
        // The window is destroyed (`lib.rs` forgets its gate) and Tauri asks to exit
        // itself: that request goes through.
        w.gate().forget(MAIN);
        assert!(!exit_requested(None, &no_windows()));
        assert_eq!(w.counts(), (1, 1));
    }

    #[test]
    fn exit_closes_on_the_fallback_when_the_page_is_silent() {
        // A frozen page never blocks quitting: the 2 s fallback closes the window.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.counts(), (1, 0), "not closed before the fallback");
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 1));
        assert_eq!(w.notices.load(Ordering::SeqCst), 1);
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1), "a late confirmation closes nothing more");
    }

    #[test]
    fn exit_with_a_question_on_screen_waits_for_the_answer() {
        // Pending changes or a running commit: the page holds the close and asks
        // (`CloseConfirm`, worded for a quit). Neither the fallback nor a second Quit closes
        // the window.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert!(hold_close(&w));
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 0), "the question stays on screen");
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)), "Quit again: still held");
        assert_eq!(w.counts(), (2, 0), "the page is asked again, as for a second close");
        assert!(hold_close(&w));
        w.fire_fallback(1);
        assert_eq!(w.counts(), (2, 0));
        // Cancel: the window stays and the app does not exit; the next Quit asks again.
        assert!(cancel_close(&w));
        assert_eq!(w.counts(), (2, 0));
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.counts(), (3, 0));
        // "Discard and quit": the page confirms, the window closes.
        assert!(hold_close(&w));
        confirm_close(&w);
        assert_eq!(w.counts(), (3, 1));
    }

    #[test]
    fn programmatic_exit_is_never_deferred() {
        // A restart, and Tauri's own request once the last window is gone, are never held
        // and ask no page anything.
        let w = FakeWindow::default();
        for code in [Some(tauri::RESTART_EXIT_CODE), None] {
            for open in [0, 1, 3] {
                assert_eq!(on_exit_requested(code, open), ExitDecision::Allow, "{code:?} {open}");
            }
            assert!(!exit_requested(code, std::slice::from_ref(&w)), "{code:?}");
        }
        assert_eq!(w.counts(), (0, 0));
        assert_eq!(w.gate().tracked(), 0, "no close was started");
        // With no window open nothing is held, whatever the code: a held exit with nobody
        // to answer would leave a process without a window.
        for code in [Some(0), Some(1), Some(-1), Some(i32::MIN), Some(tauri::RESTART_EXIT_CODE), None] {
            assert_eq!(on_exit_requested(code, 0), ExitDecision::Allow, "{code:?}");
            assert!(!exit_requested(code, &no_windows()), "{code:?}");
        }
        // Any other code is a request to quit, held like exit(0).
        for code in [0, 1, -1, 130, i32::MIN, tauri::RESTART_EXIT_CODE - 1] {
            assert_eq!(on_exit_requested(Some(code), 1), ExitDecision::CloseWindowFirst, "{code}");
        }
    }

    #[test]
    fn exit_after_flush_is_allowed() {
        // Once the page confirmed, the window is closing: an exit requested then (a second
        // ⌘Q) is not held, and asks no page again.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        confirm_close(&w);
        assert!(!exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.counts(), (1, 1));
        // The same after the fallback closed a silent page.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        w.fire_fallback(0);
        assert!(!exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.counts(), (1, 1));
        // And the request that follows the last window's destruction.
        w.gate().forget(MAIN);
        assert!(!exit_requested(None, &no_windows()));
    }

    #[test]
    fn exit_never_lets_a_window_through_unasked() {
        // Whatever was confirmed, held or cancelled before, a Quit closes a window only
        // after its page confirmed this close or its fallback fired: a stray or stale
        // confirmation opens nothing.
        let w = FakeWindow::default();
        confirm_close(&w);
        assert!(!hold_close(&w));
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)), "held all the same");
        assert_eq!(w.counts(), (1, 0));
        assert!(hold_close(&w));
        assert!(cancel_close(&w));
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 0), "a confirmation after Cancel closes nothing");
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        w.fire_fallback(0);
        assert_eq!(w.counts(), (2, 0), "the cancelled round's timer closes nothing");
        w.fire_fallback(1);
        assert_eq!(w.counts(), (2, 1));
    }

    #[test]
    fn exit_asks_every_open_window() {
        // Several windows (multi-window, later): each one flushes and closes through its
        // own gate, and the exit is held while one of them still is.
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        let windows = [main.clone(), other.clone()];
        assert!(exit_requested(Some(0), &windows));
        assert_eq!((main.counts(), other.counts()), ((1, 0), (1, 0)), "both pages are asked");
        confirm_close(&main);
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 0)), "main closes alone");
        assert!(exit_requested(Some(0), &windows), "the other window still flushes");
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 0)));
        other.fire_fallback(0);
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 1)));
        assert!(!exit_requested(Some(0), &windows), "every close went through");
        // A window already closing does not keep the others from being asked.
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(on_close_requested(&main));
        confirm_close(&main);
        assert!(exit_requested(Some(0), &[main.clone(), other.clone()]));
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 0)));
    }

    #[test]
    fn quit_tells_the_page_the_app_is_quitting() {
        // The page words its question for a quit ("Quit TableMax?") only when told so: a
        // Quit says `quitting: true`, a window close says false, each time it asks.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.said_quitting(), [true]);
        assert!(hold_close(&w));
        assert!(cancel_close(&w));
        // The window's own close button, after a cancelled Quit: a plain close again.
        assert!(on_close_requested(&w));
        assert_eq!(w.said_quitting(), [true, false]);
        // Quit while the page shows its question for that close: a new round, so the page
        // hears that the app now quits.
        assert!(hold_close(&w));
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.said_quitting(), [true, false, true]);
        assert_eq!(w.counts(), (3, 0), "asked three times, never closed unasked");
        // Every window of a Quit is told, and a restart or Tauri's own request tells none.
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(!exit_requested(Some(tauri::RESTART_EXIT_CODE), &[main.clone(), other.clone()]));
        assert!(!exit_requested(None, &[main.clone(), other.clone()]));
        assert!(main.said_quitting().is_empty() && other.said_quitting().is_empty());
        assert!(exit_requested(Some(0), &[main.clone(), other.clone()]));
        assert_eq!((main.said_quitting(), other.said_quitting()), (vec![true], vec![true]));
        // The real window sends the flag it is given, in the event's payload.
        let body = real_window_method("request_flush");
        assert!(body.contains("fn request_flush(&self, quitting: bool)"), "{body}");
        assert!(body.contains("FlushPayload { quitting },"), "{body}");
    }

    #[test]
    fn a_held_close_brings_the_window_forward() {
        // Quit with the only window minimised (⌘M) or the app hidden (⌘H), and something
        // pending: the page holds the close and asks in that window. Unseen, the question
        // would leave Quit looking dead, the fallback suspended.
        let w = FakeWindow::default();
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.fronted(), 0, "asked to flush: nothing to show yet");
        assert!(hold_close(&w));
        assert_eq!(w.fronted(), 1, "the question is put in front of the user, once");
        // Quit again while it shows: the page holds again, the window comes forward again.
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        assert_eq!(w.fronted(), 1);
        assert!(hold_close(&w));
        assert_eq!(w.fronted(), 2);
        confirm_close(&w);
        assert_eq!((w.counts(), w.fronted()), ((2, 1), 2));
        // The same for the window's own close request.
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(hold_close(&w));
        assert_eq!(w.fronted(), 1);
        // A close nobody is asked about moves no window: confirmed by the page, closed by
        // the fallback, or a hold that holds nothing (no close pending, already closing).
        let w = FakeWindow::default();
        assert!(!hold_close(&w));
        assert!(exit_requested(Some(0), std::slice::from_ref(&w)));
        confirm_close(&w);
        assert!(!hold_close(&w));
        let silent = FakeWindow::default();
        assert!(on_close_requested(&silent));
        silent.fire_fallback(0);
        assert!(!cancel_close(&silent));
        assert_eq!((w.fronted(), silent.fronted()), (0, 0));
        // Only the window whose page asks comes forward.
        let main = FakeWindow::default();
        let other = main.sibling(OTHER);
        assert!(exit_requested(Some(0), &[main.clone(), other.clone()]));
        assert!(hold_close(&other));
        assert_eq!((main.fronted(), other.fronted()), (0, 1));
        // The real window: shown, out of the Dock or the taskbar, focused; and on macOS
        // the app itself is shown first (a hidden app shows no window).
        let body = real_window_method("bring_to_front");
        for call in [
            "tauri::Window::unminimize(self)",
            "tauri::Window::show(self)",
            "tauri::Window::set_focus(self)",
            "#[cfg(target_os = \"macos\")]",
            "self.app_handle().show()",
        ] {
            assert!(body.contains(call), "{call}:\n{body}");
        }
    }

    /// The body of `fn <name>(&self…)` in the `CloseTarget` of the real window.
    fn real_window_method(name: &str) -> &'static str {
        let source = include_str!("close_gate.rs");
        let block = &source[source.find("CloseTarget for tauri::Window<R> {").unwrap()..];
        let method = &block[block.find(&format!("    fn {name}(&self")).unwrap()..];
        &method[..method.find("\n    }\n").unwrap()]
    }

    #[test]
    fn real_window_flushes_its_own_page_only() {
        // `emit` reaches the listeners of every window; the flush request goes to the
        // closing window alone, as a `WebviewWindow` target (what its page listens on).
        let body = real_window_method("request_flush");
        assert!(body.contains("self.emit_to("), "{body}");
        assert!(body.contains("EventTarget::webview_window(tauri::Window::label(self))"), "{body}");
        assert!(!body.contains(".emit("), "{body}");
    }

    #[test]
    fn nothing_on_the_fallback_path_panics_on_a_closed_stderr() {
        // `eprintln!` panics when stderr is gone; inside the fallback's task that would
        // leave a frozen window open for good.
        let source = include_str!("close_gate.rs");
        let production = &source[..source.find("#[cfg(test)]").unwrap()];
        assert!(!production.contains(concat!("eprint", "ln!(")), "use a write whose error is dropped");
        assert!(!production.contains(concat!("print", "ln!(")));
    }
}
