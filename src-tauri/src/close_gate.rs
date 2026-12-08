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

#[cfg(test)]
mod tests {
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
}
