//! When a window shows (#804). Every window is built hidden (`commands::build_window`) and
//! shown when its page script reports in (`window_ready`, sent by `main.tsx` before React
//! mounts), so a frameless window, whose title bar and buttons the page draws, never sits
//! white and without a close button while its webview starts (3.5–7.5 s on the Windows CI
//! runners, #797). A page that has not reported in [`SHOW_FALLBACK`] after its window was
//! built gets its window shown anyway, WITH the system decorations when it was built
//! frameless, so the user can always close it; should the page report in later, the window
//! gets back the frame it was built with (the page draws its own title bar from its first
//! frame, `commands::window_frame_scripts`, and two title bars must not show).
//!
//! The decorations, per system (tao 0.37): on Windows they are the window's style bits,
//! changed at any time, and give the native caption with its close button; on Linux X11,
//! GTK's `set_decorated` hands the window back to the window manager's frame. On Linux
//! Wayland tao gives a window built undecorated an empty client-side title bar, which
//! `set_decorated(true)` keeps: that window gets a border but no button, and is closed from
//! the compositor (Alt+F4, the overview), as before. macOS windows are always decorated
//! (`commands::apply_title_bar`): there the fallback only shows the window.
//!
//! The decision is [`ShowGate`], a plain state machine tested on every system; the window side
//! is [`page_ready`] and [`show_fallback`]. Labels come from Tauri (the window that invoked
//! `window_ready`, the window a timer was armed for), never from a page: a page shows only its
//! own window. The state sits behind a `std::sync::Mutex` that is never held across an
//! `.await`.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// How long a window stays hidden at most, waiting for its page script. The page script
/// started 3.6 s (windows-2025) and 7.5 s (windows-2022, WebView2 131) after the app on the CI
/// runners (#797); well under a second on Linux and macOS.
pub const SHOW_FALLBACK: Duration = Duration::from_secs(10);

/// Where a window's showing stands. A label without an entry was not built hidden (or is
/// gone): nothing is done for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Built hidden, waiting for its page; `frameless`: built without decorations.
    Hidden { frameless: bool },
    /// Shown by the fallback; `decorated`: the fallback gave it the system decorations.
    ShownByFallback { decorated: bool },
    /// Shown, with the frame it was built with.
    Shown,
}

/// What a page that reported in does to its window ([`ShowGate::ready`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnReady {
    /// Show the window: its first page reported in before the fallback.
    Show,
    /// The fallback showed it with the system decorations: take them off again (the page
    /// draws its own title bar).
    RestoreFrameless,
    /// Already shown with its own frame (a later page load, a second call), or not a window
    /// built hidden.
    Nothing,
}

/// What the fallback does to its window ([`ShowGate::fallback`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnFallback {
    /// Show the window; `decorate`: give it the system decorations first (it was built
    /// frameless), so that it can be closed without its page.
    Show { decorate: bool },
    /// Its page reported in first, or the window is gone.
    Nothing,
}

#[derive(Debug, Default)]
pub struct ShowGate(Mutex<HashMap<String, Phase>>);

impl ShowGate {
    fn phases(&self) -> std::sync::MutexGuard<'_, HashMap<String, Phase>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window `label` is being built hidden; `frameless`: without decorations.
    pub fn created(&self, label: &str, frameless: bool) {
        self.phases().insert(label.to_owned(), Phase::Hidden { frameless });
    }

    /// The page of `label` reported in (`window_ready`, once per page load).
    pub fn ready(&self, label: &str) -> OnReady {
        let mut phases = self.phases();
        let Some(phase) = phases.get_mut(label) else {
            return OnReady::Nothing;
        };
        let action = match *phase {
            Phase::Hidden { .. } => OnReady::Show,
            Phase::ShownByFallback { decorated: true } => OnReady::RestoreFrameless,
            Phase::ShownByFallback { decorated: false } | Phase::Shown => OnReady::Nothing,
        };
        *phase = Phase::Shown;
        action
    }

    /// [`SHOW_FALLBACK`] elapsed since `label` was built.
    pub fn fallback(&self, label: &str) -> OnFallback {
        let mut phases = self.phases();
        match phases.get(label).copied() {
            Some(Phase::Hidden { frameless }) => {
                phases.insert(label.to_owned(), Phase::ShownByFallback { decorated: frameless });
                OnFallback::Show { decorate: frameless }
            }
            _ => OnFallback::Nothing,
        }
    }

    /// The window `label` was destroyed (or could not be built): a late page or timer for it
    /// does nothing.
    pub fn forget(&self, label: &str) {
        self.phases().remove(label);
    }
}

/// The stderr line written when the fallback showed `label` before its page reported in. The
/// smoke tests print it.
pub fn fallback_notice(label: &str, decorated: bool) -> String {
    format!(
        "tablemax: page script of window {label:?} not started within {}s, window shown by the fallback{}",
        SHOW_FALLBACK.as_secs(),
        if decorated { " with the system title bar" } else { "" }
    )
}

/// The page of `window` reported in (`commands::window_ready`): shows it, or gives it back its
/// frame after the fallback. Best effort: a window that cannot be shown has nobody to tell.
pub fn page_ready<R: tauri::Runtime>(window: &tauri::Window<R>) {
    use tauri::Manager;
    let Some(gate) = window.try_state::<ShowGate>() else {
        return;
    };
    match gate.ready(window.label()) {
        OnReady::Show => {
            let _ = window.show();
        }
        OnReady::RestoreFrameless => {
            let _ = window.set_decorations(false);
        }
        OnReady::Nothing => {}
    }
}

/// Arms the fallback of the window `label`, just built hidden: after [`SHOW_FALLBACK`] it is
/// shown, decorated if it was built frameless, unless its page reported in first.
pub fn arm_fallback<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    let (app, label) = (app.clone(), label.to_owned());
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SHOW_FALLBACK).await;
        show_fallback(&app, &label);
    });
}

/// The fallback of `label` fired ([`arm_fallback`]).
pub fn show_fallback<R: tauri::Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    use tauri::Manager;
    let Some(gate) = app.try_state::<ShowGate>() else {
        return;
    };
    let OnFallback::Show { decorate } = gate.fallback(label) else {
        return;
    };
    let Some(window) = app.get_webview_window(label) else {
        return;
    };
    // Decorations first, so the window never shows without a way to close it.
    if decorate {
        let _ = window.set_decorations(true);
    }
    let _ = window.show();
    crate::close_gate::notice(&fallback_notice(label, decorate));
}

#[cfg(test)]
mod tests {
    use super::*;

    const OTHER: &str = "window-1";

    #[test]
    fn ready_before_the_fallback_shows_once() {
        let gate = ShowGate::default();
        gate.created("main", true);
        assert_eq!(gate.ready("main"), OnReady::Show);
        // The fallback then finds a window already shown.
        assert_eq!(gate.fallback("main"), OnFallback::Nothing);
        // A later page load (a reload) changes nothing.
        assert_eq!(gate.ready("main"), OnReady::Nothing);
        assert_eq!(gate.fallback("main"), OnFallback::Nothing);
    }

    #[test]
    fn ready_called_twice_shows_once() {
        let gate = ShowGate::default();
        gate.created("main", true);
        assert_eq!(gate.ready("main"), OnReady::Show);
        assert_eq!(gate.ready("main"), OnReady::Nothing);
    }

    #[test]
    fn fallback_shows_a_frameless_window_decorated_and_ready_takes_it_back() {
        let gate = ShowGate::default();
        gate.created("main", true);
        assert_eq!(gate.fallback("main"), OnFallback::Show { decorate: true });
        // A second timer (never armed twice, but harmless) does nothing.
        assert_eq!(gate.fallback("main"), OnFallback::Nothing);
        // The page reports in late: one title bar again, the page's.
        assert_eq!(gate.ready("main"), OnReady::RestoreFrameless);
        assert_eq!(gate.ready("main"), OnReady::Nothing);
        assert_eq!(gate.fallback("main"), OnFallback::Nothing);
    }

    #[test]
    fn fallback_leaves_a_decorated_window_as_it_is() {
        // macOS, or "Use system title bar": the window has its system frame already.
        let gate = ShowGate::default();
        gate.created("main", false);
        assert_eq!(gate.fallback("main"), OnFallback::Show { decorate: false });
        assert_eq!(gate.ready("main"), OnReady::Nothing);
    }

    #[test]
    fn a_page_shows_its_own_window_only() {
        let gate = ShowGate::default();
        gate.created("main", true);
        gate.created(OTHER, true);
        assert_eq!(gate.ready(OTHER), OnReady::Show);
        // `main` is still hidden: its own page, or its own fallback, shows it.
        assert_eq!(gate.fallback("main"), OnFallback::Show { decorate: true });
        assert_eq!(gate.fallback(OTHER), OnFallback::Nothing);
        assert_eq!(gate.ready("main"), OnReady::RestoreFrameless);
    }

    #[test]
    fn unknown_and_forgotten_windows_get_nothing() {
        let gate = ShowGate::default();
        assert_eq!(gate.ready("main"), OnReady::Nothing);
        assert_eq!(gate.fallback("main"), OnFallback::Nothing);
        gate.created(OTHER, true);
        gate.forget(OTHER);
        // A timer that fires after the window was destroyed.
        assert_eq!(gate.fallback(OTHER), OnFallback::Nothing);
        assert_eq!(gate.ready(OTHER), OnReady::Nothing);
    }

    #[test]
    fn fallback_is_ten_seconds_and_its_line_says_so() {
        assert_eq!(SHOW_FALLBACK, Duration::from_secs(10));
        assert_eq!(
            fallback_notice("main", true),
            "tablemax: page script of window \"main\" not started within 10s, window shown by the fallback with the system title bar"
        );
        assert_eq!(
            fallback_notice("main", false),
            "tablemax: page script of window \"main\" not started within 10s, window shown by the fallback"
        );
    }

    /// The wiring: every window is built hidden through `build_window`, with its fallback
    /// armed; `window_ready` shows its caller first, before it closes anything; a destroyed
    /// window is forgotten; the gate is managed before the main window is built.
    #[test]
    fn windows_are_built_hidden_and_shown_on_ready() {
        let commands = include_str!("commands.rs");
        let build = &commands[commands.find("pub fn build_window").unwrap()..];
        let build = &build[..build.find("\n}\n").unwrap()];
        for needle in [
            "config.visible = false;",
            "gate.created(&config.label, window_frame(&config, cfg!(target_os = \"macos\")) == WindowFrame::Frameless)",
            "crate::window_show::arm_fallback(manager.app_handle(), &config.label);",
            "gate.forget(&config.label);",
        ] {
            assert!(build.contains(needle), "{needle}:\n{build}");
        }
        let ready = &commands[commands.find("pub async fn window_ready").unwrap()..];
        let ready = &ready[..ready.find("\n}\n").unwrap()];
        let show = ready.find("crate::window_show::page_ready(&window);").expect(ready);
        assert!(show < ready.find("state.close_owned_by").unwrap(), "{ready}");

        let lib = include_str!("lib.rs");
        let setup = &lib[lib.find(".setup(").unwrap()..lib.find("pub fn on_window_event").unwrap()];
        let managed = setup.find("app.manage(window_show::ShowGate::default());").expect(setup);
        assert!(managed < setup.find("commands::build_window(").unwrap(), "{setup}");
        let events = &lib[lib.find("pub fn on_window_event").unwrap()..lib.find("pub fn on_page_load").unwrap()];
        assert!(events.contains("window.try_state::<window_show::ShowGate>()"), "{events}");
        assert!(events.contains("gate.forget(window.label());"), "{events}");
    }
}
