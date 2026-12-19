//! Window close handshake, one gate per window (keyed by the window's label). A window's
//! close is held until its page has flushed its session (event `session-flush-requested`,
//! sent to that window only and answered by the command `window_close_confirmed`), or until
//! its bound elapsed: a stuck or crashed page never blocks closing.
//!
//! The bound depends on whether the window's page script runs (#795; `window_ready` says it
//! started, a new page load says it is gone, [`CloseGate::page_script_started`]). A window
//! whose page script does not run (a blank webview, #793) holds nothing to save: it closes
//! after [`CLOSE_FALLBACK`]. One whose page script runs may only be busy (a long synchronous
//! task) with pending changes it has not been able to ask about yet: it is never closed
//! unasked. After [`UNRESPONSIVE_BOUND`] the app asks its user in a native dialog (Rust side,
//! rfd, no webview permission): wait (the default button, and Escape), or close it now. "Wait"
//! leaves the close requested (the page may still answer, or ask), and a new close request
//! starts a new round.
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
//! its gate; the app exits as its last window closes. So does the system's request to
//! terminate the app (macOS `applicationShouldTerminate:`: Dock ▸ Quit, an Apple event, log
//! out, restart, shut down; `terminate.rs`): [`terminate_requested`] tells the system to
//! wait and answers it once, "terminate" when the last window is gone, "cancel" when a page
//! asks its user or at [`TERMINATE_DEADLINE`]. The window side ([`CloseTarget`]) is a trait
//! so the handshake is tested with fake windows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Event sent to a window when its close is requested (payload: [`FlushPayload`]).
pub const FLUSH_EVENT: &str = "session-flush-requested";

/// How long the frontend has to confirm (or hold) before the window closes anyway, when its
/// page script does not run (never started, or a new page load since): nothing there can
/// answer, and nothing there has changes to lose.
pub const CLOSE_FALLBACK: Duration = Duration::from_secs(2);

/// How long a window whose page script runs has to confirm (or hold) before its user is
/// asked, natively, whether to close it anyway ([`unresponsive_texts`]). Such a window is
/// never closed without its page's answer or its user's (#795).
pub const UNRESPONSIVE_BOUND: Duration = Duration::from_secs(10);

/// The texts of the native dialogs, shared with the frontend's strings (`strings.ts` imports
/// the same file, as `menu.rs` does with `macos-menu.json`).
const NATIVE_DIALOGS: &str = include_str!("../../src/lib/native-dialogs.json");

/// The native question about a window that did not answer within [`UNRESPONSIVE_BOUND`]:
/// title, text, and its two buttons, "wait" (the default, and what Escape answers) and
/// "close" (the window closes and its unsaved changes are lost).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UnresponsiveTexts {
    pub title: String,
    pub text: String,
    pub wait: String,
    pub close: String,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeDialogs {
    unresponsive_window: UnresponsiveTexts,
}

/// [`UnresponsiveTexts`], read once from `src/lib/native-dialogs.json` (compiled in; a test
/// reads it, so it cannot fail at run time).
pub fn unresponsive_texts() -> &'static UnresponsiveTexts {
    static TEXTS: std::sync::OnceLock<UnresponsiveTexts> = std::sync::OnceLock::new();
    TEXTS.get_or_init(|| {
        serde_json::from_str::<NativeDialogs>(NATIVE_DIALOGS)
            .expect("src/lib/native-dialogs.json")
            .unresponsive_window
    })
}

/// What the user chose about a window that does not answer ([`CloseTarget::ask_unresponsive`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    /// Close it now ("close" button).
    Close,
    /// Keep waiting: the "wait" button, Escape, or the dialog closed otherwise.
    Wait,
    /// The question could not be shown (the app's event loop is gone): the window stays.
    NotShown,
}

/// The buttons of the native question, "wait" FIRST: rfd makes the first button the default
/// (macOS NSAlert, Windows TaskDialog `nDefaultButton: 0`), so an Enter typed into the frozen
/// page just before it shows keeps the window instead of dropping its changes.
pub fn unresponsive_buttons(texts: &UnresponsiveTexts) -> rfd::MessageButtons {
    rfd::MessageButtons::OkCancelCustom(texts.wait.clone(), texts.close.clone())
}

/// What the dialog's result means: only the "close" button closes. Escape and a dialog
/// closed otherwise come back from rfd as `Cancel` (GTK's delete response, Windows'
/// `IDCANCEL`; macOS gives Escape to no custom button): they wait.
pub fn unresponsive_choice(texts: &UnresponsiveTexts, result: &rfd::MessageDialogResult) -> Choice {
    match result {
        rfd::MessageDialogResult::Custom(label) if *label == texts.close => Choice::Close,
        _ => Choice::Wait,
    }
}

/// Payload of [`FLUSH_EVENT`] (mirrored by `FlushRequest` in `src/lib/windowClose.ts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlushPayload {
    /// The whole app is quitting, not only this window.
    pub quitting: bool,
    /// The quit is the system's: a log out, restart or shut down (macOS, `terminate.rs`).
    /// If the page asks its user, that log out is cancelled and does not resume by itself,
    /// so the question says so (#585). Always false on other systems.
    pub system_request: bool,
}

impl FlushPayload {
    /// A window closes, the app goes on.
    pub const CLOSE: Self = Self {
        quitting: false,
        system_request: false,
    };
    /// The app quits: ⌘Q, the Dock's Quit, an Apple event.
    pub const QUIT: Self = Self {
        quitting: true,
        system_request: false,
    };
    /// The app quits for a log out, restart or shut down.
    pub const SYSTEM_QUIT: Self = Self {
        quitting: true,
        system_request: true,
    };
}

/// The stderr line written when the fallback, not the page, closed the window `label`,
/// `after` its close request. The smoke tests look for "closed by the fallback".
pub fn fallback_notice(label: &str, after: Duration) -> String {
    format!(
        "tablemax: window {label:?} did not answer its close request within {}s, closed by the fallback after {:.2}s",
        CLOSE_FALLBACK.as_secs(),
        after.as_secs_f64()
    )
}

/// The stderr line written when the page of `label` answered its close request (flushed its
/// session and confirmed) `after` the request; `asked`: it asked its user first. With
/// [`fallback_notice`], a close always says which path closed the window, so a check never
/// has to guess it from a time near [`CLOSE_FALLBACK`] (#607).
pub fn answer_notice(label: &str, after: Duration, asked: bool) -> String {
    format!(
        "tablemax: window {label:?} answered its close request after {:.2}s{}",
        after.as_secs_f64(),
        if asked { ", its user asked first" } else { "" }
    )
}

/// The stderr line written when the page script of `label` runs but did not answer its close
/// request within [`UNRESPONSIVE_BOUND`]: its user is asked (#795). Matches neither the
/// fallback's line nor the answer's (the smoke tests tell those apart).
pub fn unresponsive_notice(label: &str) -> String {
    format!(
        "tablemax: window {label:?} did not respond to its close request within {}s while its page script runs, its user is asked",
        UNRESPONSIVE_BOUND.as_secs()
    )
}

/// The stderr line written when the question of [`unresponsive_notice`] was answered:
/// `choice`, `after` the close request.
pub fn unresponsive_answer_notice(label: &str, choice: Choice, after: Duration) -> String {
    match choice {
        Choice::Close => format!(
            "tablemax: window {label:?} closed by its user {:.2}s after its close request, its page not responding",
            after.as_secs_f64()
        ),
        Choice::Wait => format!("tablemax: window {label:?} kept open by its user, its page not responding"),
        Choice::NotShown => format!(
            "tablemax: window {label:?} stays open: the question about its page not responding could not be shown"
        ),
    }
}

/// The stderr line written when the page script of `label` started (`window_ready`, sent by
/// `main.tsx` before React mounts: the script runs and its calls arrive, nothing more), `after`
/// the app started. A window whose page never says so has no script running (a blank
/// webview), and nothing there can answer its close request either (#607).
pub fn page_script_notice(label: &str, after: Duration) -> String {
    format!(
        "tablemax: page script of window {label:?} started {:.2}s after the app started",
        after.as_secs_f64()
    )
}

static APP_START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// How long the app has been running: from the first call, which `lib.rs`'s `run` makes first
/// ([`page_script_notice`]).
pub fn since_app_start() -> Duration {
    APP_START.get_or_init(Instant::now).elapsed()
}

/// Where a window's close stands. A window without an entry is idle: no close requested,
/// or the last one was cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Close held back, waiting for the frontend (or the fallback timer).
    Pending,
    /// Close held back while the frontend asks the user: the fallback does not close.
    Held,
    /// The page script runs but did not answer within [`UNRESPONSIVE_BOUND`]: the user is
    /// asked natively. The page can still answer (or hold) meanwhile.
    Unresponsive,
    /// The user chose to wait for a page that did not answer: the close stays requested (the
    /// page can still answer or hold), and a new close request starts a new round.
    Waited,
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
    /// When this round's close was requested: how long the page took is reported.
    requested: Instant,
    /// The page held this round's close to ask its user.
    asked: bool,
    /// The window's page script ran when this round started: its bound is
    /// [`UNRESPONSIVE_BOUND`] and its user is asked, else [`CLOSE_FALLBACK`] and it closes.
    script_runs: bool,
}

#[derive(Debug, Default)]
struct State {
    /// The windows with a close under way or let through; idle windows have no entry.
    gates: HashMap<String, Gate>,
    /// The last round handed out, over all windows: no two close requests share one, not
    /// even those of two windows that carried the same label one after the other.
    last_round: u64,
    /// The system's termination request waiting for its answer, if any: at most one.
    terminate: Option<PendingTerminate>,
    /// The last termination id handed out: a deadline only answers its own request.
    last_terminate: u64,
    /// The windows whose current page script runs (`window_ready` came, no page load since).
    scripts: std::collections::HashSet<String>,
}

/// What a round's bound does when it elapses ([`CloseGate::bound_elapsed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnBound {
    /// Close the window: its page script does not run. How long after the request.
    Close(Duration),
    /// Ask the user: the page script runs but did not answer.
    Ask,
    /// Nothing: the round was answered, held, superseded, or is another window's.
    Nothing,
}

/// What the user's answer about a page that does not respond does ([`CloseGate::user_answer`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnUserAnswer {
    /// Close the window, this long after its close request.
    Close(Duration),
    /// Keep it, its close still requested; this long after the request.
    Wait(Duration),
    /// Nothing: the page answered or held meanwhile, or the round is over.
    Nothing,
}

/// A termination request of the system told to wait ([`TerminateReply::Later`]).
struct PendingTerminate {
    id: u64,
    answer: TerminateAnswer,
}

impl std::fmt::Debug for PendingTerminate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingTerminate").field("id", &self.id).finish_non_exhaustive()
    }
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
        self.close_requested(label).0
    }

    /// [`Self::on_close_requested`], with the bound of a new round ([`CLOSE_FALLBACK`] or
    /// [`UNRESPONSIVE_BOUND`], by whether the page script runs).
    fn close_requested(&self, label: &str) -> (CloseDecision, Duration) {
        let mut s = self.state();
        match s.gates.get(label).map(|g| g.phase) {
            Some(Phase::Allowed) => (CloseDecision::Allow, Duration::ZERO),
            // Already waiting for the page, or asking its user: nothing new to send.
            Some(Phase::Pending | Phase::Unresponsive) => (CloseDecision::Defer { arm: None }, Duration::ZERO),
            None | Some(Phase::Held | Phase::Waited) => {
                s.last_round += 1;
                let round = s.last_round;
                let script_runs = s.scripts.contains(label);
                s.gates.insert(
                    label.to_owned(),
                    Gate {
                        phase: Phase::Pending,
                        round,
                        requested: Instant::now(),
                        asked: false,
                        script_runs,
                    },
                );
                let bound = if script_runs { UNRESPONSIVE_BOUND } else { CLOSE_FALLBACK };
                (CloseDecision::Defer { arm: Some(round) }, bound)
            }
        }
    }

    /// The page script of `label` started (`window_ready`): its closes now wait for its answer
    /// or its user's, never closed unasked by [`CLOSE_FALLBACK`].
    pub fn page_script_started(&self, label: &str) {
        self.state().scripts.insert(label.to_owned());
    }

    /// A new page load started in `label` (`lib.rs`'s `page_started`): no script of it runs
    /// until its own `window_ready`.
    pub fn page_script_gone(&self, label: &str) {
        self.state().scripts.remove(label);
    }

    /// The page of `label` asks its user before closing. True when a close of that window
    /// was pending and is now held (the fallback will not close it); false otherwise
    /// (nothing pending, or already allowed).
    pub fn hold(&self, label: &str) -> bool {
        match self.state().gates.get_mut(label) {
            Some(gate) if matches!(gate.phase, Phase::Pending | Phase::Held | Phase::Unresponsive | Phase::Waited) => {
                gate.phase = Phase::Held;
                gate.asked = true;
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
        self.confirm_answer(label).is_some()
    }

    /// [`Self::confirm`], with what the answer line says: how long after its close request
    /// the page answered, and whether it asked its user first.
    fn confirm_answer(&self, label: &str) -> Option<(Duration, bool)> {
        match self.state().gates.get_mut(label) {
            Some(gate) if matches!(gate.phase, Phase::Pending | Phase::Held | Phase::Unresponsive | Phase::Waited) => {
                gate.phase = Phase::Allowed;
                Some((gate.requested.elapsed(), gate.asked))
            }
            _ => None,
        }
    }

    /// The fallback timer of `round` fired for the window `label`. True when the caller must
    /// now close that window: only while that round is still pending there (not held,
    /// cancelled, confirmed, superseded, or the round of another window), and only when the
    /// page script did not run as the round started ([`Self::bound_elapsed`]).
    pub fn fallback(&self, label: &str, round: u64) -> bool {
        matches!(self.bound_elapsed(label, round), OnBound::Close(_))
    }

    /// The bound of `round` elapsed for the window `label`: close it (its page script did not
    /// run), ask its user (it did), or nothing (the round is no longer pending).
    pub fn bound_elapsed(&self, label: &str, round: u64) -> OnBound {
        match self.state().gates.get_mut(label) {
            Some(gate) if gate.phase == Phase::Pending && gate.round == round => {
                if gate.script_runs {
                    gate.phase = Phase::Unresponsive;
                    OnBound::Ask
                } else {
                    gate.phase = Phase::Allowed;
                    OnBound::Close(gate.requested.elapsed())
                }
            }
            _ => OnBound::Nothing,
        }
    }

    /// The user answered the question about `round` of `label` (`close`: close it now). Acts
    /// only while that question still stands: a page that answered or held meanwhile wins.
    pub fn user_answer(&self, label: &str, round: u64, close: bool) -> OnUserAnswer {
        match self.state().gates.get_mut(label) {
            Some(gate) if gate.phase == Phase::Unresponsive && gate.round == round => {
                if close {
                    gate.phase = Phase::Allowed;
                    OnUserAnswer::Close(gate.requested.elapsed())
                } else {
                    gate.phase = Phase::Waited;
                    OnUserAnswer::Wait(gate.requested.elapsed())
                }
            }
            _ => OnUserAnswer::Nothing,
        }
    }

    /// The window `label` is gone: its gate is dropped. Its late timers and confirmations
    /// find nothing, and a window that carries the label later starts idle.
    pub fn forget(&self, label: &str) {
        let mut s = self.state();
        s.gates.remove(label);
        s.scripts.remove(label);
    }

    /// A termination request now waits for its answer: its id. `None` (and `answer` dropped
    /// unused) when another one already waits.
    fn begin_terminate(&self, answer: TerminateAnswer) -> Option<u64> {
        let mut s = self.state();
        if s.terminate.is_some() {
            return None;
        }
        s.last_terminate += 1;
        let id = s.last_terminate;
        s.terminate = Some(PendingTerminate { id, answer });
        Some(id)
    }

    /// The answer of the waiting termination request (only if it is `id`, when given), taken:
    /// it is given once. Called outside the lock by the caller.
    fn take_terminate(&self, id: Option<u64>) -> Option<TerminateAnswer> {
        let mut s = self.state();
        let this_one = s
            .terminate
            .as_ref()
            .is_some_and(|pending| id.is_none_or(|id| id == pending.id));
        if this_one {
            s.terminate.take().map(|pending| pending.answer)
        } else {
            None
        }
    }

    /// Whether a termination request of the system waits for its answer.
    pub fn terminate_pending(&self) -> bool {
        self.state().terminate.is_some()
    }

    /// How many windows have a close under way or let through.
    #[cfg(test)]
    fn tracked(&self) -> usize {
        self.state().gates.len()
    }
}

/// What the fallback timer runs when it fires.
pub type Fallback = Box<dyn FnOnce() + Send>;

/// What the native question about a page that does not respond calls with the user's answer.
pub type UserAnswer = Box<dyn FnOnce(Choice) + Send>;

/// The window side of the handshake.
pub trait CloseTarget: Clone + Send + 'static {
    fn gate(&self) -> &CloseGate;
    /// The window's label, as Tauri knows it: the key of its gate. Everything below acts on
    /// the gate of the target it is given, so no window acts on another.
    fn label(&self) -> &str;
    /// Sends [`FLUSH_EVENT`] to this window's page, and to no other window. `payload` says
    /// whether the whole app is quitting, and for whom (the page words its question for it).
    fn request_flush(&self, payload: FlushPayload);
    /// Closes the window for real (its close request comes back, now allowed).
    fn close(&self);
    /// Puts the window in front of its user: unminimised, shown, focused (and the app shown,
    /// where an app can be hidden). Its page is about to ask a question in it.
    fn bring_to_front(&self);
    /// Runs `fire` once `bound` elapsed ([`CLOSE_FALLBACK`] or [`UNRESPONSIVE_BOUND`]), off
    /// the event loop.
    fn after_bound(&self, bound: Duration, fire: Fallback);
    /// Asks the user, natively, whether to close this window whose page does not answer
    /// ([`unresponsive_texts`]); `answer` is called once. Never blocks.
    fn ask_unresponsive(&self, answer: UserAnswer);
    /// Says on stderr that this window's page did not answer within [`UNRESPONSIVE_BOUND`]
    /// ([`unresponsive_notice`], best effort).
    fn unresponsive(&self) {
        crate::stderr::notice(&unresponsive_notice(self.label()));
    }
    /// Says on stderr what the user answered ([`unresponsive_answer_notice`], best effort).
    fn user_answered(&self, choice: Choice, after: Duration) {
        crate::stderr::notice(&unresponsive_answer_notice(self.label(), choice, after));
    }
    /// Says on stderr that the fallback, not the page, closed this window, `after` its close
    /// request ([`fallback_notice`], best effort).
    fn fallback_closed(&self, after: Duration) {
        crate::stderr::notice(&fallback_notice(self.label(), after));
    }
    /// Says on stderr that the page answered this window's close request ([`answer_notice`],
    /// best effort).
    fn answered(&self, after: Duration, asked: bool) {
        crate::stderr::notice(&answer_notice(self.label(), after, asked));
    }
}

/// A close request of a window. True when it must be prevented; a new round asks that
/// window's page to flush and arms that round's fallback.
pub fn on_close_requested<T: CloseTarget>(target: &T) -> bool {
    request_close(target, FlushPayload::CLOSE)
}

/// The app is quitting ([`exit_requested`]) and `target` is one of its open windows: the
/// same handshake as a close request of that window, with its page told that the app quits
/// (`quitting: true` in the event). A quit asked while the page shows its question for a
/// plain close is a new round, so the page hears of it. One asked while a plain close still
/// waits for the page's first answer starts no round (the page was asked a moment ago): if
/// the page then asks its user, it asks about a close, not a quit.
pub fn on_quit_requested<T: CloseTarget>(target: &T) -> bool {
    request_close(target, FlushPayload::QUIT)
}

fn request_close<T: CloseTarget>(target: &T, payload: FlushPayload) -> bool {
    match target.gate().close_requested(target.label()) {
        (CloseDecision::Allow, _) => false,
        (CloseDecision::Defer { arm }, bound) => {
            if let Some(round) = arm {
                target.request_flush(payload);
                let t = target.clone();
                target.after_bound(bound, Box::new(move || fallback_close(&t, round)));
            }
            true
        }
    }
}

/// The page of `target` flushed (`window_close_confirmed`): closes that window, once, and
/// only while its close is pending or held; then says so on stderr (after the close, as the
/// fallback does).
pub fn confirm_close<T: CloseTarget>(target: &T) {
    if let Some((after, asked)) = target.gate().confirm_answer(target.label()) {
        target.close();
        target.answered(after, asked);
    }
}

/// The page of `target` asks its user (`window_close_hold`): true when a close of that
/// window was pending and is now held. The window then comes to the front: a question in a
/// minimised or hidden window (Quit from the menu bar reaches those) is one nobody sees,
/// and with the fallback suspended the app would look stuck.
///
/// A termination request of the system waiting for the pages ([`terminate_requested`]) is
/// answered "cancel" at once: the question stays on screen and is answered as for ⌘Q
/// ("Discard and Quit" quits through the gate), and the system is not kept waiting on a user
/// who may be away. A log out, restart or shut down is then interrupted (macOS says so).
pub fn hold_close<T: CloseTarget>(target: &T) -> bool {
    let held = target.gate().hold(target.label());
    if held {
        target.bring_to_front();
        if let Some(answer) = target.gate().take_terminate(None) {
            answer(false);
        }
    }
    held
}

/// The user kept `target` open (`window_close_cancelled`): true when a held close of that
/// window was dropped.
pub fn cancel_close<T: CloseTarget>(target: &T) -> bool {
    target.gate().cancel(target.label())
}

/// The bound of `round` elapsed, only while that round is still pending in the window that
/// armed it (never while the user is asked, nor for an older round). A window whose page
/// script did not run is closed, then that is said on stderr (the close comes first: the
/// fallback is the safety net of a blank page, and nothing about reporting it may keep the
/// window open). One whose page script runs is never closed unasked (#795): it comes to the
/// front and its user is asked natively; a termination request of the system that waits is
/// answered "cancel" at once, as when a page asks ([`hold_close`]).
pub fn fallback_close<T: CloseTarget>(target: &T, round: u64) {
    match target.gate().bound_elapsed(target.label(), round) {
        OnBound::Close(after) => {
            target.close();
            target.fallback_closed(after);
        }
        OnBound::Ask => {
            target.unresponsive();
            target.bring_to_front();
            if let Some(answer) = target.gate().take_terminate(None) {
                answer(false);
            }
            let t = target.clone();
            target.ask_unresponsive(Box::new(move |choice| user_answered(&t, round, choice)));
        }
        OnBound::Nothing => {}
    }
}

/// The user answered the question about `round` of `target` ([`fallback_close`]): closes the
/// window when they chose to and the question still stood, then says so on stderr. A question
/// that could not be shown keeps the window, as "wait" does (a new close request asks again).
pub fn user_answered<T: CloseTarget>(target: &T, round: u64, choice: Choice) {
    match target.gate().user_answer(target.label(), round, choice == Choice::Close) {
        OnUserAnswer::Close(after) => {
            target.close();
            target.user_answered(Choice::Close, after);
        }
        OnUserAnswer::Wait(after) => target.user_answered(choice, after),
        OnUserAnswer::Nothing => {}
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
        ExitDecision::CloseWindowFirst => quit_windows(windows, FlushPayload::QUIT),
    }
}

/// Hands every window to its gate for a quit ([`on_quit_requested`], its page told
/// `payload`): true while at least one close is held.
fn quit_windows<T: CloseTarget>(windows: &[T], payload: FlushPayload) -> bool {
    let mut held = false;
    for window in windows {
        // Every window is asked, also after one already holds the exit.
        held |= request_close(window, payload);
    }
    held
}

/// What the system is told when it asks the app to terminate (macOS
/// `applicationShouldTerminate:`, `terminate.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminateReply {
    /// Terminate now (`NSTerminateNow`): no window is open, or every window's close already
    /// went through (its page flushed, or its fallback fired).
    Now,
    /// Wait (`NSTerminateLater`): the windows close through their gates first, and the
    /// request's [`TerminateAnswer`] is called once with the outcome. The number names the
    /// request for its deadline ([`terminate_deadline`]).
    Later(u64),
    /// Do not terminate (`NSTerminateCancel`): another request already waits, and decides.
    Cancel,
}

/// How a termination request told to wait is answered, once: true terminates the app, false
/// cancels the termination (the app stays; a log out or shut down is interrupted).
pub type TerminateAnswer = Box<dyn FnOnce(bool) + Send>;

/// How long a termination request waits at most. Longer than [`CLOSE_FALLBACK`]: a window
/// whose page script does not run is closed by its fallback first, as for ⌘Q. Shorter than
/// [`UNRESPONSIVE_BOUND`]: a page that runs but does not answer is never closed unasked
/// (#795), so the request is cancelled at this deadline and the windows come forward; the
/// native question about that page follows at its own bound. Past it, no window's close got
/// through and none asked: a log out is interrupted, never hung, and nothing is dropped
/// unasked.
pub const TERMINATE_DEADLINE: Duration = Duration::from_secs(5);

/// The system asks the app to terminate, with its open windows: the same handshake as a Quit
/// ([`exit_requested`]), every window handed to its gate with its page told that the app
/// quits, and whether for a log out, restart or shut down (`system_request`: the page's
/// question then says that it stopped it, [`FlushPayload::system_request`]). With nothing to wait for (no window, or every close already let through):
/// [`TerminateReply::Now`]. Otherwise [`TerminateReply::Later`], and `answer` is called once:
/// true once the last window is gone ([`exit_through_pending_terminate`]), false as soon as a
/// page asks its user ([`hold_close`]) or at the deadline ([`terminate_deadline`]). A request
/// while another one waits is cancelled and asks no page again.
pub fn terminate_requested<T: CloseTarget>(
    gate: &CloseGate,
    windows: &[T],
    system_request: bool,
    answer: TerminateAnswer,
) -> TerminateReply {
    // Recorded before any page is asked: whatever a page answers finds the request.
    let Some(id) = gate.begin_terminate(answer) else {
        return TerminateReply::Cancel;
    };
    let payload = if system_request {
        FlushPayload::SYSTEM_QUIT
    } else {
        FlushPayload::QUIT
    };
    if quit_windows(windows, payload) {
        TerminateReply::Later(id)
    } else {
        // Nothing to wait for: answered by the reply itself.
        gate.take_terminate(Some(id));
        TerminateReply::Now
    }
}

/// An exit that [`exit_requested`] did not hold (in practice Tauri's own request once the
/// last window is gone, `code: None`), while a termination request of the system waits: that
/// request is answered "terminate" and true is returned. The caller then holds Tauri's exit
/// and the system ends the process (macOS: `applicationWillTerminate:`, then
/// `RunEvent::Exit`); two exits at once would race (Tauri would stop the run loop from inside
/// AppKit's wait). A restart answers nothing: it cannot be held and starts the new process
/// itself.
pub fn exit_through_pending_terminate(gate: &CloseGate, code: Option<i32>) -> bool {
    if code == Some(tauri::RESTART_EXIT_CODE) {
        return false;
    }
    match gate.take_terminate(None) {
        Some(answer) => {
            answer(true);
            true
        }
        None => false,
    }
}

/// The deadline ([`TERMINATE_DEADLINE`]) of termination request `id` passed. When it still
/// waits it is answered "cancel" and every open window comes to the front: true. An answered
/// request, or another one, is left alone.
pub fn terminate_deadline<T: CloseTarget>(gate: &CloseGate, id: u64, windows: &[T]) -> bool {
    match gate.take_terminate(Some(id)) {
        Some(answer) => {
            answer(false);
            for window in windows {
                window.bring_to_front();
            }
            true
        }
        None => false,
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
    fn request_flush(&self, payload: FlushPayload) {
        use tauri::{Emitter, EventTarget};
        // To the page of this window only (`emit` reaches the listeners of every window).
        let _ = self.emit_to(
            EventTarget::webview_window(tauri::Window::label(self)),
            FLUSH_EVENT,
            payload,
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
    fn after_bound(&self, bound: Duration, fire: Fallback) {
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(bound).await;
            fire();
        });
    }
    fn ask_unresponsive(&self, answer: UserAnswer) {
        let texts = unresponsive_texts();
        // Not attached to the window: the page may still answer and close it while the
        // question shows, and a late answer then finds no question (`user_answer`).
        let dialog = rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(&texts.title)
            .set_description(&texts.text)
            .set_buttons(unresponsive_buttons(texts));
        // Shown from the main thread (AppKit and GTK need it) and awaited on a thread of its
        // own, as tauri-plugin-dialog does; the answer is taken once, also when the event loop
        // is gone and the closure never runs.
        let slot = std::sync::Arc::new(Mutex::new(Some(answer)));
        let take = |slot: &Mutex<Option<UserAnswer>>| slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        let shown = slot.clone();
        let fallback = slot.clone();
        let posted = self.run_on_main_thread(move || {
            // Contained (`panics`): a panic showing the dialog is the dialog not shown.
            crate::panics::contain(
                "unresponsive-page dialog",
                || {
                    if let Some(answer) = take(&fallback) {
                        answer(Choice::NotShown);
                    }
                },
                || {
                    let pending = dialog.show();
                    std::thread::spawn(move || {
                        let result = tauri::async_runtime::block_on(pending);
                        if let Some(answer) = take(&shown) {
                            answer(unresponsive_choice(unresponsive_texts(), &result));
                        }
                    });
                },
            );
        });
        if posted.is_err()
            && let Some(answer) = take(&slot)
        {
            answer(Choice::NotShown);
        }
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
        /// What each flush request said.
        payloads: Arc<Mutex<Vec<FlushPayload>>>,
        /// How many times the window was brought to the front.
        fronts: Arc<AtomicUsize>,
        /// The delay of each close by the fallback, as reported.
        fallback_delays: Arc<Mutex<Vec<Duration>>>,
        /// Each answer of the page, as reported: its delay, whether its user was asked.
        answers: Arc<Mutex<Vec<(Duration, bool)>>>,
        /// The bound of each armed round, in order.
        bounds: Arc<Mutex<Vec<Duration>>>,
        /// Each native question about a page that does not respond, until answered.
        questions: Arc<Mutex<Vec<Option<UserAnswer>>>>,
        /// "Did not respond" lines.
        unresponsive_lines: Arc<AtomicUsize>,
        /// Each answer of the user, as reported (`Some`: closed after that delay).
        user_answers: Arc<Mutex<Vec<Option<Duration>>>>,
        /// Each answer of the user, as reported.
        choices: Arc<Mutex<Vec<Choice>>>,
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
        fn request_flush(&self, payload: FlushPayload) {
            self.flushes.fetch_add(1, Ordering::SeqCst);
            self.payloads.lock().unwrap().push(payload);
        }
        fn close(&self) {
            self.closes.fetch_add(1, Ordering::SeqCst);
            // The real window's close comes back as a close request.
            assert!(!on_close_requested(self), "a confirmed close goes through");
        }
        fn bring_to_front(&self) {
            self.fronts.fetch_add(1, Ordering::SeqCst);
        }
        fn after_bound(&self, bound: Duration, fire: Fallback) {
            self.bounds.lock().unwrap().push(bound);
            self.fallbacks.lock().unwrap().push(Some(fire));
        }
        fn ask_unresponsive(&self, answer: UserAnswer) {
            self.questions.lock().unwrap().push(Some(answer));
        }
        fn unresponsive(&self) {
            self.unresponsive_lines.fetch_add(1, Ordering::SeqCst);
        }
        fn user_answered(&self, choice: Choice, after: Duration) {
            self.user_answers.lock().unwrap().push((choice == Choice::Close).then_some(after));
            self.choices.lock().unwrap().push(choice);
        }
        fn fallback_closed(&self, after: Duration) {
            self.notices.fetch_add(1, Ordering::SeqCst);
            self.fallback_delays.lock().unwrap().push(after);
            assert!(!self.notice_panics, "stderr is a closed pipe");
        }
        fn answered(&self, after: Duration, asked: bool) {
            self.answers.lock().unwrap().push((after, asked));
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
                payloads: Arc::default(),
                fronts: Arc::default(),
                fallback_delays: Arc::default(),
                answers: Arc::default(),
                bounds: Arc::default(),
                questions: Arc::default(),
                unresponsive_lines: Arc::default(),
                user_answers: Arc::default(),
                choices: Arc::default(),
            }
        }
        /// The bound of each round armed so far.
        fn bounds(&self) -> Vec<Duration> {
            self.bounds.lock().unwrap().clone()
        }
        /// How many native questions were asked.
        fn asked_natively(&self) -> usize {
            self.questions.lock().unwrap().len()
        }
        /// The user answers the `n`-th native question (0-based); true: close the window.
        fn answer_question(&self, n: usize, close: bool) {
            self.answer_question_with(n, if close { Choice::Close } else { Choice::Wait });
        }
        fn answer_question_with(&self, n: usize, choice: Choice) {
            let answer = self.questions.lock().unwrap()[n].take().expect("asked, not answered yet");
            answer(choice);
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
            self.payloads.lock().unwrap().iter().map(|p| p.quitting).collect()
        }
        /// What each flush request of this window said, in order (true: a log out, restart
        /// or shut down of the system).
        fn said_system(&self) -> Vec<bool> {
            self.payloads.lock().unwrap().iter().map(|p| p.system_request).collect()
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
        /// The fallback of this window's latest round fires (a page that never answers).
        fn fire_last_fallback(&self) {
            let last = self.fallbacks.lock().unwrap().len() - 1;
            self.fire_fallback(last);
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
        // The shape `flushRequestFrom` (src/lib/windowClose.ts) reads.
        assert_eq!(
            serde_json::to_value(FlushPayload::CLOSE).unwrap(),
            serde_json::json!({ "quitting": false, "systemRequest": false })
        );
        assert_eq!(
            serde_json::to_value(FlushPayload::QUIT).unwrap(),
            serde_json::json!({ "quitting": true, "systemRequest": false })
        );
        assert_eq!(
            serde_json::to_value(FlushPayload::SYSTEM_QUIT).unwrap(),
            serde_json::json!({ "quitting": true, "systemRequest": true })
        );
    }

    #[test]
    fn fallback_notice_names_the_window_and_the_delay() {
        assert_eq!(
            fallback_notice(MAIN, Duration::from_millis(2_043)),
            "tablemax: window \"main\" did not answer its close request within 2s, closed by the fallback after 2.04s"
        );
        // A label is printed escaped, on one line.
        assert!(!fallback_notice("a\nb", Duration::ZERO).contains('\n'));
    }

    #[test]
    fn answer_notice_names_the_window_the_delay_and_whether_the_user_was_asked() {
        assert_eq!(
            answer_notice(MAIN, Duration::from_millis(48), false),
            "tablemax: window \"main\" answered its close request after 0.05s"
        );
        assert_eq!(
            answer_notice(MAIN, Duration::from_millis(12_300), true),
            "tablemax: window \"main\" answered its close request after 12.30s, its user asked first"
        );
        // Never mistaken for the fallback's line, which the smoke tests look for.
        assert!(!answer_notice(MAIN, CLOSE_FALLBACK, false).contains("closed by the fallback"));
        assert!(!answer_notice("a\nb", Duration::ZERO, false).contains('\n'));
    }

    #[test]
    fn page_script_notice_names_the_window() {
        assert_eq!(
            page_script_notice(MAIN, Duration::from_millis(420)),
            "tablemax: page script of window \"main\" started 0.42s after the app started"
        );
        assert!(!page_script_notice("a\nb", Duration::ZERO).contains('\n'));
    }

    #[test]
    fn handler_reports_how_each_close_went_and_after_how_long() {
        // The page answered: one answer line, no fallback line, the delay measured from the
        // close request.
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        std::thread::sleep(Duration::from_millis(20));
        confirm_close(&w);
        w.fire_fallback(0);
        let answers = w.answers.lock().unwrap().clone();
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert!(answers[0].0 >= Duration::from_millis(20), "{answers:?}");
        assert!(!answers[0].1, "nobody was asked");
        assert_eq!(w.notices.load(Ordering::SeqCst), 0);
        // The page asked its user first: the answer line says so.
        let asked = FakeWindow::default();
        assert!(on_close_requested(&asked));
        assert!(hold_close(&asked));
        confirm_close(&asked);
        assert_eq!(asked.answers.lock().unwrap().iter().map(|a| a.1).collect::<Vec<_>>(), [true]);
        // A silent page: one fallback line with the delay, no answer line, and a late
        // confirmation reports nothing more.
        let silent = FakeWindow::default();
        assert!(on_close_requested(&silent));
        std::thread::sleep(Duration::from_millis(20));
        silent.fire_fallback(0);
        confirm_close(&silent);
        let fell_back = silent.fallback_delays.lock().unwrap().clone();
        assert_eq!(fell_back.len(), 1);
        assert!(fell_back[0] >= Duration::from_millis(20), "{fell_back:?}");
        assert!(silent.answers.lock().unwrap().is_empty());
    }

    #[test]
    fn a_new_round_restarts_the_clock() {
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert!(hold_close(&w));
        std::thread::sleep(Duration::from_millis(60));
        // Closed again while the question shows: a new round, timed from this request.
        assert!(on_close_requested(&w));
        confirm_close(&w);
        let answers = w.answers.lock().unwrap().clone();
        assert!(answers[0].0 < Duration::from_millis(60), "{answers:?}");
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
        // Neither is the system's log out.
        assert!(w.said_system().iter().chain(&main.said_system()).all(|s| !s));
        // The real window sends the payload it is given, as the event's payload.
        let body = real_window_method("request_flush");
        assert!(body.contains("fn request_flush(&self, payload: FlushPayload)"), "{body}");
        assert!(body.contains("FLUSH_EVENT,\n            payload,\n"), "{body}");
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

    // ---- The system asks the app to terminate (macOS: Dock ▸ Quit, Apple event, log out) ----

    /// The app around the gate, as far as quitting goes: its windows; what Tauri does once a
    /// window's close went through (the window is destroyed and its gate forgotten, and after
    /// the last one Tauri asks to exit with `code: None`, which `lib.rs` hands to
    /// `exit_requested` and `exit_through_pending_terminate`); and what the system was told.
    struct Model {
        gate: Arc<CloseGate>,
        windows: Vec<FakeWindow>,
        /// Every answer given to a termination told to wait (true: terminate).
        answers: Arc<Mutex<Vec<bool>>>,
        /// The reply of the last termination request.
        reply: Option<TerminateReply>,
        ended: Option<Ended>,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Ended {
        /// Tauri exited (its exit request was let through).
        ByTauri,
        /// The system terminated the app (`NSTerminateNow`, or a later "terminate").
        BySystem,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Route {
        /// ⌘Q and the menu's Quit: `AppHandle::exit(0)`.
        Quit,
        /// The window's close button (the last window).
        CloseButton,
        /// `applicationShouldTerminate:`: Dock ▸ Quit, an Apple event `quit`, log out,
        /// restart, shut down.
        System,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Page {
        /// Nothing pending: the page flushes and confirms.
        Flushes,
        /// A frozen page: it never answers, the fallback fires.
        Silent,
        /// Pending changes: the page asks, the user chooses "Discard and Quit".
        AsksThenDiscards,
        /// Pending changes: the page asks, the user chooses Cancel.
        AsksThenCancels,
        /// Pending changes: the page asks, nobody answers (the fallback fires, in vain).
        AsksNobodyAnswers,
    }

    impl Model {
        fn with_windows(labels: &[&'static str]) -> Self {
            let gate = Arc::new(CloseGate::default());
            Self {
                windows: labels
                    .iter()
                    .map(|&l| FakeWindow::labelled(l, gate.clone()))
                    .collect(),
                gate,
                answers: Arc::default(),
                reply: None,
                ended: None,
            }
        }
        fn answer(&self) -> TerminateAnswer {
            let answers = self.answers.clone();
            Box::new(move |terminate| answers.lock().unwrap().push(terminate))
        }
        fn answers(&self) -> Vec<bool> {
            self.answers.lock().unwrap().clone()
        }
        fn window(&self, label: &str) -> FakeWindow {
            self.windows.iter().find(|w| w.label == label).unwrap().clone()
        }
        /// An exit request as `lib.rs` handles it: held by the gate, or answered to a
        /// waiting termination (then held too: the system ends the process), or let through.
        fn tauri_exit_request(&mut self, code: Option<i32>) {
            let held = exit_requested(code, &self.windows)
                || exit_through_pending_terminate(&self.gate, code);
            if self.ended.is_none() {
                if self.answers().last() == Some(&true) {
                    self.ended = Some(Ended::BySystem);
                } else if !held {
                    self.ended = Some(Ended::ByTauri);
                }
            }
        }
        fn system_terminate(&mut self) -> TerminateReply {
            let reply = terminate_requested(&self.gate, &self.windows, false, self.answer());
            if reply == TerminateReply::Now && self.ended.is_none() {
                self.ended = Some(Ended::BySystem);
            }
            self.reply = Some(reply);
            reply
        }
        fn route(&mut self, route: Route) {
            match route {
                Route::Quit => self.tauri_exit_request(Some(0)),
                Route::CloseButton => {
                    assert!(on_close_requested(&self.windows[0]), "the close is held")
                }
                Route::System => {
                    self.system_terminate();
                }
            }
            self.settle();
        }
        fn page(&mut self, label: &str, page: Page) {
            let w = self.window(label);
            match page {
                Page::Flushes => confirm_close(&w),
                Page::Silent => w.fire_last_fallback(),
                Page::AsksThenDiscards => {
                    assert!(hold_close(&w));
                    confirm_close(&w);
                }
                Page::AsksThenCancels => {
                    assert!(hold_close(&w));
                    assert!(cancel_close(&w));
                }
                Page::AsksNobodyAnswers => {
                    assert!(hold_close(&w));
                    w.fire_last_fallback();
                }
            }
            self.settle();
        }
        /// The deadline of the last termination told to wait.
        fn deadline(&mut self) -> bool {
            let Some(TerminateReply::Later(id)) = self.reply else {
                return false;
            };
            let fired = terminate_deadline(&self.gate, id, &self.windows);
            self.settle();
            fired
        }
        /// What Tauri does next: windows whose close went through are destroyed; once none
        /// is left it asks to exit.
        fn settle(&mut self) {
            let closed: Vec<&str> = self
                .windows
                .iter()
                .filter(|w| w.counts().1 > 0)
                .map(|w| w.label)
                .collect();
            for label in &closed {
                self.gate.forget(label);
            }
            self.windows.retain(|w| !closed.contains(&w.label));
            if !closed.is_empty() && self.windows.is_empty() {
                self.tauri_exit_request(None);
            }
        }
    }

    #[test]
    fn every_route_goes_through_the_same_gate() {
        // The decision table of spec decision 9 (#526): whatever ends the app, its page is
        // asked first (session flushed, the question when changes are pending), Cancel keeps
        // the app, and a page that never answers is closed by the 2 s fallback. On top, for
        // the system's request (macOS `applicationShouldTerminate:`): the reply it gets, and
        // the one later answer (true: terminate, false: the termination is cancelled, a log
        // out is interrupted).
        use Ended::*;
        use Page::*;
        use Route::*;
        #[rustfmt::skip]
        let table: &[(Route, Page, Option<Ended>, &[bool])] = &[
            // route        page                 how the app ends   answers to the system
            (Quit,          Flushes,             Some(ByTauri),     &[]),
            (Quit,          Silent,              Some(ByTauri),     &[]),
            (Quit,          AsksThenDiscards,    Some(ByTauri),     &[]),
            (Quit,          AsksThenCancels,     None,              &[]),
            (Quit,          AsksNobodyAnswers,   None,              &[]),
            (CloseButton,   Flushes,             Some(ByTauri),     &[]),
            (CloseButton,   Silent,              Some(ByTauri),     &[]),
            (CloseButton,   AsksThenDiscards,    Some(ByTauri),     &[]),
            (CloseButton,   AsksThenCancels,     None,              &[]),
            (CloseButton,   AsksNobodyAnswers,   None,              &[]),
            // The system waits while the page flushes, then terminates the app itself.
            (System,        Flushes,             Some(BySystem),    &[true]),
            (System,        Silent,              Some(BySystem),    &[true]),
            // A question on screen cancels the termination at once; "Discard and Quit"
            // then quits as ⌘Q does.
            (System,        AsksThenDiscards,    Some(ByTauri),     &[false]),
            (System,        AsksThenCancels,     None,              &[false]),
            (System,        AsksNobodyAnswers,   None,              &[false]),
        ];
        for &(route, page, ended, answers) in table {
            let mut app = Model::with_windows(&[MAIN]);
            let w = app.window(MAIN);
            app.route(route);
            assert_eq!(app.ended, None, "{route:?} {page:?}: nothing ends before the page");
            assert_eq!(w.counts(), (1, 0), "{route:?} {page:?}: the page is asked once");
            assert_eq!(w.said_quitting(), [route != CloseButton], "{route:?} {page:?}");
            if route == System {
                assert!(matches!(app.reply, Some(TerminateReply::Later(_))), "{page:?}");
                assert!(app.answers().is_empty(), "{page:?}: no answer before the page");
            }
            app.page(MAIN, page);
            assert_eq!(app.ended, ended, "{route:?} {page:?}");
            assert_eq!(app.answers(), answers, "{route:?} {page:?}");
            let asked = matches!(page, AsksThenDiscards | AsksThenCancels | AsksNobodyAnswers);
            assert_eq!(w.fronted(), usize::from(asked), "{route:?} {page:?}");
            // The deadline after that changes nothing: the system was answered once, or
            // never asked.
            assert!(!app.deadline(), "{route:?} {page:?}");
            assert_eq!(app.answers(), answers, "{route:?} {page:?}");
            assert_eq!(w.fronted(), usize::from(asked), "{route:?} {page:?}");
            assert!(!app.gate.terminate_pending(), "{route:?} {page:?}");
        }
    }

    #[test]
    fn a_termination_past_its_deadline_is_cancelled_and_the_window_comes_forward() {
        // The pages did not get through within TERMINATE_DEADLINE (none asked, none
        // closed): the system is told "cancel" (a log out is interrupted, never hung) and
        // the windows come forward. The quit itself goes on as for ⌘Q.
        let mut app = Model::with_windows(&[MAIN]);
        let w = app.window(MAIN);
        app.route(Route::System);
        assert!(app.deadline());
        assert_eq!(app.answers(), [false]);
        assert_eq!((w.fronted(), app.ended), (1, None));
        // The page answers late: its window closes, Tauri exits; the system is not
        // answered twice.
        app.page(MAIN, Page::Flushes);
        assert_eq!((app.answers(), app.ended), (vec![false], Some(Ended::ByTauri)));
        // Late question instead: the system is not answered twice either.
        let mut app = Model::with_windows(&[MAIN]);
        app.route(Route::System);
        assert!(app.deadline());
        assert!(!app.deadline(), "one answer per termination");
        app.page(MAIN, Page::AsksThenCancels);
        assert_eq!((app.answers(), app.ended), (vec![false], None));
    }

    #[test]
    fn a_termination_with_nothing_to_wait_for_goes_on_now() {
        // No window open: nothing to ask, the system terminates the app at once.
        let mut app = Model::with_windows(&[]);
        assert_eq!(app.system_terminate(), TerminateReply::Now);
        assert_eq!(app.ended, Some(Ended::BySystem));
        // Every window's close already let through (confirmed, or closed by the fallback):
        // their pages flushed, nothing is asked again.
        let mut app = Model::with_windows(&[MAIN, OTHER]);
        let (main, other) = (app.window(MAIN), app.window(OTHER));
        assert!(on_close_requested(&main));
        assert!(on_close_requested(&other));
        confirm_close(&main);
        other.fire_fallback(0);
        assert_eq!(app.system_terminate(), TerminateReply::Now);
        assert_eq!((main.counts(), other.counts()), ((1, 1), (1, 1)));
        assert!(app.answers().is_empty());
        assert!(!app.gate.terminate_pending(), "nothing waits");
    }

    #[test]
    fn a_second_termination_while_one_waits_is_cancelled() {
        // Dock ▸ Quit twice, or a log out during a Dock ▸ Quit: the first one decides, the
        // second is told "cancel" at once and asks no page again.
        let mut app = Model::with_windows(&[MAIN]);
        let w = app.window(MAIN);
        app.route(Route::System);
        assert_eq!(app.system_terminate(), TerminateReply::Cancel);
        assert_eq!(w.counts(), (1, 0));
        assert!(app.gate.terminate_pending(), "the first one still waits");
        app.page(MAIN, Page::Flushes);
        assert_eq!((app.answers(), app.ended), (vec![true], Some(Ended::BySystem)));
        // Once answered, a new request is handled anew (here after a question: Later).
        let mut app = Model::with_windows(&[MAIN]);
        app.route(Route::System);
        app.page(MAIN, Page::AsksThenCancels);
        assert!(matches!(app.system_terminate(), TerminateReply::Later(_)));
        assert_eq!(app.window(MAIN).counts(), (2, 0), "asked again");
    }

    #[test]
    fn a_termination_asks_every_window_and_waits_for_the_last() {
        // Several windows (multi-window, later): each is asked as for a Quit; the system is
        // answered when the last one is gone, or at the first question.
        let mut app = Model::with_windows(&[MAIN, OTHER]);
        let (main, other) = (app.window(MAIN), app.window(OTHER));
        app.route(Route::System);
        assert_eq!((main.said_quitting(), other.said_quitting()), (vec![true], vec![true]));
        app.page(MAIN, Page::Flushes);
        assert!(app.answers().is_empty(), "one window is still open");
        assert_eq!(app.ended, None);
        app.page(OTHER, Page::Silent);
        assert_eq!((app.answers(), app.ended), (vec![true], Some(Ended::BySystem)));
        // A question in either window cancels the termination.
        let mut app = Model::with_windows(&[MAIN, OTHER]);
        app.route(Route::System);
        app.page(MAIN, Page::Flushes);
        app.page(OTHER, Page::AsksThenCancels);
        assert_eq!((app.answers(), app.ended), (vec![false], None));
        // A window that showed its own close question before the system's request is asked
        // again, now as a quit.
        let mut app = Model::with_windows(&[MAIN]);
        let w = app.window(MAIN);
        assert!(on_close_requested(&w));
        assert!(hold_close(&w));
        app.route(Route::System);
        assert_eq!(w.said_quitting(), [false, true]);
        assert!(matches!(app.reply, Some(TerminateReply::Later(_))));
        app.page(MAIN, Page::AsksThenDiscards);
        assert_eq!((app.answers(), app.ended), (vec![false], Some(Ended::ByTauri)));
    }

    #[test]
    fn only_a_quit_answers_a_waiting_termination() {
        // While a termination waits: a restart is left alone (it cannot be held, and it
        // starts the new process itself); a held ⌘Q answers nothing; a ⌘Q let through
        // (every window already closing) answers "terminate", once.
        let gate = Arc::new(CloseGate::default());
        let answers: Arc<Mutex<Vec<bool>>> = Arc::default();
        let answer = {
            let answers = answers.clone();
            Box::new(move |t| answers.lock().unwrap().push(t)) as TerminateAnswer
        };
        let w = FakeWindow::labelled(MAIN, gate.clone());
        assert!(matches!(
            terminate_requested(&gate, std::slice::from_ref(&w), false, answer),
            TerminateReply::Later(_)
        ));
        assert!(!exit_through_pending_terminate(&gate, Some(tauri::RESTART_EXIT_CODE)));
        assert!(gate.terminate_pending());
        assert!(exit_through_pending_terminate(&gate, Some(0)));
        assert!(!exit_through_pending_terminate(&gate, None), "answered once");
        assert_eq!(*answers.lock().unwrap(), [true]);
        // Without a waiting termination, nothing is answered and Tauri's exit goes on.
        assert!(!exit_through_pending_terminate(&CloseGate::default(), None));
    }

    #[test]
    fn a_system_termination_tells_every_page_it_is_the_systems() {
        // A log out, restart or shut down (#585): every window's page is told, so its
        // question can say that the log out was stopped; a Dock Quit tells none.
        let gate = Arc::new(CloseGate::default());
        let main = FakeWindow::labelled(MAIN, gate.clone());
        let other = main.sibling(OTHER);
        let both = [main.clone(), other.clone()];
        assert!(matches!(
            terminate_requested(&gate, &both, true, Box::new(|_| {})),
            TerminateReply::Later(_)
        ));
        assert_eq!((main.said_quitting(), other.said_quitting()), (vec![true], vec![true]));
        assert_eq!((main.said_system(), other.said_system()), (vec![true], vec![true]));
        // The page asks its user: the system is answered "cancel" as for any termination.
        assert!(hold_close(&main));
        assert!(!gate.terminate_pending());
        assert!(cancel_close(&main));
        // The main window's close button afterwards: a plain close again.
        assert!(on_close_requested(&main));
        assert_eq!(main.said_system(), [true, false]);
        // A Dock Quit (no quit reason) is not the system's.
        let gate = Arc::new(CloseGate::default());
        let w = FakeWindow::labelled(MAIN, gate.clone());
        terminate_requested(&gate, std::slice::from_ref(&w), false, Box::new(|_| {}));
        assert_eq!((w.said_quitting(), w.said_system()), (vec![true], vec![false]));
    }

    #[test]
    fn the_termination_deadline_outlasts_the_fallback() {
        // A silent page is closed by its fallback (as for ⌘Q) before the deadline cancels
        // the termination; and the system is not kept waiting long.
        assert!(TERMINATE_DEADLINE >= CLOSE_FALLBACK + Duration::from_secs(2));
        assert!(TERMINATE_DEADLINE <= Duration::from_secs(10));
        // A deadline of another termination, or of none, does nothing.
        let gate = Arc::new(CloseGate::default());
        assert!(!terminate_deadline(&gate, 1, &no_windows()));
        let w = FakeWindow::labelled(MAIN, gate.clone());
        let TerminateReply::Later(id) =
            terminate_requested(&gate, std::slice::from_ref(&w), false, Box::new(|_| {}))
        else {
            panic!("a window is open: the termination waits");
        };
        assert!(!terminate_deadline(&gate, id + 1, std::slice::from_ref(&w)));
        assert_eq!(w.fronted(), 0);
        assert!(terminate_deadline(&gate, id, std::slice::from_ref(&w)));
        assert_eq!(w.fronted(), 1);
    }

    // ---- #795: a page whose script runs is never closed unasked ----

    #[test]
    fn a_page_that_never_started_closes_after_the_short_fallback() {
        // The #793 path: a blank webview, nothing to answer, nothing to lose.
        let w = FakeWindow::default();
        assert!(on_close_requested(&w));
        assert_eq!(w.bounds(), vec![CLOSE_FALLBACK]);
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 1), "closed by the fallback");
        assert_eq!(w.notices.load(Ordering::SeqCst), 1, "with the fallback's line");
        assert_eq!(w.asked_natively(), 0);
    }

    #[test]
    fn a_started_page_that_stays_silent_is_not_closed_but_its_user_is_asked() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        assert!(on_close_requested(&w));
        assert_eq!(w.bounds(), vec![UNRESPONSIVE_BOUND], "not the 2 s fallback");
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 0), "a busy page with pending edits is not closed unasked");
        assert_eq!(w.notices.load(Ordering::SeqCst), 0, "no fallback line");
        assert_eq!(w.unresponsive_lines.load(Ordering::SeqCst), 1);
        assert_eq!(w.asked_natively(), 1);
        assert_eq!(w.fronted(), 1, "the window comes forward with the question");
        // A second click while the question shows sends nothing new.
        assert!(on_close_requested(&w));
        assert_eq!(w.counts(), (1, 0));
        // "Close Window": closed, and said.
        w.answer_question(0, true);
        assert_eq!(w.counts(), (1, 1));
        assert!(matches!(w.user_answers.lock().unwrap()[..], [Some(_)]));
        assert_eq!(w.gate.on_close_requested(MAIN), CloseDecision::Allow);
    }

    #[test]
    fn waiting_keeps_the_window_and_the_page_can_still_answer() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        on_close_requested(&w);
        w.fire_fallback(0);
        w.answer_question(0, false);
        assert_eq!(w.counts(), (1, 0), "kept open");
        assert!(matches!(w.user_answers.lock().unwrap()[..], [None]));
        // The page, no longer busy, answers the request it got: the window closes.
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
        assert_eq!(w.answers.lock().unwrap().len(), 1);
    }

    #[test]
    fn after_waiting_a_new_close_request_starts_a_new_round() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        on_close_requested(&w);
        w.fire_fallback(0);
        w.answer_question(0, false);
        assert!(on_close_requested(&w), "held again");
        assert_eq!(w.counts(), (2, 0), "the page is asked again");
        assert_eq!(w.bounds(), vec![UNRESPONSIVE_BOUND, UNRESPONSIVE_BOUND]);
        w.fire_fallback(1);
        assert_eq!(w.asked_natively(), 2, "and so is its user, at the bound");
        w.answer_question(1, true);
        assert_eq!(w.counts(), (2, 1));
    }

    #[test]
    fn a_page_that_asks_while_the_native_question_shows_wins() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        on_close_requested(&w);
        w.fire_fallback(0);
        // The page woke up and asks about its pending changes.
        assert!(hold_close(&w));
        w.answer_question(0, true);
        assert_eq!(w.counts(), (1, 0), "the late native answer closes nothing");
        assert!(w.user_answers.lock().unwrap().is_empty());
        // The page's own question decides: kept.
        assert!(cancel_close(&w));
        assert_eq!(w.counts(), (1, 0));
    }

    #[test]
    fn an_answer_of_an_older_round_does_nothing() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        on_close_requested(&w);
        w.fire_fallback(0);
        confirm_close(&w);
        assert_eq!(w.counts(), (1, 1));
        w.answer_question(0, true);
        assert_eq!(w.counts(), (1, 1), "no second close");
    }

    #[test]
    fn a_new_page_load_takes_the_short_fallback_again() {
        // A reload (or a crashed webview loaded again) whose script has not reported in.
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        w.gate.page_script_gone(MAIN);
        on_close_requested(&w);
        assert_eq!(w.bounds(), vec![CLOSE_FALLBACK]);
        w.fire_fallback(0);
        assert_eq!(w.counts(), (1, 1));
        // A destroyed window forgets its script too: a window that reuses the label starts blank.
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        w.gate.forget(MAIN);
        on_close_requested(&w);
        assert_eq!(w.bounds(), vec![CLOSE_FALLBACK]);
    }

    #[test]
    fn the_script_of_one_window_does_not_lengthen_another_s_bound() {
        let w = FakeWindow::default();
        let other = w.sibling(OTHER);
        w.gate.page_script_started(MAIN);
        on_close_requested(&other);
        assert_eq!(other.bounds(), vec![CLOSE_FALLBACK]);
    }

    #[test]
    fn asking_about_a_silent_page_cancels_a_waiting_termination() {
        // As when a page asks: the system is not kept waiting on a user who may be away.
        let gate = Arc::new(CloseGate::default());
        let w = FakeWindow::labelled(MAIN, gate.clone());
        gate.page_script_started(MAIN);
        let answers = Arc::new(Mutex::new(Vec::new()));
        let seen = answers.clone();
        let reply = terminate_requested(
            &gate,
            std::slice::from_ref(&w),
            true,
            Box::new(move |ok| seen.lock().unwrap().push(ok)),
        );
        assert!(matches!(reply, TerminateReply::Later(_)));
        w.fire_fallback(0);
        assert_eq!(*answers.lock().unwrap(), vec![false]);
        assert!(!gate.terminate_pending());
        assert_eq!(w.counts(), (1, 0));
    }

    #[test]
    fn the_unresponsive_bound_outlasts_the_termination_deadline() {
        // A log out waits at most TERMINATE_DEADLINE: it is cancelled before the question.
        assert!(UNRESPONSIVE_BOUND > TERMINATE_DEADLINE);
        assert!(UNRESPONSIVE_BOUND > CLOSE_FALLBACK);
        assert!(UNRESPONSIVE_BOUND <= Duration::from_secs(30));
    }

    #[test]
    fn unresponsive_lines_match_neither_the_fallback_nor_the_answer() {
        // The smoke tests tell a close by the fallback and a page's answer apart by these.
        let after = Duration::from_millis(12_340);
        for line in [
            unresponsive_notice(MAIN),
            unresponsive_answer_notice(MAIN, Choice::Close, after),
            unresponsive_answer_notice(MAIN, Choice::Wait, after),
            unresponsive_answer_notice(MAIN, Choice::NotShown, after),
        ] {
            assert!(!line.contains("closed by the fallback"), "{line}");
            assert!(!line.contains("answered its close request"), "{line}");
            assert!(!line.contains('\n'), "{line}");
        }
        assert_eq!(
            unresponsive_notice(MAIN),
            "tablemax: window \"main\" did not respond to its close request within 10s while its page script runs, its user is asked"
        );
        assert_eq!(
            unresponsive_answer_notice(MAIN, Choice::Close, after),
            "tablemax: window \"main\" closed by its user 12.34s after its close request, its page not responding"
        );
    }

    #[test]
    fn the_app_tells_the_gate_when_a_page_script_starts_and_goes() {
        let commands = include_str!("commands.rs");
        let ready = &commands[commands.find("pub async fn window_ready").unwrap()..];
        let ready = &ready[..ready.find("\n}\n").unwrap()];
        assert!(ready.contains("gate.page_script_started(window.label())"), "{ready}");
        let lib = include_str!("lib.rs");
        let started = &lib[lib.find("pub fn page_started").unwrap()..];
        let started = &started[..started.find("\n}\n").unwrap()];
        let gone = started.find("gate.page_script_gone(window.label())").expect(started);
        assert!(gone < started.find("let Some(manager)").unwrap(), "before any early return: {started}");
    }

    #[test]
    fn real_window_asks_natively_without_attaching_or_blocking() {
        let body = real_window_method("ask_unresponsive");
        assert!(body.contains("rfd::AsyncMessageDialog::new()"), "{body}");
        assert!(body.contains(".set_buttons(unresponsive_buttons(texts))"), "{body}");
        assert!(body.contains("self.run_on_main_thread("), "{body}");
        assert!(body.contains("unresponsive_choice(unresponsive_texts(), &result)"), "{body}");
        assert!(body.contains("answer(Choice::NotShown)"), "{body}");
        assert!(!body.contains("set_parent("), "{body}");
        assert!(!body.contains("blocking"), "{body}");
    }

    #[test]
    fn the_question_s_texts_come_from_the_file_the_frontend_shares() {
        let texts = unresponsive_texts();
        let file: serde_json::Value = serde_json::from_str(include_str!("../../src/lib/native-dialogs.json")).unwrap();
        let file = &file["unresponsiveWindow"];
        assert_eq!(texts.title, file["title"].as_str().unwrap());
        assert_eq!(texts.text, file["text"].as_str().unwrap());
        assert_eq!(texts.wait, file["wait"].as_str().unwrap());
        assert_eq!(texts.close, file["close"].as_str().unwrap());
        for t in [&texts.title, &texts.text, &texts.wait, &texts.close] {
            assert!(!t.trim().is_empty());
        }
        assert_ne!(texts.wait, texts.close, "the answer is told by its button's label");
        let strings = include_str!("../../src/lib/strings.ts");
        assert!(strings.contains("import nativeDialogs from \"./native-dialogs.json\";"));
    }

    #[test]
    fn wait_is_the_default_button_and_only_close_closes() {
        let texts = unresponsive_texts();
        // rfd makes the first button the default (Enter): it must be "wait".
        let rfd::MessageButtons::OkCancelCustom(first, second) = unresponsive_buttons(texts) else {
            panic!("two custom buttons");
        };
        assert_eq!((first, second), (texts.wait.clone(), texts.close.clone()));
        use rfd::MessageDialogResult as R;
        assert_eq!(unresponsive_choice(texts, &R::Custom(texts.close.clone())), Choice::Close);
        for waits in [
            R::Custom(texts.wait.clone()),
            // Escape, or the dialog closed otherwise (GTK's delete response, Windows' IDCANCEL).
            R::Cancel,
            R::Ok,
            R::Yes,
            R::No,
            R::Custom("something else".into()),
        ] {
            assert_eq!(unresponsive_choice(texts, &waits), Choice::Wait, "{waits:?}");
        }
    }

    #[test]
    fn a_question_that_cannot_show_keeps_the_window_and_says_so() {
        let w = FakeWindow::default();
        w.gate.page_script_started(MAIN);
        on_close_requested(&w);
        w.fire_fallback(0);
        w.answer_question_with(0, Choice::NotShown);
        assert_eq!(w.counts(), (1, 0), "kept open");
        assert_eq!(*w.choices.lock().unwrap(), vec![Choice::NotShown], "not reported as the user's choice");
        // A new close request asks again.
        on_close_requested(&w);
        assert_eq!(w.counts(), (2, 0));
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
