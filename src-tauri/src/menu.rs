//! The macOS application menu: TableMax (About, Check for Updates…, Settings…, Services,
//! Hide, Hide Others, Show All, Quit), Edit (Undo, Redo, Cut, Copy, Paste, Select All) and Window (Minimize,
//! Zoom). Without the Edit menu ⌘C / ⌘V do nothing in a text field of a WKWebView. There is
//! no Close Window item: ⌘W stays the page's "Close tab" (with Tauri's default menu it
//! closes the window whenever the page does not take the key).
//!
//! The menu is data first ([`macos_menu_spec`], tested on every system), with its labels
//! in `src/lib/macos-menu.json`, which the frontend reads too. [`install`] registers it on
//! macOS only: on Linux and Windows the app has no menu and no menu event handler.
//!
//! Two kinds of items are ours:
//! - an action of the page ("Settings…", "Check for Updates…"): the event
//!   [`MENU_ACTION_EVENT`] carries the id of a keymap action, or of a command of the page that
//!   has no key ([`PAGE_COMMAND_IDS`]), and only that, to the focused window. These items have no key in the
//!   menu: the keymap stays the only source of the app's shortcuts (the user can change
//!   them), and a key shown here would not follow.
//! - Quit: an item of ours, not the native one. The native Quit is `terminate:`, which ends
//!   the process without `RunEvent::ExitRequested` (tao 0.37 has no
//!   `applicationShouldTerminate`): the session would not be saved and pending changes not
//!   asked about. Ours calls `AppHandle::exit`, which `lib.rs` takes through `close_gate`
//!   like a window close.
//!
//! The other items are the system's (`PredefinedMenuItem`), with the keys macOS gives them.

use serde::{Deserialize, Serialize};
use tauri::menu::{
    AboutMetadata, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu, WINDOW_SUBMENU_ID,
};
use tauri::{AppHandle, Emitter, EventTarget, Manager, Runtime};

use crate::windows::WindowRegistry;

/// Labels, action ids and keys of the menu, shared with the frontend.
const FIXTURE: &str = include_str!("../../src/lib/macos-menu.json");

/// Event sent to the focused window when an item that is an action of the page is chosen
/// (payload: [`MenuAction`]).
pub const MENU_ACTION_EVENT: &str = "menu-action";

/// Id of the Quit item. Never sent to a page: [`dispatch`] asks the app to exit.
pub const QUIT_ID: &str = "app.quit";

/// Quit's key, in the keymap's grammar (`Mod` is ⌘ on macOS).
pub const QUIT_ACCELERATOR: &str = "Mod+Q";

/// Commands of the page that have no key, so are not keymap actions: "Check for Updates…"
/// (the palette's `updates.check`).
pub const PAGE_COMMAND_IDS: &[&str] = &["updates.check"];

/// The actions of the page the menu can ask for: keymap action ids (`settings.rs`,
/// `KEYMAP_ACTION_IDS`) or [`PAGE_COMMAND_IDS`], the values of `actions` in the shared file.
pub const MENU_ACTION_IDS: &[&str] = &["updates.check", "settings.open"];

/// Payload of [`MENU_ACTION_EVENT`]: the id of the action, and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuAction {
    pub id: &'static str,
}

/// The labels of the menu (`labels` in the shared file).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MenuLabels {
    pub app: String,
    pub about: String,
    pub check_for_updates: String,
    pub settings: String,
    pub services: String,
    pub hide: String,
    pub hide_others: String,
    pub show_all: String,
    pub quit: String,
    pub edit: String,
    pub undo: String,
    pub redo: String,
    pub cut: String,
    pub copy: String,
    pub paste: String,
    pub select_all: String,
    pub window: String,
    pub minimize: String,
    pub zoom: String,
}

/// The part of the shared file the app reads (the tests read all of it).
#[derive(Debug, Deserialize)]
struct Labels {
    labels: MenuLabels,
}

impl MenuLabels {
    /// The labels of the shared file (compiled in; the tests read the same text).
    pub fn load() -> serde_json::Result<Self> {
        serde_json::from_str::<Labels>(FIXTURE).map(|file| file.labels)
    }

    /// The label of a system item.
    pub fn of(&self, item: Predefined) -> &str {
        match item {
            Predefined::About => &self.about,
            Predefined::Services => &self.services,
            Predefined::Hide => &self.hide,
            Predefined::HideOthers => &self.hide_others,
            Predefined::ShowAll => &self.show_all,
            Predefined::Undo => &self.undo,
            Predefined::Redo => &self.redo,
            Predefined::Cut => &self.cut,
            Predefined::Copy => &self.copy,
            Predefined::Paste => &self.paste,
            Predefined::SelectAll => &self.select_all,
            Predefined::Minimize => &self.minimize,
            Predefined::Zoom => &self.zoom,
        }
    }
}

/// The system items the menu uses. Neither the native Quit (it would skip the close
/// handshake) nor Close Window (it would take ⌘W) is one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Predefined {
    About,
    Services,
    Hide,
    HideOthers,
    ShowAll,
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
    Minimize,
    Zoom,
}

impl Predefined {
    /// The key macOS gives the item (fixed by the system item, muda 0.20
    /// `PredefinedMenuItemType::accelerator`), in the keymap's grammar. Listed so the
    /// frontend can check that no default shortcut of the app is one of them.
    pub fn accelerator(self) -> Option<&'static str> {
        match self {
            Predefined::Hide => Some("Mod+H"),
            Predefined::HideOthers => Some("Mod+Alt+H"),
            Predefined::Undo => Some("Mod+Z"),
            Predefined::Redo => Some("Mod+Shift+Z"),
            Predefined::Cut => Some("Mod+X"),
            Predefined::Copy => Some("Mod+C"),
            Predefined::Paste => Some("Mod+V"),
            Predefined::SelectAll => Some("Mod+A"),
            Predefined::Minimize => Some("Mod+M"),
            Predefined::About | Predefined::Services | Predefined::ShowAll | Predefined::Zoom => None,
        }
    }
}

/// One item of a submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuItemSpec {
    /// A system item, with its system key if it has one.
    Predefined(Predefined),
    /// An action of the page (`id`: a keymap action id). No key in the menu.
    Custom { id: &'static str, label: String },
    /// Quit, as an item of ours ([`QUIT_ID`], [`QUIT_ACCELERATOR`]): it goes through the
    /// close handshake.
    Quit { label: String },
    Separator,
}

impl MenuItemSpec {
    /// The key the item takes in the menu, in the keymap's grammar.
    pub fn accelerator(&self) -> Option<&'static str> {
        match self {
            MenuItemSpec::Predefined(item) => item.accelerator(),
            MenuItemSpec::Quit { .. } => Some(QUIT_ACCELERATOR),
            MenuItemSpec::Custom { .. } | MenuItemSpec::Separator => None,
        }
    }
}

/// Which submenu of the menu bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmenuKind {
    /// The application's own menu, the first one (macOS titles it with the app's name).
    App,
    Edit,
    /// The Window menu: macOS lists the open windows in it.
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmenuSpec {
    pub kind: SubmenuKind,
    pub label: String,
    pub items: Vec<MenuItemSpec>,
}

/// The whole menu bar, in order.
pub fn macos_menu_spec(labels: &MenuLabels) -> Vec<SubmenuSpec> {
    use MenuItemSpec::{Custom, Quit, Separator};
    let system = MenuItemSpec::Predefined;
    vec![
        SubmenuSpec {
            kind: SubmenuKind::App,
            label: labels.app.clone(),
            items: vec![
                system(Predefined::About),
                Custom {
                    id: "updates.check",
                    label: labels.check_for_updates.clone(),
                },
                Separator,
                Custom {
                    id: "settings.open",
                    label: labels.settings.clone(),
                },
                Separator,
                system(Predefined::Services),
                Separator,
                system(Predefined::Hide),
                system(Predefined::HideOthers),
                system(Predefined::ShowAll),
                Separator,
                Quit {
                    label: labels.quit.clone(),
                },
            ],
        },
        SubmenuSpec {
            kind: SubmenuKind::Edit,
            label: labels.edit.clone(),
            items: vec![
                system(Predefined::Undo),
                system(Predefined::Redo),
                Separator,
                system(Predefined::Cut),
                system(Predefined::Copy),
                system(Predefined::Paste),
                system(Predefined::SelectAll),
            ],
        },
        SubmenuSpec {
            kind: SubmenuKind::Window,
            label: labels.window.clone(),
            items: vec![system(Predefined::Minimize), system(Predefined::Zoom)],
        },
    ]
}

/// A key of the keymap's grammar as a native accelerator: `Mod` is ⌘ on macOS.
fn native_accelerator(spec: &str) -> String {
    spec.split('+')
        .map(|part| if part == "Mod" { "CmdOrCtrl" } else { part })
        .collect::<Vec<_>>()
        .join("+")
}

fn predefined_item<R: Runtime>(
    app: &AppHandle<R>,
    item: Predefined,
    label: &str,
) -> tauri::Result<PredefinedMenuItem<R>> {
    let text = Some(label);
    match item {
        Predefined::About => {
            let about = AboutMetadata {
                name: Some(app.package_info().name.clone()),
                version: Some(app.package_info().version.to_string()),
                copyright: app.config().bundle.copyright.clone(),
                ..Default::default()
            };
            PredefinedMenuItem::about(app, text, Some(about))
        }
        Predefined::Services => PredefinedMenuItem::services(app, text),
        Predefined::Hide => PredefinedMenuItem::hide(app, text),
        Predefined::HideOthers => PredefinedMenuItem::hide_others(app, text),
        Predefined::ShowAll => PredefinedMenuItem::show_all(app, text),
        Predefined::Undo => PredefinedMenuItem::undo(app, text),
        Predefined::Redo => PredefinedMenuItem::redo(app, text),
        Predefined::Cut => PredefinedMenuItem::cut(app, text),
        Predefined::Copy => PredefinedMenuItem::copy(app, text),
        Predefined::Paste => PredefinedMenuItem::paste(app, text),
        Predefined::SelectAll => PredefinedMenuItem::select_all(app, text),
        Predefined::Minimize => PredefinedMenuItem::minimize(app, text),
        // The system's Zoom (`performZoom:`); Tauri names it after what it does elsewhere.
        Predefined::Zoom => PredefinedMenuItem::maximize(app, text),
    }
}

/// Builds the native menu of [`macos_menu_spec`]. Written for any system and any runtime so
/// the Linux build checks it and a Linux test runs it on Tauri's mock runtime; only macOS
/// registers it ([`install`]).
pub fn build<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    let labels = MenuLabels::load()?;
    let menu = Menu::new(app)?;
    for spec in macos_menu_spec(&labels) {
        let submenu = match spec.kind {
            // Under this id Tauri hands the submenu to macOS as the app's Window menu.
            SubmenuKind::Window => Submenu::with_id(app, WINDOW_SUBMENU_ID, &spec.label, true)?,
            SubmenuKind::App | SubmenuKind::Edit => Submenu::new(app, &spec.label, true)?,
        };
        for item in &spec.items {
            match item {
                MenuItemSpec::Predefined(kind) => {
                    submenu.append(&predefined_item(app, *kind, labels.of(*kind))?)?;
                }
                MenuItemSpec::Custom { id, label } => {
                    submenu.append(&MenuItem::with_id(app, *id, label, true, None::<&str>)?)?;
                }
                MenuItemSpec::Quit { label } => {
                    let key = native_accelerator(QUIT_ACCELERATOR);
                    submenu.append(&MenuItem::with_id(app, QUIT_ID, label, true, Some(key))?)?;
                }
                MenuItemSpec::Separator => {
                    submenu.append(&PredefinedMenuItem::separator(app)?)?;
                }
            }
        }
        menu.append(&submenu)?;
    }
    Ok(menu)
}

/// What choosing the menu item `item_id` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuRoute {
    /// Quit: ask the app to exit, through the close handshake.
    Quit,
    /// An action of the page: its id goes to the focused window.
    Action(&'static str),
    /// A system item (macOS acts on it itself) or an id that is not ours: nothing.
    Ignore,
}

/// Only the ids this module gave its own items lead anywhere; the id sent to a page is one
/// of [`MENU_ACTION_IDS`], never the text that came with the event.
pub fn route(item_id: &str) -> MenuRoute {
    if item_id == QUIT_ID {
        return MenuRoute::Quit;
    }
    match MENU_ACTION_IDS.iter().find(|known| **known == item_id) {
        Some(id) => MenuRoute::Action(id),
        None => MenuRoute::Ignore,
    }
}

/// Acts on the menu item `item_id`.
///
/// Quit is `AppHandle::exit`: `lib.rs` holds that request back until every open window went
/// through its close gate (its page told that the app quits; session flushed, pending
/// changes asked about, 2 s fallback). The process is never ended from here.
///
/// An action goes to the window that had the focus last, and to no other: with no window
/// open it is dropped.
pub fn dispatch<R: Runtime>(app: &AppHandle<R>, item_id: &str) {
    match route(item_id) {
        MenuRoute::Quit => app.exit(0),
        MenuRoute::Action(id) => {
            let focused = app
                .try_state::<WindowRegistry>()
                .and_then(|windows| windows.last_focused());
            if let Some(label) = focused {
                let _ = app.emit_to(
                    EventTarget::webview_window(label),
                    MENU_ACTION_EVENT,
                    MenuAction { id },
                );
            }
        }
        MenuRoute::Ignore => {}
    }
}

/// The handler of the app's menu events.
pub fn on_menu_event<R: Runtime>(app: &AppHandle<R>, event: MenuEvent) {
    dispatch(app, event.id().as_ref());
}

/// The menu of [`build`]; when it cannot be built, an empty one and a line on stderr. The
/// app then starts without its menu (no ⌘Q, no Edit keys in text fields; the window's close
/// button still goes through the close handshake) instead of not starting at all. Never
/// Tauri's default menu: its Quit ends the process without the handshake.
fn build_or_empty<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<Menu<R>> {
    or_empty(app, build(app))
}

fn or_empty<R: Runtime>(app: &AppHandle<R>, built: tauri::Result<Menu<R>>) -> tauri::Result<Menu<R>> {
    built.or_else(|error| {
        use std::io::Write;
        // A write whose error is dropped: `eprintln!` panics when stderr is a closed pipe.
        let _ = writeln!(
            std::io::stderr(),
            "tablemax: could not build the application menu, starting without it: {error}"
        );
        Menu::new(app)
    })
}

/// Whether this build has the application menu: macOS only.
pub const REGISTERED: bool = cfg!(target_os = "macos");

/// Registers the menu and its event handler on macOS (in place of Tauri's default menu,
/// whose Close Window takes ⌘W and whose Quit skips the close handshake). On Linux and
/// Windows the builder comes back untouched: no menu, no handler.
pub fn install<R: Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    if REGISTERED {
        builder.menu(build_or_empty).on_menu_event(on_menu_event)
    } else {
        builder
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::settings::KEYMAP_ACTION_IDS;

    /// The whole shared file: nothing in it that Rust does not know.
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        labels: MenuLabels,
        /// Item (a key of `labels`) → the keymap action it asks the page for.
        actions: std::collections::BTreeMap<String, String>,
        /// Every key the menu takes, in the keymap's grammar.
        accelerators: Vec<String>,
    }

    fn fixture() -> Fixture {
        serde_json::from_str(FIXTURE).expect("src/lib/macos-menu.json")
    }

    fn spec() -> Vec<SubmenuSpec> {
        macos_menu_spec(&MenuLabels::load().unwrap())
    }

    fn items() -> Vec<MenuItemSpec> {
        spec().into_iter().flat_map(|submenu| submenu.items).collect()
    }

    fn predefined_of(kind: SubmenuKind) -> Vec<Predefined> {
        spec()
            .into_iter()
            .find(|submenu| submenu.kind == kind)
            .unwrap()
            .items
            .into_iter()
            .filter_map(|item| match item {
                MenuItemSpec::Predefined(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// This file without its tests.
    fn shipped_source() -> &'static str {
        let source = include_str!("menu.rs");
        &source[..source.find("#[cfg(test)]\nmod tests").unwrap()]
    }

    #[test]
    fn menu_spec_has_no_close_window_accelerator() {
        // ⌘W is the page's Close tab: nothing in the menu takes it, and no item closes the
        // window (the type has no such system item, and the builder never asks for one).
        let taken: Vec<_> = items().iter().filter_map(MenuItemSpec::accelerator).collect();
        assert!(!taken.contains(&"Mod+W"), "{taken:?}");
        assert!(!fixture().accelerators.iter().any(|a| a == "Mod+W"));
        let labels = MenuLabels::load().unwrap();
        for submenu in spec() {
            for item in &submenu.items {
                let label = match item {
                    MenuItemSpec::Predefined(p) => labels.of(*p),
                    MenuItemSpec::Custom { label, .. } | MenuItemSpec::Quit { label } => label.as_str(),
                    MenuItemSpec::Separator => "",
                };
                assert!(!label.to_lowercase().contains("close"), "{label}");
            }
        }
        assert!(!shipped_source().contains("close_window"));
    }

    #[test]
    fn menu_spec_edit_items_present() {
        // Without these, ⌘Z / ⌘X / ⌘C / ⌘V / ⌘A do nothing in a text field of a WKWebView.
        use Predefined::*;
        assert_eq!(
            predefined_of(SubmenuKind::Edit),
            [Undo, Redo, Cut, Copy, Paste, SelectAll]
        );
        for item in predefined_of(SubmenuKind::Edit) {
            assert!(item.accelerator().is_some(), "{item:?}");
        }
        // They are the system's items (the responder chain acts on them), not ours.
        let edit = spec().into_iter().find(|s| s.kind == SubmenuKind::Edit).unwrap();
        assert!(
            edit.items
                .iter()
                .all(|item| matches!(item, MenuItemSpec::Predefined(_) | MenuItemSpec::Separator))
        );
    }

    #[test]
    fn menu_spec_matches_fixture() {
        // The keys the menu takes are the list the frontend checks its defaults against.
        let taken: Vec<_> = items().iter().filter_map(MenuItemSpec::accelerator).collect();
        let unique: BTreeSet<_> = taken.iter().copied().collect();
        assert_eq!(unique.len(), taken.len(), "a key twice: {taken:?}");
        let listed = fixture().accelerators;
        assert_eq!(
            unique,
            listed.iter().map(String::as_str).collect::<BTreeSet<_>>()
        );
        assert_eq!(listed.len(), unique.len());
        for key in &listed {
            assert!(crate::settings::is_valid_shortcut(key), "{key}");
        }
        // The actions of the page are the fixture's, in order, each on the item it names.
        let customs: Vec<_> = items()
            .into_iter()
            .filter_map(|item| match item {
                MenuItemSpec::Custom { id, label } => Some((id, label)),
                _ => None,
            })
            .collect();
        let ids: Vec<_> = customs.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, MENU_ACTION_IDS);
        let fixture_ids: Vec<_> = fixture().actions.values().cloned().collect();
        assert_eq!(fixture_ids, MENU_ACTION_IDS);
        let labels = serde_json::from_str::<serde_json::Value>(FIXTURE).unwrap()["labels"].clone();
        for (item, id) in &fixture().actions {
            let label = labels[item].as_str().unwrap_or_else(|| panic!("no label {item}"));
            assert!(
                customs.iter().any(|(custom, text)| *custom == id.as_str() && text == label),
                "{item} → {id}"
            );
        }
    }

    #[test]
    fn menu_actions_are_keymap_actions_without_a_key() {
        for id in MENU_ACTION_IDS {
            // A keymap action, or a command of the page that has no key at all.
            assert!(
                KEYMAP_ACTION_IDS.contains(id) != PAGE_COMMAND_IDS.contains(id),
                "{id} is neither a keymap action nor a page command (or both)"
            );
            assert_ne!(*id, QUIT_ID);
        }
        for id in PAGE_COMMAND_IDS {
            assert!(MENU_ACTION_IDS.contains(id), "{id}");
        }
        assert!(!KEYMAP_ACTION_IDS.contains(&QUIT_ID), "Quit is not an action of the page");
        // The keymap is the only source of the app's shortcuts: an item of ours shows none.
        for item in items() {
            if let MenuItemSpec::Custom { .. } = item {
                assert_eq!(item.accelerator(), None);
            }
        }
        assert!(shipped_source().contains("MenuItem::with_id(app, *id, label, true, None::<&str>)"));
    }

    #[test]
    fn menu_spec_is_the_three_menus_in_order() {
        use Predefined::*;
        let spec = spec();
        let kinds: Vec<_> = spec.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [SubmenuKind::App, SubmenuKind::Edit, SubmenuKind::Window]);
        let labels: Vec<_> = spec.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["TableMax", "Edit", "Window"]);
        assert_eq!(
            predefined_of(SubmenuKind::App),
            [About, Services, Hide, HideOthers, ShowAll]
        );
        assert_eq!(predefined_of(SubmenuKind::Window), [Minimize, Zoom]);
        // No submenu starts or ends with a separator, and none has two in a row.
        for submenu in &spec {
            let seps: Vec<bool> = submenu
                .items
                .iter()
                .map(|item| *item == MenuItemSpec::Separator)
                .collect();
            assert!(!seps[0] && !seps[seps.len() - 1], "{:?}", submenu.kind);
            assert!(!seps.windows(2).any(|pair| pair[0] && pair[1]), "{:?}", submenu.kind);
        }
        // Settings… sits in the application menu, after About and Check for Updates….
        let app = &spec[0].items;
        assert_eq!(app[0], MenuItemSpec::Predefined(About));
        assert_eq!(
            app[3],
            MenuItemSpec::Custom {
                id: "settings.open",
                label: "Settings…".into()
            }
        );
    }

    #[test]
    fn menu_spec_has_check_for_updates_without_accelerator() {
        // "Check for Updates…" right after About, as macOS apps do: a command of the page
        // (`updates.check`, the palette's), with no key, and not a keymap action.
        let app = &spec()[0].items;
        let item = MenuItemSpec::Custom {
            id: "updates.check",
            label: "Check for Updates…".into(),
        };
        assert_eq!(app[1], item);
        assert_eq!(item.accelerator(), None);
        assert!(PAGE_COMMAND_IDS.contains(&"updates.check"));
        assert!(!KEYMAP_ACTION_IDS.contains(&"updates.check"));
        assert_eq!(route("updates.check"), MenuRoute::Action("updates.check"));
        assert_eq!(fixture().actions.get("checkForUpdates").map(String::as_str), Some("updates.check"));
    }

    #[test]
    fn quit_is_our_item_and_the_last_of_the_app_menu() {
        // One Quit, ours, on ⌘Q: the native one ends the process without the close gate.
        let quits: Vec<_> = items()
            .into_iter()
            .filter(|item| matches!(item, MenuItemSpec::Quit { .. }))
            .collect();
        assert_eq!(
            quits,
            [MenuItemSpec::Quit {
                label: "Quit TableMax".into()
            }]
        );
        assert_eq!(spec()[0].items.last(), Some(&quits[0]));
        assert_eq!(quits[0].accelerator(), Some("Mod+Q"));
        assert_eq!(native_accelerator(QUIT_ACCELERATOR), "CmdOrCtrl+Q");
        assert_eq!(native_accelerator("Mod+Alt+H"), "CmdOrCtrl+Alt+H");
        let source = shipped_source();
        assert!(!source.contains("PredefinedMenuItem::quit"));
        assert!(source.contains("MenuItem::with_id(app, QUIT_ID, label, true, Some(key))"));
    }

    #[test]
    fn quit_asks_the_app_to_exit_and_never_ends_the_process() {
        // `AppHandle::exit` is a request (`RunEvent::ExitRequested`, held by the close
        // gate in lib.rs); nothing here exits, restarts or closes a window by itself.
        let source = shipped_source();
        assert_eq!(source.matches("MenuRoute::Quit => app.exit(0),").count(), 1);
        assert_eq!(source.matches(".exit(").count(), 1);
        for forbidden in ["process::exit", "process::abort", ".restart(", ".destroy(", ".close("] {
            assert!(!source.contains(forbidden), "{forbidden}");
        }
        let lib = include_str!("lib.rs");
        assert_eq!(lib.matches("close_gate::exit_requested(").count(), 1);
        assert_eq!(lib.matches("api.prevent_exit()").count(), 1);
        assert!(!lib.contains("process::exit"));
    }

    #[test]
    fn every_key_of_the_menu_parses_as_a_native_accelerator() {
        // Tauri drops an accelerator it cannot parse without a word (`parse().ok()` in
        // `MenuItem::with_id`): Quit would be left without ⌘Q. The parser is muda's, the
        // crate Tauri builds its menus with: one version of it in the lock file.
        use muda::accelerator::Accelerator;
        let lock = include_str!("../Cargo.lock");
        assert_eq!(lock.matches("\nname = \"muda\"\n").count(), 1);
        let mut keys = fixture().accelerators;
        keys.push(QUIT_ACCELERATOR.to_owned());
        for key in &keys {
            let native = native_accelerator(key);
            assert!(!native.contains("Mod"), "{native}");
            assert!(native.parse::<Accelerator>().is_ok(), "{key} → {native} does not parse");
        }
        assert!(native_accelerator(QUIT_ACCELERATOR).parse::<Accelerator>().is_ok());
        // The parser does refuse what it does not know: the check above is not empty.
        assert!("Mod+Q".parse::<Accelerator>().is_err());
        assert!("CmdOrCtrl+NoSuchKey".parse::<Accelerator>().is_err());
    }

    #[test]
    fn route_knows_only_our_items() {
        assert_eq!(route(QUIT_ID), MenuRoute::Quit);
        assert_eq!(route("settings.open"), MenuRoute::Action("settings.open"));
        for id in MENU_ACTION_IDS {
            assert_eq!(route(id), MenuRoute::Action(id));
        }
        // System items carry ids of their own; a keymap action the menu does not have, a
        // near miss or junk leads nowhere.
        let long = "settings.open".repeat(1000);
        for id in [
            "",
            " ",
            "tab.close",
            "window.close",
            "quit",
            "app.quit ",
            "APP.QUIT",
            "settings.open ",
            " settings.open",
            "Settings.Open",
            "settings.open\0",
            "settings.open\n",
            "*",
            "__tauri_window_menu__",
            "1",
            long.as_str(),
        ] {
            assert_eq!(route(id), MenuRoute::Ignore, "{id:?}");
        }
    }

    #[test]
    fn menu_action_payload_is_the_id_alone() {
        let payload = serde_json::to_value(MenuAction { id: "settings.open" }).unwrap();
        assert_eq!(payload, serde_json::json!({ "id": "settings.open" }));
        assert_eq!(MENU_ACTION_EVENT, "menu-action");
    }

    #[test]
    fn labels_are_complete_and_plain() {
        // Every label is used, none is empty, and none has "&" (a mnemonic marker in a
        // native label). An unknown or missing label does not load.
        let labels: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        for (key, label) in labels["labels"].as_object().unwrap() {
            let label = label.as_str().unwrap();
            assert!(!label.trim().is_empty(), "{key}");
            assert!(!label.contains('&'), "{key}");
        }
        assert_eq!(labels["labels"].as_object().unwrap().len(), 19);
        let loaded = MenuLabels::load().unwrap();
        assert_eq!(loaded, fixture().labels);
        assert_eq!(loaded.about, "About TableMax");
        assert_eq!(loaded.hide, "Hide TableMax");
        assert_eq!(loaded.of(Predefined::HideOthers), "Hide Others");
        assert_eq!(loaded.of(Predefined::Zoom), "Zoom");
        let extra = FIXTURE.replacen("\"about\"", "\"closeWindow\": \"Close Window\", \"about\"", 1);
        assert!(serde_json::from_str::<Fixture>(&extra).is_err());
        let missing = FIXTURE.replacen("\"quit\"", "\"quit2\"", 1);
        assert!(serde_json::from_str::<Fixture>(&missing).is_err());
    }

    #[test]
    fn the_menu_is_registered_on_macos_only() {
        assert_eq!(REGISTERED, std::env::consts::OS == "macos");
        // lib.rs hands its builder to `install` and registers no menu by itself.
        let lib = include_str!("lib.rs");
        assert_eq!(lib.matches("menu::install(tauri::Builder::default())").count(), 1);
        for call in [".menu(", ".on_menu_event(", "set_menu(", "enable_macos_default_menu"] {
            assert!(!lib.contains(call), "lib.rs must leave {call} to menu::install");
        }
        // And `install` is the only place that does.
        let source = shipped_source();
        assert_eq!(source.matches(".menu(").count(), 1);
        assert_eq!(source.matches(".on_menu_event(on_menu_event)").count(), 1);
        assert!(source.contains(
            "if REGISTERED {\n        builder.menu(build_or_empty).on_menu_event(on_menu_event)"
        ));
        // A menu that cannot be built never falls back to Tauri's default one (native Quit).
        assert!(!source.contains("Menu::default"));
    }

    /// The app `install` gives on this system, on Tauri's mock runtime.
    ///
    /// Linux only: the mock app is built where this change could be run before it was
    /// pushed. Windows takes the same branch of `install` (`REGISTERED` is false there,
    /// see `the_menu_is_registered_on_macos_only`); on macOS the menu is native and needs
    /// the main thread of a real app, which a test does not have.
    #[cfg(target_os = "linux")]
    mod on_linux {
        use std::sync::{Arc, Mutex};

        use tauri::menu::MenuItemKind;
        use tauri::test::{mock_builder, mock_context, noop_assets};
        use tauri::{Listener, WebviewUrl, WebviewWindowBuilder};

        use super::super::*;
        use crate::windows::MAIN;

        fn app() -> tauri::App<tauri::test::MockRuntime> {
            install(mock_builder())
                .build(mock_context(noop_assets()))
                .expect("the mock app builds")
        }

        #[test]
        fn no_menu_is_registered_off_macos() {
            let app = app();
            assert!(app.menu().is_none(), "Linux and Windows have no application menu");
            // A window gets none either.
            let window = WebviewWindowBuilder::new(&app, MAIN, WebviewUrl::default())
                .build()
                .unwrap();
            assert!(window.menu().is_none());
        }

        #[test]
        fn build_gives_the_menu_of_the_spec() {
            // `install` leaves `build` to macOS, where no test can run it (a native menu
            // needs the main thread of a real app). It runs here on the mock runtime: a
            // failure in it would otherwise first show as a Mac that starts without menu.
            let app = app();
            let menu = build(app.handle()).expect("the menu builds");
            let labels = MenuLabels::load().unwrap();
            let spec = macos_menu_spec(&labels);
            let submenus = menu.items().unwrap();
            assert_eq!(submenus.len(), 3);
            for (built, wanted) in submenus.iter().zip(&spec) {
                let submenu = built.as_submenu().expect("a submenu");
                assert_eq!(submenu.text().unwrap(), wanted.label);
                let items = submenu.items().unwrap();
                assert_eq!(items.len(), wanted.items.len(), "{}", wanted.label);
                for (item, wanted) in items.iter().zip(&wanted.items) {
                    match (item, wanted) {
                        (MenuItemKind::MenuItem(item), MenuItemSpec::Custom { id, label }) => {
                            assert_eq!(item.id().as_ref(), *id);
                            assert_eq!(&item.text().unwrap(), label);
                        }
                        (MenuItemKind::MenuItem(item), MenuItemSpec::Quit { label }) => {
                            assert_eq!(item.id().as_ref(), QUIT_ID);
                            assert_eq!(&item.text().unwrap(), label);
                        }
                        (
                            MenuItemKind::Predefined(_),
                            MenuItemSpec::Predefined(_) | MenuItemSpec::Separator,
                        ) => {}
                        (_, wanted) => panic!("{wanted:?} was built as another kind of item"),
                    }
                }
            }
            // The Window menu carries the id Tauri hands to macOS as the app's Window menu.
            let window = menu.get(WINDOW_SUBMENU_ID).expect("the Window menu, by its id");
            assert_eq!(window.as_submenu().unwrap().text().unwrap(), labels.window);
            // Our two items are in the application menu, under their ids.
            let app_menu = submenus[0].as_submenu().unwrap();
            assert!(app_menu.get(QUIT_ID).is_some());
            assert!(app_menu.get("settings.open").is_some());
        }

        #[test]
        fn a_menu_that_cannot_be_built_leaves_an_empty_one() {
            // The app starts without its menu rather than not at all (`lib.rs` would panic
            // on the builder's error), and not with Tauri's default menu.
            let app = app();
            let failed = serde_json::from_str::<MenuLabels>("{}").unwrap_err();
            let menu = or_empty(app.handle(), Err(failed.into())).expect("an empty menu");
            assert!(menu.items().unwrap().is_empty());
            // A menu that builds is the one used.
            let menu = or_empty(app.handle(), build(app.handle())).unwrap();
            assert_eq!(menu.items().unwrap().len(), 3);
            assert_eq!(build_or_empty(app.handle()).unwrap().items().unwrap().len(), 3);
        }

        #[test]
        fn menu_action_goes_to_the_focused_window_only() {
            let app = app();
            app.manage(WindowRegistry::default());
            let main = WebviewWindowBuilder::new(&app, MAIN, WebviewUrl::default())
                .build()
                .unwrap();
            let other = WebviewWindowBuilder::new(&app, "window-1", WebviewUrl::default())
                .build()
                .unwrap();
            let seen = Arc::new(Mutex::new(Vec::<(&'static str, String)>::new()));
            for (name, window) in [("main", &main), ("window-1", &other)] {
                let seen = seen.clone();
                window.listen(MENU_ACTION_EVENT, move |event| {
                    seen.lock().unwrap().push((name, event.payload().to_owned()));
                });
            }
            let taken = || std::mem::take(&mut *seen.lock().unwrap());

            // No window open yet for the registry: the action is dropped.
            dispatch(app.handle(), "settings.open");
            assert!(taken().is_empty());

            let registry = app.state::<WindowRegistry>();
            registry.opened(MAIN);
            registry.opened("window-1");
            registry.focused(MAIN);
            dispatch(app.handle(), "settings.open");
            assert_eq!(taken(), [("main", r#"{"id":"settings.open"}"#.to_owned())]);

            registry.focused("window-1");
            dispatch(app.handle(), "settings.open");
            assert_eq!(taken(), [("window-1", r#"{"id":"settings.open"}"#.to_owned())]);

            // An id that is not ours reaches no page.
            for id in ["tab.close", "", "settings.open ", "__tauri_window_menu__"] {
                dispatch(app.handle(), id);
            }
            assert!(taken().is_empty());
        }
    }
}
