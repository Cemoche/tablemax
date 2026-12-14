//! The open windows: which ones, in opening order, and which one had the focus last.
//!
//! Fed by the window events in `lib.rs` (labels given by Tauri, never by a page). The state
//! sits behind a `std::sync::Mutex` that is never held across an `.await`: every method
//! locks, reads or writes, and returns.

use std::sync::Mutex;

/// Label of the first window, the one `setup` builds (tauri.conf.json).
pub const MAIN: &str = "main";

/// What is left once a window is destroyed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Destroyed {
    /// The windows still open.
    pub others_open: usize,
    /// Whether the app was quitting (always false until a quit path exists).
    pub quitting: bool,
}

#[derive(Debug, Default)]
struct State {
    /// The open windows, in opening order.
    open: Vec<String>,
    /// The open windows that had the focus, the one focused last at the end.
    focus: Vec<String>,
    /// How many labels `next_label` handed out.
    labels: u64,
    /// The app is quitting: nothing sets it yet.
    quitting: bool,
}

#[derive(Debug, Default)]
pub struct WindowRegistry(Mutex<State>);

impl WindowRegistry {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The window `label` was built.
    pub fn opened(&self, label: &str) {
        let mut s = self.state();
        if !s.open.iter().any(|l| l == label) {
            s.open.push(label.to_owned());
        }
    }

    /// The window `label` got the focus. Ignored for a window that is not open (an event
    /// that arrives after its `Destroyed`).
    pub fn focused(&self, label: &str) {
        let mut s = self.state();
        if !s.open.iter().any(|l| l == label) {
            return;
        }
        s.focus.retain(|l| l != label);
        s.focus.push(label.to_owned());
    }

    /// The window `label` was destroyed: it is no longer open nor focused.
    pub fn destroyed(&self, label: &str) -> Destroyed {
        let mut s = self.state();
        s.open.retain(|l| l != label);
        s.focus.retain(|l| l != label);
        Destroyed {
            others_open: s.open.len(),
            quitting: s.quitting,
        }
    }

    /// The open windows, in opening order.
    pub fn open_labels(&self) -> Vec<String> {
        self.state().open.clone()
    }

    /// The open window that had the focus last; when none of the open windows ever had it,
    /// the one opened last. `None` when no window is open.
    pub fn last_focused(&self) -> Option<String> {
        let s = self.state();
        s.focus.last().or(s.open.last()).cloned()
    }

    /// A label for a new window: `window-1`, `window-2`… Counted for the whole process and
    /// never handed out twice, so a closed window's label never names another window.
    pub fn next_label(&self) -> String {
        let mut s = self.state();
        s.labels += 1;
        format!("window-{}", s.labels)
    }
}

/// The open windows as Tauri windows, in opening order: those the registry lists and Tauri
/// still has. What a quit hands to the close gate (`lib.rs`, `terminate.rs`).
pub fn open_windows<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Vec<tauri::Window<R>> {
    use tauri::Manager;
    app.try_state::<WindowRegistry>()
        .map(|registry| registry.open_labels())
        .unwrap_or_default()
        .iter()
        .filter_map(|label| app.get_webview_window(label))
        .map(|window| window.as_ref().window())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_tracks_order_focus_and_destroy() {
        let r = WindowRegistry::default();
        assert!(r.open_labels().is_empty());
        assert_eq!(r.last_focused(), None);

        r.opened(MAIN);
        r.opened("window-1");
        r.opened("window-2");
        assert_eq!(r.open_labels(), ["main", "window-1", "window-2"]);
        // Nobody was focused yet: the window opened last stands in.
        assert_eq!(r.last_focused().as_deref(), Some("window-2"));

        r.focused(MAIN);
        r.focused("window-1");
        assert_eq!(r.last_focused().as_deref(), Some("window-1"));
        // Focus changes do not reorder the windows.
        assert_eq!(r.open_labels(), ["main", "window-1", "window-2"]);

        // Destroying the focused window hands the focus back to the one focused before it.
        assert_eq!(
            r.destroyed("window-1"),
            Destroyed {
                others_open: 2,
                quitting: false
            }
        );
        assert_eq!(r.open_labels(), ["main", "window-2"]);
        assert_eq!(r.last_focused().as_deref(), Some("main"));

        assert_eq!(r.destroyed(MAIN).others_open, 1);
        assert_eq!(r.last_focused().as_deref(), Some("window-2"));
        assert_eq!(r.destroyed("window-2").others_open, 0);
        assert!(r.open_labels().is_empty());
        assert_eq!(r.last_focused(), None);
    }

    #[test]
    fn refocusing_a_window_moves_it_last() {
        let r = WindowRegistry::default();
        r.opened(MAIN);
        r.opened("window-1");
        r.focused(MAIN);
        r.focused("window-1");
        r.focused(MAIN);
        r.focused(MAIN);
        assert_eq!(r.last_focused().as_deref(), Some("main"));
        r.destroyed(MAIN);
        assert_eq!(r.last_focused().as_deref(), Some("window-1"));
    }

    #[test]
    fn unknown_or_repeated_labels_change_nothing() {
        let r = WindowRegistry::default();
        r.opened(MAIN);
        r.opened(MAIN);
        assert_eq!(r.open_labels(), ["main"], "a window is listed once");
        // A window that is not open is never the focused one, and destroying it removes
        // nothing.
        r.focused("window-7");
        assert_eq!(r.last_focused().as_deref(), Some("main"));
        assert_eq!(r.destroyed("window-7").others_open, 1);
        assert_eq!(r.destroyed("").others_open, 1);
        assert_eq!(r.open_labels(), ["main"]);
        // A second `Destroyed` of the same window (or a late focus event) is harmless.
        assert_eq!(r.destroyed(MAIN).others_open, 0);
        assert_eq!(r.destroyed(MAIN).others_open, 0);
        r.focused(MAIN);
        assert_eq!(r.last_focused(), None);
    }

    #[test]
    fn next_label_is_unique() {
        let r = WindowRegistry::default();
        assert_eq!(r.next_label(), "window-1");
        assert_eq!(r.next_label(), "window-2");
        // Never reused, whatever opens or closes meanwhile.
        r.opened("window-2");
        r.destroyed("window-2");
        r.destroyed("window-1");
        assert_eq!(r.next_label(), "window-3");
        let labels: std::collections::HashSet<String> = (0..100).map(|_| r.next_label()).collect();
        assert_eq!(labels.len(), 100);
        assert!(!labels.contains(MAIN) && !labels.contains("window-3"));
    }

    #[test]
    fn main_is_the_window_of_tauri_conf() {
        // Read as Tauri reads it, so a window without a `label` gets Tauri's default.
        let conf: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows: Vec<tauri::utils::config::WindowConfig> =
            serde_json::from_value(conf["app"]["windows"].clone()).unwrap();
        let labels: Vec<&str> = windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, [MAIN]);
    }
}
