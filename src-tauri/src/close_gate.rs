//! Window close handshake. The main window's close is held until the frontend has
//! flushed its session (event `session-flush-requested`, answered by the command
//! `window_close_confirmed`), or until [`CLOSE_FALLBACK`] elapsed: a stuck or crashed
//! frontend never blocks quitting. An exit requested through `AppHandle::exit` goes
//! through the same handshake (see `lib.rs`).

use std::sync::Mutex;
use std::time::Duration;

/// Event sent to the window when its close is requested.
pub const FLUSH_EVENT: &str = "session-flush-requested";

/// How long the frontend has to confirm before the window closes anyway.
pub const CLOSE_FALLBACK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// No close requested yet.
    Idle,
    /// Close held back, waiting for the frontend (or the fallback timer).
    Pending,
    /// The real close may go through.
    Allowed,
}

/// What to do with a `CloseRequested` event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseDecision {
    /// Let the window close.
    Allow,
    /// Prevent the close. `first`: this is the first request, so send the flush event
    /// and arm the fallback timer (later requests while pending do neither).
    Defer { first: bool },
}

#[derive(Debug)]
pub struct CloseGate(Mutex<Phase>);

impl Default for CloseGate {
    fn default() -> Self {
        Self(Mutex::new(Phase::Idle))
    }
}

impl CloseGate {
    fn phase(&self) -> std::sync::MutexGuard<'_, Phase> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn on_close_requested(&self) -> CloseDecision {
        let mut p = self.phase();
        match *p {
            Phase::Allowed => CloseDecision::Allow,
            Phase::Pending => CloseDecision::Defer { first: false },
            Phase::Idle => {
                *p = Phase::Pending;
                CloseDecision::Defer { first: true }
            }
        }
    }

    /// The frontend confirmed, or the fallback fired. True when the caller must now
    /// close the window. Only a pending close is confirmed: false when none was
    /// requested (a stray confirmation must not let a later close skip the flush) or
    /// when it was already allowed (no double close).
    pub fn confirm(&self) -> bool {
        let mut p = self.phase();
        if *p != Phase::Pending {
            return false;
        }
        *p = Phase::Allowed;
        true
    }
}

/// What the fallback timer runs when it fires.
pub type Fallback = Box<dyn FnOnce() + Send>;

/// The window side of the handshake (a trait, so the handshake is tested without a
/// real window).
pub trait CloseTarget: Clone + Send + 'static {
    fn gate(&self) -> &CloseGate;
    /// Sends [`FLUSH_EVENT`] to the frontend.
    fn request_flush(&self);
    /// Closes the window for real (its close request comes back, now allowed).
    fn close(&self);
    /// Runs `fire` once [`CLOSE_FALLBACK`] elapsed, off the event loop.
    fn after_fallback(&self, fire: Fallback);
}

/// A close request of the main window, or an exit request of the app. True when it
/// must be prevented; the first one asks the frontend to flush and arms the fallback.
pub fn on_close_requested<T: CloseTarget>(target: &T) -> bool {
    match target.gate().on_close_requested() {
        CloseDecision::Allow => false,
        CloseDecision::Defer { first } => {
            if first {
                target.request_flush();
                let t = target.clone();
                target.after_fallback(Box::new(move || confirm_close(&t)));
            }
            true
        }
    }
}

/// The frontend flushed (`window_close_confirmed`), or the fallback fired: closes the
/// window, once, and only when a close is pending.
pub fn confirm_close<T: CloseTarget>(target: &T) {
    if target.gate().confirm() {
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

    #[test]
    fn first_request_defers_and_arms_the_timer() {
        let g = CloseGate::default();
        assert_eq!(g.on_close_requested(), CloseDecision::Defer { first: true });
    }

    #[test]
    fn repeated_requests_while_pending_do_not_rearm() {
        let g = CloseGate::default();
        g.on_close_requested();
        assert_eq!(g.on_close_requested(), CloseDecision::Defer { first: false });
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
        g.on_close_requested();
        assert!(g.confirm(), "the fallback closes");
        assert!(!g.confirm(), "a late confirmation does nothing");
    }

    #[test]
    fn confirm_without_a_pending_close_changes_nothing() {
        let g = CloseGate::default();
        assert!(!g.confirm(), "no close was requested: nothing to close");
        assert_eq!(
            g.on_close_requested(),
            CloseDecision::Defer { first: true },
            "a later close still waits for the flush"
        );
    }

    /// A fake window: counts flushes and closes, keeps the armed fallback.
    #[derive(Clone, Default)]
    struct FakeWindow {
        gate: Arc<CloseGate>,
        flushes: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        fallback: Arc<Mutex<Option<Fallback>>>,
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
            assert!(
                self.fallback.lock().unwrap().replace(fire).is_none(),
                "armed twice"
            );
        }
    }

    impl FakeWindow {
        fn fire_fallback(&self) {
            let fire = self
                .fallback
                .lock()
                .unwrap()
                .take()
                .expect("fallback armed");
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
    fn handler_flushes_once_then_closes_on_confirmation() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w), "the first close is held");
        assert!(on_close_requested(&w), "so is a second click");
        assert_eq!(w.counts(), (1, 0), "one flush request");
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
        // The fallback firing afterwards closes nothing more.
        w.fire_fallback();
        assert_eq!(w.counts(), (1, 1));
    }

    #[test]
    fn handler_closes_on_the_fallback_when_the_frontend_is_silent() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        w.fire_fallback();
        assert_eq!(w.counts(), (1, 1));
        // A late confirmation closes nothing more.
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
    }

    #[test]
    fn stray_confirmation_closes_nothing_and_keeps_the_flush() {
        let w = FakeWindow::default();
        confirm_close(&w);
        assert_eq!(w.counts(), (0, 0));
        assert!(
            on_close_requested(&w),
            "the next close still waits for the flush"
        );
        assert_eq!(w.counts(), (1, 0));
    }

    #[test]
    fn fallback_is_short() {
        assert!(CLOSE_FALLBACK <= Duration::from_secs(3));
    }
}
