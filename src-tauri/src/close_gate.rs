//! Window close handshake. The main window's close is held until the frontend has
//! flushed its session (event `session-flush-requested`, answered by the command
//! `window_close_confirmed`), or until [`CLOSE_FALLBACK`] elapsed: a stuck or crashed
//! frontend never blocks quitting.
//!
//! With pending grid changes the frontend first asks the user (`window_close_hold`: the
//! fallback no longer closes), then confirms the close or cancels it
//! (`window_close_cancelled`: the window stays, a later close asks again). A new close
//! request while the question is shown sends the event again and re-arms the fallback, so
//! a frontend that died while asking still lets the window close.
//!
//! An exit requested through `AppHandle::exit` goes through the same handshake (see
//! `lib.rs`). The window side ([`CloseTarget`]) is a trait so the handshake is tested
//! with a fake window.

use std::sync::Mutex;
use std::time::Duration;

/// Event sent to the window when its close is requested.
pub const FLUSH_EVENT: &str = "session-flush-requested";

/// How long the frontend has to confirm (or hold) before the window closes anyway.
pub const CLOSE_FALLBACK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No close requested, or the last one was cancelled.
    Idle,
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
struct State {
    phase: Phase,
    /// Bumped per round (a close request that sends the event): a fallback timer only acts
    /// on its own round.
    round: u64,
}

#[derive(Debug)]
pub struct CloseGate(Mutex<State>);

impl Default for CloseGate {
    fn default() -> Self {
        Self(Mutex::new(State {
            phase: Phase::Idle,
            round: 0,
        }))
    }
}

impl CloseGate {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn on_close_requested(&self) -> CloseDecision {
        let mut s = self.state();
        match s.phase {
            Phase::Allowed => CloseDecision::Allow,
            Phase::Pending => CloseDecision::Defer { arm: None },
            Phase::Idle | Phase::Held => {
                s.phase = Phase::Pending;
                s.round += 1;
                CloseDecision::Defer {
                    arm: Some(s.round),
                }
            }
        }
    }

    /// The frontend asks the user before closing. True when a close was pending and is now
    /// held (the fallback will not close it); false otherwise (nothing pending, or already
    /// allowed).
    pub fn hold(&self) -> bool {
        let mut s = self.state();
        match s.phase {
            Phase::Pending | Phase::Held => {
                s.phase = Phase::Held;
                true
            }
            Phase::Idle | Phase::Allowed => false,
        }
    }

    /// The user chose to keep the window: back to idle, a later close asks again. Only a
    /// held close can be cancelled (one the user was asked about); a pending one still
    /// closes, through the frontend or the fallback.
    pub fn cancel(&self) {
        let mut s = self.state();
        if s.phase == Phase::Held {
            s.phase = Phase::Idle;
        }
    }

    /// The frontend confirmed. True when the caller must now close the window: only while a
    /// close is pending or held (no double close, and a stray confirmation without a close
    /// request does not let every later close through unasked).
    pub fn confirm(&self) -> bool {
        let mut s = self.state();
        if !matches!(s.phase, Phase::Pending | Phase::Held) {
            return false;
        }
        s.phase = Phase::Allowed;
        true
    }

    /// The fallback timer of `round` fired. True when the caller must now close the window:
    /// only while that round is still pending (not held, cancelled, confirmed or superseded).
    pub fn fallback(&self, round: u64) -> bool {
        let mut s = self.state();
        if s.phase != Phase::Pending || s.round != round {
            return false;
        }
        s.phase = Phase::Allowed;
        true
    }
}

/// What the fallback timer runs when it fires.
pub type Fallback = Box<dyn FnOnce() + Send>;

/// The window side of the handshake.
pub trait CloseTarget: Clone + Send + 'static {
    fn gate(&self) -> &CloseGate;
    /// Sends [`FLUSH_EVENT`] to the frontend.
    fn request_flush(&self);
    /// Closes the window for real (its close request comes back, now allowed).
    fn close(&self);
    /// Runs `fire` once [`CLOSE_FALLBACK`] elapsed, off the event loop.
    fn after_fallback(&self, fire: Fallback);
}

/// A close request of the main window, or an exit request of the app. True when it must
/// be prevented; a new round asks the frontend to flush and arms that round's fallback.
pub fn on_close_requested<T: CloseTarget>(target: &T) -> bool {
    match target.gate().on_close_requested() {
        CloseDecision::Allow => false,
        CloseDecision::Defer { arm } => {
            if let Some(round) = arm {
                target.request_flush();
                let t = target.clone();
                target.after_fallback(Box::new(move || fallback_close(&t, round)));
            }
            true
        }
    }
}

/// The frontend flushed (`window_close_confirmed`): closes the window, once, and only
/// while a close is pending or held.
pub fn confirm_close<T: CloseTarget>(target: &T) {
    if target.gate().confirm() {
        target.close();
    }
}

/// The fallback timer of `round` fired: closes the window only while that round is still
/// pending (never while the user is asked, nor for an older round).
pub fn fallback_close<T: CloseTarget>(target: &T, round: u64) {
    if target.gate().fallback(round) {
        target.close();
    }
}

impl<R: tauri::Runtime> CloseTarget for tauri::Window<R> {
    fn gate(&self) -> &CloseGate {
        use tauri::Manager;
        self.state::<CloseGate>().inner()
    }
    fn request_flush(&self) {
        use tauri::Emitter;
        let _ = self.emit(FLUSH_EVENT, ());
    }
    fn close(&self) {
        let _ = tauri::Window::close(self);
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
            g.on_close_requested(),
            CloseDecision::Defer { arm: Some(_) }
        ));
    }

    #[test]
    fn repeated_requests_while_pending_do_not_rearm() {
        let g = CloseGate::default();
        g.on_close_requested();
        assert_eq!(g.on_close_requested(), CloseDecision::Defer { arm: None });
    }

    #[test]
    fn confirmed_close_is_not_intercepted_again() {
        let g = CloseGate::default();
        g.on_close_requested();
        assert!(g.confirm());
        assert_eq!(g.on_close_requested(), CloseDecision::Allow);
    }

    #[test]
    fn confirm_after_fallback_does_not_close_twice() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested());
        assert!(g.fallback(r), "the fallback closes");
        assert!(!g.confirm(), "a late confirmation does nothing");
        assert!(!g.fallback(r));
    }

    #[test]
    fn confirm_without_a_close_request_allows_nothing() {
        let g = CloseGate::default();
        assert!(!g.confirm());
        assert!(
            matches!(g.on_close_requested(), CloseDecision::Defer { arm: Some(_) }),
            "the next close still waits for the frontend"
        );
    }

    #[test]
    fn a_held_close_survives_the_fallback_until_confirmed() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested());
        assert!(g.hold());
        assert!(!g.fallback(r), "the user is being asked");
        assert!(g.confirm());
        assert_eq!(g.on_close_requested(), CloseDecision::Allow);
    }

    #[test]
    fn a_cancelled_close_asks_again_next_time() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested());
        assert!(g.hold());
        g.cancel();
        assert!(!g.fallback(r));
        assert!(!g.confirm(), "a late confirmation of the cancelled close does nothing");
        let r2 = arm(g.on_close_requested());
        assert!(r2 > r);
        // The old round's timer firing during the new round does not close it early.
        assert!(!g.fallback(r));
        assert!(g.fallback(r2));
    }

    #[test]
    fn only_a_held_close_can_be_cancelled() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested());
        g.cancel();
        assert!(g.fallback(r), "nobody was asked: the close goes on");
        let g = CloseGate::default();
        g.cancel();
        assert!(!g.confirm(), "nothing to cancel, nothing to confirm");
    }

    #[test]
    fn a_new_request_while_held_rearms_the_fallback() {
        let g = CloseGate::default();
        let r = arm(g.on_close_requested());
        assert!(g.hold());
        // The user closes again while the question shows: the event is sent again, and a
        // frontend that no longer answers lets the window close.
        let r2 = arm(g.on_close_requested());
        assert_ne!(r, r2);
        assert!(g.fallback(r2));
    }

    #[test]
    fn hold_needs_a_pending_close() {
        let g = CloseGate::default();
        assert!(!g.hold());
        let r = arm(g.on_close_requested());
        assert!(g.fallback(r));
        assert!(!g.hold(), "already closing");
    }

    #[test]
    fn fallback_is_short() {
        assert!(CLOSE_FALLBACK <= Duration::from_secs(3));
    }

    /// A fake window: counts flushes and closes, keeps every armed fallback (a new round
    /// arms a new one).
    #[derive(Clone, Default)]
    struct FakeWindow {
        gate: Arc<CloseGate>,
        flushes: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        fallbacks: Arc<Mutex<Vec<Option<Fallback>>>>,
    }

    impl CloseTarget for FakeWindow {
        fn gate(&self) -> &CloseGate {
            &self.gate
        }
        fn request_flush(&self) {
            self.flushes.fetch_add(1, Ordering::SeqCst);
        }
        fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            // The real window's close comes back as a close request.
            assert!(!on_close_requested(self), "a confirmed close goes through");
        }
        fn after_fallback(&self, fire: Fallback) {
            self.fallbacks.lock().unwrap().push(Some(fire));
        }
    }

    impl FakeWindow {
        /// The fallback armed by the `n`-th round (0-based) fires.
        fn fire_fallback(&self, n: usize) {
            let fire = self.fallbacks.lock().unwrap()[n]
                .take()
                .expect("armed, not fired yet");
            fire();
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
        assert!(w.gate().hold(), "the frontend asks the user");
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 0), "the question stays on screen");
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
    }

    #[test]
    fn handler_cancelled_close_asks_again_and_old_rounds_never_close() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(w.gate().hold());
        w.gate().cancel();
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
        assert!(w.gate().hold());
        // Closed again while the question shows: a new round, a new timer; a frontend
        // that died while asking still lets the window close.
        assert!(on_close_requested(&w));
        assert_eq!(w.counts(), (2, 0));
        w.fire_fallback(0);
        assert_eq!(w.counts(), (2, 0));
        w.fire_fallback(1);
        assert_eq!(w.counts(), (2, 1));
    }
}
