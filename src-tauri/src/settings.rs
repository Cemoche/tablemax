//! Persisted user settings: `<app_data_dir>/settings.json`, versioned, written atomically
//! and owner-only (`private_fs`). Out-of-range values are clamped to their bounds; a
//! field that does not read gives that field's default (a number that does not fit its
//! type is clamped too), the others are kept; an unreadable file gives defaults and is
//! never rewritten by `load`. The file is read through one handle, never through a link,
//! at most `SETTINGS_FILE_MAX` bytes (`read_current`). A save keeps the keys this version
//! does not know, keeps a file `load` cannot parse aside (`settings.json.invalid`) rather
//! than losing it, and refuses to replace a file it cannot read at all. An
//! editor font family outside the safe grammar
//! (`is_valid_font_family`) is reset to "" (the default font) by `clamped`, on load and on
//! save alike, without touching the other fields. Keymap entries with an unknown action id
//! or a value that is not a list of specs in the shortcut grammar (`is_valid_keymap_entry`)
//! are dropped one by one; a malformed keymap never makes the load fail.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{AppError, AppResult, ErrorKind};
use crate::private_fs;

/// Written in every save, informational only: every version checks every field on load and
/// never trusts a value because of `version`. A save writes this number even over a file
/// a newer version wrote (keeping that file's keys it does not know), so a newer version
/// must not rely on `version` either.
pub const SETTINGS_VERSION: u32 = 1;
/// Largest settings file read (1 MiB; the real one holds a few kilobytes). A larger one
/// counts as unreadable: `load` gives the defaults, `save` keeps it aside once and writes a
/// small one, so neither a load (one per `table_count`) nor a save ever copies a huge file.
pub const SETTINGS_FILE_MAX: u64 = 1 << 20;
pub const EDITOR_FONT_SIZE: (u32, u32) = (10, 24);
/// Font size of the data (grid, sidebar tree), same bounds as the editor's.
pub const DATA_FONT_SIZE: (u32, u32) = (10, 24);
/// Native webview zoom of the whole interface, 90 % to 130 % in steps of 5 %.
pub const INTERFACE_SCALE: (f32, f32) = (0.9, 1.3);
pub const PAGE_SIZE: (u32, u32) = (50, 5000);
pub const EXACT_COUNT_THRESHOLD: (u64, u64) = (10_000, 100_000_000);
pub const AUTO_LIMIT_VALUE: (u32, u32) = (1, 1_000_000);
pub const EDITOR_FONT_FAMILY_MAX: usize = 200;

/// The font families the editor accepts (mirrored by `isValidFontFamily` in
/// src/features/settings/bounds.ts): "" (default font), or comma-separated names, each
/// unquoted (letters and digits of any script, spaces, `-`, `_`) or wholly quoted with `'`
/// or `"` around the same characters; at most 200 characters (not bytes). CSS syntax is
/// ASCII and the only ASCII allowed is letters, digits, space, `-` and `_`, so nothing CSS
/// could read as syntax (`; { } ( ) : / \ < >`, stray quotes, escapes) passes; outside
/// ASCII only letters and digits do (`char::is_alphanumeric`: no punctuation, symbol,
/// space or format character), so CJK font names can be set (#53).
pub fn is_valid_font_family(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if s.chars().count() > EDITOR_FONT_FAMILY_MAX {
        return false;
    }
    let name_ok = |n: &str| {
        !n.trim().is_empty()
            && n.chars()
                .all(|c| c.is_alphanumeric() || c == ' ' || c == '-' || c == '_')
    };
    s.split(',').all(|part| {
        let p = part.trim_matches(' ');
        let quoted = |q: char| {
            p.len() >= 2 && p.starts_with(q) && p.ends_with(q) && name_ok(&p[1..p.len() - 1])
        };
        name_ok(p) || quoted('\'') || quoted('"')
    })
}

/// The action ids a keymap entry may name, in the order of `src/lib/keymap-actions.json`
/// (a test checks both lists against that file; the frontend registry is src/lib/keymap.ts).
pub const KEYMAP_ACTION_IDS: &[&str] = &[
    "query.new",
    "tab.close",
    "tab.next",
    "tab.previous",
    "palette.all",
    "settings.open",
    "query.save",
    "history.toggle",
    "editor.run",
    "editor.runAll",
    "editor.format",
    "editor.comment",
    "grid.commit",
    "grid.rowDetails",
    "grid.viewData",
    "grid.viewStructure",
    "grid.viewIndex",
    "font.increase",
    "font.decrease",
    "database.open",
    "editor.open",
    "workspace.reload",
    "workspace.previous",
    "workspace.next",
    "sidebar.toggle",
    "sidebar.search",
    "nav.back",
    "nav.forward",
    "tab.goto1",
    "tab.goto2",
    "tab.goto3",
    "tab.goto4",
    "tab.goto5",
    "tab.goto6",
    "tab.goto7",
    "tab.goto8",
    "tab.goto9",
    "grid.setValue",
    "grid.copyCells",
    "grid.duplicateRows",
    "grid.deleteRows",
    "grid.addRow",
    "grid.filters",
    "grid.columns",
    "grid.previousPage",
    "grid.nextPage",
    "filters.toggle",
    "filters.add",
    "filters.remove",
    "filters.applyAll",
    "filters.applyAllOr",
    "filters.up",
    "filters.down",
    "filters.column",
    "filters.operator",
    "connection.open",
    "connection.new",
    "connections.search",
    "grid.discard",
    "grid.preview",
    "tab.reload",
    "workspace.reconnect",
    "editor.complete",
    "pane.split",
    "pane.focusNext",
    "pane.focusPrevious",
    "processes.open",
    "documents.cycleView",
];
/// At most this many keymap entries are kept (defensive: one per known id fits well below).
pub const KEYMAP_MAX_ENTRIES: usize = 96;
/// Longest shortcut spec accepted.
pub const KEYMAP_SPEC_MAX: usize = 32;

/// The canonical shortcut grammar (mirrored by `isValidShortcut` in src/lib/keymap.ts):
/// `Modifier+…+Key`, modifiers among `Mod`, `Ctrl`, `Meta`, `Alt`, `Shift`, each at most
/// once, in any order; the key is one uppercase ASCII letter or digit, one of
/// `` , . / ; - = [ ] \ ` ``, or a named key (`Enter`, `Tab`, `Escape`, `Space`,
/// `Backspace`, `Delete`, `ArrowUp`/`Down`/`Left`/`Right`, `PageUp`/`PageDown`,
/// `NumpadAdd`/`NumpadSubtract`, `F1`–`F12`). At least one of
/// `Mod`, `Ctrl`, `Meta`, `Alt` unless the key is F1–F12 (Shift alone is not enough); at most
/// 32 characters, ASCII only.
pub fn is_valid_shortcut(spec: &str) -> bool {
    if spec.is_empty() || spec.len() > KEYMAP_SPEC_MAX || !spec.is_ascii() {
        return false;
    }
    let mut parts: Vec<&str> = spec.split('+').collect();
    let Some(key) = parts.pop() else {
        return false;
    };
    let mut seen: Vec<&str> = Vec::new();
    for m in parts {
        if !matches!(m, "Mod" | "Ctrl" | "Meta" | "Alt" | "Shift") || seen.contains(&m) {
            return false;
        }
        seen.push(m);
    }
    let function_key = key
        .strip_prefix('F')
        .and_then(|n| if n.starts_with('0') { None } else { n.parse::<u8>().ok() })
        .is_some_and(|n| (1..=12).contains(&n));
    let char_key = key.len() == 1
        && key.chars().all(|c| {
            c.is_ascii_uppercase() || c.is_ascii_digit() || ",./;-=[]\\`".contains(c)
        });
    let named_key = matches!(
        key,
        "Enter"
            | "Tab"
            | "Escape"
            | "Space"
            | "Backspace"
            | "Delete"
            | "ArrowUp"
            | "ArrowDown"
            | "ArrowLeft"
            | "ArrowRight"
            | "PageUp"
            | "PageDown"
            | "NumpadAdd"
            | "NumpadSubtract"
    );
    // Shift alone is not enough (it would take an uppercase letter or reverse Tab away).
    (function_key || char_key || named_key) && (function_key || seen.iter().any(|m| *m != "Shift"))
}

/// Most combinations one keymap entry lists (an action has 3 at most by default).
pub const KEYMAP_COMBOS_MAX: usize = 4;

/// A keymap entry lists the action's combinations, main one first (#156): one spec, or
/// several separated by single spaces (no spec contains one), each valid
/// (`is_valid_shortcut`), no two the same (modifiers in any order), at most
/// `KEYMAP_COMBOS_MAX`. The empty string alone is valid too (#432): the action has no
/// shortcut (an absent entry means the defaults); a string of spaces is not empty and
/// stays invalid. Mirrors `keymapEntrySpecs` in src/lib/keymapRegistry.ts.
pub fn is_valid_keymap_entry(entry: &str) -> bool {
    if entry.is_empty() {
        return true;
    }
    let specs: Vec<&str> = entry.split(' ').collect();
    if specs.len() > KEYMAP_COMBOS_MAX || !specs.iter().all(|s| is_valid_shortcut(s)) {
        return false;
    }
    // Modifiers in a fixed order, so `Mod+Shift+J` and `Shift+Mod+J` are one combination.
    let sorted: std::collections::BTreeSet<String> = specs
        .iter()
        .map(|s| {
            let mut parts: Vec<&str> = s.split('+').collect();
            let key = parts.pop().unwrap_or_default();
            parts.sort_unstable();
            parts.push(key);
            parts.join("+")
        })
        .collect();
    sorted.len() == specs.len()
}

/// The entries of `keymap` with a known action id and a valid entry, at most `max` of them.
fn clean_keymap(keymap: BTreeMap<String, String>, max: usize) -> BTreeMap<String, String> {
    keymap
        .into_iter()
        .filter(|(id, spec)| KEYMAP_ACTION_IDS.contains(&id.as_str()) && is_valid_keymap_entry(spec))
        .take(max)
        .collect()
}

/// Reads `keymap` leniently: an object keeps its string values (other values and any
/// non-object give nothing), so one bad entry never makes the whole file unreadable.
fn lenient_keymap<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::Object(map) => map
            .into_iter()
            .filter_map(|(k, v)| match v {
                serde_json::Value::String(s) => Some((k, s)),
                _ => None,
            })
            .collect(),
        _ => BTreeMap::new(),
    })
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

/// When TableMax looks for a new version (`updates.rs`). `Ask` (the default, and what a file
/// without the field reads): no automatic check until the user answers the question of the
/// second launch; `Auto`: at most once a day; `Off`: never automatically. A manual check
/// ("Check Now") works under every value.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UpdateCheck {
    #[default]
    Ask,
    Auto,
    Off,
}

// PartialEq only: `interface_scale` is a float.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub version: u32,
    pub theme: Theme,
    /// Empty = use the `--font-mono` token.
    pub editor_font_family: String,
    pub editor_font_size: u32,
    pub page_size: u32,
    pub exact_count_threshold: u64,
    pub auto_limit_default: bool,
    pub auto_limit_value: u32,
    /// Action id to its combinations (one spec, or several separated by spaces, #156);
    /// empty = defaults. Cleaned by `clamped` (`clean_keymap`).
    #[serde(deserialize_with = "lenient_keymap")]
    pub keymap: BTreeMap<String, String>,
    /// Zoom factor of the whole interface (`commands::window_set_zoom`); 1.0 = 100 %.
    pub interface_scale: f32,
    /// Font size of the data: grid and sidebar tree.
    pub data_font_size: u32,
    /// Native window decorations instead of the frameless window with the toolbar as its
    /// title bar; applied at startup, when `setup` builds the window
    /// (`commands::main_window_config`).
    pub use_system_title_bar: bool,
    /// When to look for updates (`UpdateCheck`).
    pub update_check: UpdateCheck,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            theme: Theme::System,
            editor_font_family: String::new(),
            editor_font_size: 13,
            page_size: 300,
            exact_count_threshold: crate::value::EXACT_COUNT_THRESHOLD,
            auto_limit_default: false,
            auto_limit_value: 1000,
            keymap: BTreeMap::new(),
            interface_scale: 1.0,
            data_font_size: 13,
            use_system_title_bar: false,
            update_check: UpdateCheck::Ask,
        }
    }
}

impl Settings {
    /// Returns these settings with every numeric value brought into its bounds (the
    /// interface scale also on a 5 % step), an unsafe editor font family replaced by ""
    /// (the default font) and the keymap entries with an unknown action id or an invalid
    /// spec dropped (at most 64 kept).
    pub fn clamped(mut self) -> Self {
        self.version = SETTINGS_VERSION;
        self.keymap = clean_keymap(std::mem::take(&mut self.keymap), KEYMAP_MAX_ENTRIES);
        if !is_valid_font_family(&self.editor_font_family) {
            self.editor_font_family = String::new();
        }
        self.editor_font_size = self.editor_font_size.clamp(EDITOR_FONT_SIZE.0, EDITOR_FONT_SIZE.1);
        self.data_font_size = self.data_font_size.clamp(DATA_FONT_SIZE.0, DATA_FONT_SIZE.1);
        self.interface_scale = clamp_interface_scale(self.interface_scale);
        self.page_size = self.page_size.clamp(PAGE_SIZE.0, PAGE_SIZE.1);
        self.exact_count_threshold = self
            .exact_count_threshold
            .clamp(EXACT_COUNT_THRESHOLD.0, EXACT_COUNT_THRESHOLD.1);
        self.auto_limit_value = self.auto_limit_value.clamp(AUTO_LIMIT_VALUE.0, AUTO_LIMIT_VALUE.1);
        self
    }
}

/// `scale` within `INTERFACE_SCALE`, on a 5 % step; 1.0 when it is not a number.
pub fn clamp_interface_scale(scale: f32) -> f32 {
    if !scale.is_finite() {
        return 1.0;
    }
    ((scale.clamp(INTERFACE_SCALE.0, INTERFACE_SCALE.1) * 20.0).round() / 20.0)
        .clamp(INTERFACE_SCALE.0, INTERFACE_SCALE.1)
}

/// Reads the settings file. A missing, unreadable or invalid file gives the defaults and
/// is left untouched; a field that does not read falls back alone (`parse`).
pub fn load(path: &Path) -> Settings {
    match read_current(path) {
        Ok(Current::Bytes(bytes)) => parse(&bytes).map(Settings::clamped).unwrap_or_default(),
        _ => Settings::default(),
    }
}

/// What `read_current` finds at the settings path.
enum Current {
    /// Nothing, or a symbolic link: never read through, replaced by a save.
    Missing,
    /// A regular file of at most `SETTINGS_FILE_MAX` bytes.
    Bytes(Vec<u8>),
    /// A larger regular file: its first `SETTINGS_FILE_MAX` + 1 bytes, and the handle to
    /// read the rest.
    TooLarge(Vec<u8>, File),
}

/// Reads the settings file through one handle: opened without following a link (Unix),
/// checked to be a regular file on that handle, at most `SETTINGS_FILE_MAX` + 1 bytes
/// read. Any error but "missing" (no permission, not a regular file) comes back, so that
/// `save` never replaces a file it could not read.
fn read_current(path: &Path) -> io::Result<Current> {
    let mut file = match open_no_follow(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Current::Missing),
        // A link is refused by the open (ELOOP, or EMLINK on some BSDs): never read.
        Err(_) if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) => {
            return Ok(Current::Missing);
        }
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a regular file"));
    }
    let mut head = Vec::new();
    (&mut file).take(SETTINGS_FILE_MAX + 1).read_to_end(&mut head)?;
    Ok(if head.len() as u64 > SETTINGS_FILE_MAX {
        Current::TooLarge(head, file)
    } else {
        Current::Bytes(head)
    })
}

/// Opens `path` for reading, refusing a symbolic link at the last component; non-blocking,
/// so a FIFO put there opens at once (and is then refused as not a regular file).
#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// No `O_NOFOLLOW` here: the link is checked before the open (a swap in between is not
/// covered; Windows keeps the user profile private anyway).
#[cfg(not(unix))]
fn open_no_follow(path: &Path) -> io::Result<File> {
    if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a symbolic link"));
    }
    File::open(path)
}

/// The settings in `bytes`, field by field when the whole object does not read, so that
/// one bad value never resets the others. A number that does not fit its field's type
/// (negative, fractional, too large) is read as the nearest `u32` (every numeric bound
/// fits in one), then clamped like any value; any other field that does not read gives
/// its default. Not a JSON object: `None`. A leading byte order mark is skipped.
fn parse(bytes: &[u8]) -> Option<Settings> {
    let value: Value = serde_json::from_slice(without_bom(bytes)).ok()?;
    if let Ok(settings) = Settings::deserialize(&value) {
        return Some(settings);
    }
    let Value::Object(fields) = value else {
        return None;
    };
    let reads = |k: &str, v: &Value| {
        Settings::deserialize(&Value::Object(Map::from_iter([(k.to_owned(), v.clone())]))).is_ok()
    };
    let kept: Map<String, Value> = fields
        .into_iter()
        .filter_map(|(k, v)| {
            if reads(&k, &v) {
                return Some((k, v));
            }
            // `as` saturates: negative gives 0, too large gives u32::MAX, a fraction is cut.
            let nearest = Value::from(v.as_f64()? as u32);
            reads(&k, &nearest).then_some((k, nearest))
        })
        .collect();
    Settings::deserialize(&Value::Object(kept)).ok()
}

/// `bytes` without the UTF-8 byte order mark some editors put at the start of a file.
fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

/// Numbers the temp files of `save`, so concurrent saves never share one.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Name of `save`'s temp files: prefix, pid-counter, suffix.
const TMP_PREFIX: &str = ".settings-";
const TMP_SUFFIX: &str = ".tmp";
/// A temp file older than this is a leftover of a save that crashed (a save takes
/// milliseconds); a younger one may be another running instance's save in progress.
const STALE_TMP_AGE: Duration = Duration::from_secs(60);

/// At startup: removes the temp files a crashed `save` left in `dir` (regular files with
/// `save`'s temp name, older than `STALE_TMP_AGE`). Best effort; returns how many went.
pub fn remove_stale_temp_files(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let stale = |m: &std::fs::Metadata| {
        m.is_file()
            && m.modified()
                .is_ok_and(|t| now.duration_since(t).is_ok_and(|age| age >= STALE_TMP_AGE))
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            // `DirEntry::metadata` does not follow a symbolic link.
            name.starts_with(TMP_PREFIX)
                && name.ends_with(TMP_SUFFIX)
                && e.metadata().is_ok_and(|m| stale(&m))
                && std::fs::remove_file(e.path()).is_ok()
        })
        .count()
}

/// Writes the clamped settings atomically and owner-only (`write_atomically`). The file
/// there now is not lost (#53): its keys this version does not know (a newer version's
/// settings) are kept; one `load` cannot parse, or larger than `SETTINGS_FILE_MAX`, is first
/// kept aside as `settings.json.invalid` (the save fails if it cannot be); and one that
/// cannot be read at all (no permission, not a regular file) fails the save and is left as
/// it is. A link there is replaced, never read. A missing directory is created owner-only.
pub fn save(path: &Path, settings: &Settings) -> AppResult<()> {
    let io = |e: io::Error| AppError::new(ErrorKind::Io, e.to_string());
    let json_error = |e: serde_json::Error| AppError::new(ErrorKind::Io, e.to_string());
    // Through the JSON text, not `to_value`: an f32 stays short there (1.1, not
    // 1.100000023841858).
    let text = serde_json::to_vec(&settings.clone().clamped()).map_err(json_error)?;
    let mut fields: Map<String, Value> = serde_json::from_slice(&text).map_err(json_error)?;
    let dir = path
        .parent()
        .ok_or_else(|| AppError::new(ErrorKind::Io, "settings path has no parent directory"))?;
    private_fs::create_private_dir_all(dir).map_err(io)?;
    let current = read_current(path).map_err(|e| {
        AppError::new(
            ErrorKind::Io,
            format!("{}: could not be read, left as it is: {e}", path.display()),
        )
    })?;
    let aside = path.with_extension("json.invalid");
    match current {
        Current::Missing => {}
        Current::Bytes(bytes) => match serde_json::from_slice::<Value>(without_bom(&bytes)) {
            Ok(Value::Object(saved)) => {
                for (key, value) in saved {
                    fields.entry(key).or_insert(value);
                }
            }
            // An empty file (a crash before any write, a lone byte order mark) holds
            // nothing to keep.
            _ if without_bom(&bytes).trim_ascii().is_empty() => {}
            _ => write_atomically(dir, &aside, |f| f.write_all(&bytes)).map_err(io)?,
        },
        Current::TooLarge(head, mut rest) => write_atomically(dir, &aside, |f| {
            f.write_all(&head)?;
            io::copy(&mut rest, f).map(drop)
        })
        .map_err(io)?,
    }
    let json = serde_json::to_vec_pretty(&fields).map_err(json_error)?;
    write_atomically(dir, path, |f| f.write_all(&json)).map_err(io)
}

/// Another small file of the data directory (`updates.json`), read as `load` reads the
/// settings: through one handle, never through a link, a regular file of at most
/// `SETTINGS_FILE_MAX` bytes. `None` when it is missing or cannot be read so.
pub(crate) fn read_small_file(path: &Path) -> Option<Vec<u8>> {
    match read_current(path) {
        Ok(Current::Bytes(bytes)) => Some(without_bom(&bytes).to_vec()),
        _ => None,
    }
}

/// Writes another small file of the data directory (`updates.json`) as `save` writes the
/// settings: atomically and owner-only, a link there replaced, never written through; a
/// missing directory created owner-only.
pub(crate) fn write_small_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    private_fs::create_private_dir_all(dir)?;
    write_atomically(dir, path, |f| f.write_all(bytes))
}

/// Writes `target` atomically with `write`: an owner-only temp file in `dir`, the target's
/// directory (created new, so never through a link), synced, renamed over the target
/// (which replaces a link there rather than writing through it), then the directory synced
/// so the rename survives a crash.
fn write_atomically(
    dir: &Path,
    target: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    // Same directory as the target so the rename stays on one filesystem.
    let tmp = dir.join(format!(
        "{TMP_PREFIX}{}-{}{TMP_SUFFIX}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    // Created here, so a failure below removes only this save's own file: whatever was
    // already at that name (`create_new` failing) is left alone.
    let mut file = private_fs::create_new_private_file(&tmp)?;
    let result = (|| {
        write(&mut file)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, target)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    private_fs::sync_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(dir: &tempfile::TempDir) -> std::path::PathBuf {
        dir.path().join("settings.json")
    }

    #[test]
    fn settings_defaults_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(&path(&dir)), Settings::default());
        let mut s = Settings {
            theme: Theme::Dark,
            editor_font_family: "Fira Code".into(),
            editor_font_size: 16,
            ..Settings::default()
        };
        s.keymap.insert("editor.run".into(), "Mod+Enter".into());
        save(&path(&dir), &s).unwrap();
        assert_eq!(load(&path(&dir)), s);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert_eq!(raw["theme"], "dark");
        assert_eq!(raw["editorFontSize"], 16);
        assert_eq!(raw["keymap"]["editor.run"], "Mod+Enter");
    }

    #[test]
    fn missing_fields_fall_back_per_field() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(&dir), r#"{"theme":"light","pageSize":100,"future":1}"#).unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.theme, Theme::Light);
        assert_eq!(s.page_size, 100);
        assert_eq!(s.editor_font_size, 13);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings {
            editor_font_size: 99,
            page_size: 1,
            exact_count_threshold: 5,
            auto_limit_value: 0,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        let loaded = load(&path(&dir));
        assert_eq!(loaded.editor_font_size, 24);
        assert_eq!(loaded.page_size, 50);
        assert_eq!(loaded.exact_count_threshold, 10_000);
        assert_eq!(loaded.auto_limit_value, 1);
        // Clamped on load too, for a hand-edited file.
        std::fs::write(path(&dir), r#"{"editorFontSize":2,"pageSize":999999}"#).unwrap();
        let loaded = load(&path(&dir));
        assert_eq!(loaded.editor_font_size, 10);
        assert_eq!(loaded.page_size, 5000);
    }

    #[test]
    fn interface_scale_and_data_font_size_clamped() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings {
            interface_scale: 3.0,
            data_font_size: 99,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        let loaded = load(&path(&dir));
        assert_eq!(loaded.interface_scale, 1.3);
        assert_eq!(loaded.data_font_size, 24);
        // Hand-edited file: clamped on load, and the scale snaps to a 5 % step.
        std::fs::write(path(&dir), r#"{"interfaceScale":0.2,"dataFontSize":2}"#).unwrap();
        let loaded = load(&path(&dir));
        assert_eq!(loaded.interface_scale, 0.9);
        assert_eq!(loaded.data_font_size, 10);
        let snapped = Settings {
            interface_scale: 1.12,
            ..Settings::default()
        }
        .clamped();
        assert_eq!(snapped.interface_scale, 1.1);
        let not_a_number = Settings {
            interface_scale: f32::NAN,
            ..Settings::default()
        }
        .clamped();
        assert_eq!(not_a_number.interface_scale, 1.0);
        // On the wire (JSON text) the scale stays a round number, not 1.149999976….
        let json = serde_json::to_string(&Settings {
            interface_scale: 1.15,
            ..Settings::default()
        })
        .unwrap();
        assert!(json.contains(r#""interfaceScale":1.15,"#), "{json}");
        assert!(json.contains(r#""dataFontSize":13"#), "{json}");
    }

    #[test]
    fn old_settings_get_new_defaults() {
        let dir = tempfile::tempdir().unwrap();
        // A file written before the interface size and the data font size existed.
        std::fs::write(
            path(&dir),
            r#"{"version":1,"theme":"dark","editorFontFamily":"","editorFontSize":16,"pageSize":300,
                "exactCountThreshold":500000,"autoLimitDefault":false,"autoLimitValue":1000,"keymap":{}}"#,
        )
        .unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.editor_font_size, 16, "saved editor size kept");
        assert_eq!(s.interface_scale, 1.0);
        assert_eq!(s.data_font_size, 13);
    }

    #[test]
    fn system_title_bar_defaults_off_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!Settings::default().use_system_title_bar);
        // A file written before the setting existed keeps the frameless window.
        std::fs::write(path(&dir), r#"{"version":1,"theme":"dark"}"#).unwrap();
        assert!(!load(&path(&dir)).use_system_title_bar);
        let s = Settings {
            use_system_title_bar: true,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        assert!(load(&path(&dir)).use_system_title_bar);
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert_eq!(raw["useSystemTitleBar"], true);
    }

    /// A settings file written before the update setting existed reads "ask": nothing is
    /// fetched until the user answers the second-launch question (`updates.rs`).
    #[test]
    fn settings_update_check_defaults_to_ask() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::default().update_check, UpdateCheck::Ask);
        std::fs::write(path(&dir), r#"{"version":1,"theme":"dark","pageSize":100}"#).unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.update_check, UpdateCheck::Ask);
        assert_eq!(s.page_size, 100);
        for (wire, policy) in [("ask", UpdateCheck::Ask), ("auto", UpdateCheck::Auto), ("off", UpdateCheck::Off)] {
            let s = Settings { update_check: policy, ..Settings::default() };
            save(&path(&dir), &s).unwrap();
            assert_eq!(load(&path(&dir)).update_check, policy);
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
            assert_eq!(raw["updateCheck"], wire);
        }
        // An unknown value falls back to "ask" alone.
        std::fs::write(path(&dir), r#"{"updateCheck":"always","pageSize":100}"#).unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.update_check, UpdateCheck::Ask);
        assert_eq!(s.page_size, 100);
    }

    #[test]
    fn invalid_file_gives_defaults_and_is_not_overwritten_on_load() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["not json {", r#"{"pageSize":"many"}"#, r#"{"theme":"purple"}"#] {
            std::fs::write(path(&dir), bad).unwrap();
            assert_eq!(load(&path(&dir)), Settings::default());
            assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), bad);
        }
    }

    #[test]
    fn one_bad_value_keeps_the_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        // A number that does not fit its field (negative, too large, fractional) is
        // clamped; any other unreadable value gives that field's default.
        std::fs::write(
            path(&dir),
            r#"{"theme":"dark","autoLimitDefault":true,"pageSize":-5,"editorFontSize":1e40,
                "exactCountThreshold":123456789012345678901234567890,"autoLimitValue":12.7,
                "dataFontSize":"big","useSystemTitleBar":"yes"}"#,
        )
        .unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.theme, Theme::Dark);
        assert!(s.auto_limit_default);
        assert_eq!(s.page_size, 50);
        assert_eq!(s.editor_font_size, 24);
        assert_eq!(s.exact_count_threshold, 100_000_000);
        assert_eq!(s.auto_limit_value, 12);
        assert_eq!(s.data_font_size, 13);
        assert!(!s.use_system_title_bar);
        // An unknown theme no longer resets the rest either.
        std::fs::write(path(&dir), r#"{"theme":"purple","pageSize":100}"#).unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.theme, Theme::System);
        assert_eq!(s.page_size, 100);
    }

    // The `#[cfg(unix)]` tests of this module check file modes (0600, 0700, an unreadable
    // 000) and symbolic links made with `std::os::unix::fs::symlink`: they run on Linux and
    // on macOS. Windows has no file modes (the profile's ACLs keep the files private, spec
    // distribution §5, decision 5); a link at the settings path is not tested there.
    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_and_new_folder_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("data").join("settings.json");
        save(&p, &Settings::default()).unwrap();
        assert_eq!(mode(&p), 0o600);
        assert_eq!(mode(p.parent().unwrap()), 0o700);
        // A file an earlier version wrote readable by all is replaced by an owner-only one.
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o664)).unwrap();
        save(&p, &Settings::default()).unwrap();
        assert_eq!(mode(&p), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn save_replaces_a_symlink_without_writing_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.json");
        std::fs::write(&target, "{}").unwrap();
        std::os::unix::fs::symlink(&target, path(&dir)).unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
        assert!(std::fs::symlink_metadata(path(&dir)).unwrap().is_file());
        assert_eq!(mode(&path(&dir)), 0o600);
    }

    #[test]
    fn a_byte_order_mark_is_tolerated() {
        // Left by some editors at the start of a hand-edited file (#53).
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(&dir), "\u{feff}{\"theme\":\"dark\",\"pageSize\":100}").unwrap();
        let s = load(&path(&dir));
        assert_eq!((s.theme, s.page_size), (Theme::Dark, 100));
        std::fs::write(path(&dir), "\u{feff}{\"theme\":\"dark\",\"pageSize\":-5}").unwrap();
        let s = load(&path(&dir));
        assert_eq!((s.theme, s.page_size), (Theme::Dark, 50));
    }

    #[test]
    fn save_keeps_the_keys_this_version_does_not_know() {
        // A newer version's settings survive a change made in this one (#53).
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            path(&dir),
            r#"{"theme":"dark","pageSize":"many","futureThing":{"a":[1,2]},"futureFlag":true}"#,
        )
        .unwrap();
        let s = Settings {
            page_size: 100,
            ..load(&path(&dir))
        };
        save(&path(&dir), &s).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert_eq!(raw["futureThing"], serde_json::json!({"a": [1, 2]}));
        assert_eq!(raw["futureFlag"], true);
        // Known keys hold the saved values, the bad one included.
        assert_eq!(raw["pageSize"], 100);
        assert_eq!(raw["theme"], "dark");
        assert_eq!(load(&path(&dir)), s);
    }

    #[test]
    fn save_keeps_an_unreadable_file_aside_instead_of_losing_it() {
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("settings.json.invalid");
        // A hand edit that broke the JSON (trailing comma): the app runs on the defaults,
        // and its first save keeps the broken text next to the new file (#53).
        let broken = r#"{"theme":"dark","keymap":{"editor.run":"Mod+R"},}"#;
        std::fs::write(path(&dir), broken).unwrap();
        assert_eq!(load(&path(&dir)), Settings::default());
        let s = Settings {
            page_size: 100,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        assert_eq!(load(&path(&dir)), s);
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), broken);
        #[cfg(unix)]
        assert_eq!(mode(&aside), 0o600);
        // A later save over the now valid file leaves the kept copy alone.
        save(&path(&dir), &Settings::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), broken);
        // A valid file is never set aside, nor an empty one (nothing to keep).
        let fresh = tempfile::tempdir().unwrap();
        save(&path(&fresh), &s).unwrap();
        save(&path(&fresh), &Settings::default()).unwrap();
        std::fs::write(path(&fresh), " \n").unwrap();
        save(&path(&fresh), &s).unwrap();
        std::fs::write(path(&fresh), "\u{feff}").unwrap();
        save(&path(&fresh), &s).unwrap();
        assert_eq!(std::fs::read_dir(fresh.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn save_reads_nothing_through_a_symlink() {
        // Whatever a link in its place points at is neither merged nor copied aside.
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "not settings, maybe private").unwrap();
        std::os::unix::fs::symlink(&target, path(&dir)).unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        assert!(!dir.path().join("settings.json.invalid").exists());
        let json = dir.path().join("elsewhere.json");
        std::fs::write(&json, r#"{"futureThing":1}"#).unwrap();
        std::fs::remove_file(path(&dir)).unwrap();
        std::os::unix::fs::symlink(&json, path(&dir)).unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path(&dir)).unwrap()).unwrap();
        assert!(raw.get("futureThing").is_none(), "{raw}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_kept_copy_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let precious = dir.path().join("precious");
        std::fs::write(&precious, "keep me").unwrap();
        let aside = dir.path().join("settings.json.invalid");
        std::os::unix::fs::symlink(&precious, &aside).unwrap();
        std::fs::write(path(&dir), "not json {").unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&precious).unwrap(), "keep me");
        assert!(std::fs::symlink_metadata(&aside).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "not json {");
        assert_eq!(mode(&aside), 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn save_never_replaces_a_file_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let saved = r#"{"theme":"dark","pageSize":1000,"futureThing":1}"#;
        std::fs::write(path(&dir), saved).unwrap();
        std::fs::set_permissions(path(&dir), std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root reads anything: nothing to check there.
        let unreadable = std::fs::read(path(&dir)).is_err();
        if unreadable {
            assert_eq!(load(&path(&dir)), Settings::default());
            let e = save(&path(&dir), &Settings::default()).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Io);
            assert!(e.message.contains("left as it is"), "{}", e.message);
        }
        std::fs::set_permissions(path(&dir), std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read_to_string(path(&dir)).unwrap(), saved);
        assert!(!dir.path().join("settings.json.invalid").exists());
    }

    #[test]
    fn save_never_replaces_what_is_not_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(path(&dir)).unwrap();
        std::fs::write(path(&dir).join("inside"), "x").unwrap();
        assert_eq!(load(&path(&dir)), Settings::default());
        assert!(save(&path(&dir), &Settings::default()).is_err());
        assert_eq!(std::fs::read_to_string(path(&dir).join("inside")).unwrap(), "x");
    }

    #[test]
    fn an_oversized_file_is_kept_aside_once_and_replaced_by_a_small_one() {
        // A huge unknown key would otherwise be read on every load and copied by every save.
        let dir = tempfile::tempdir().unwrap();
        let aside = dir.path().join("settings.json.invalid");
        let big = format!(
            r#"{{"theme":"dark","futureThing":"{}"}}"#,
            "x".repeat(SETTINGS_FILE_MAX as usize)
        );
        std::fs::write(path(&dir), &big).unwrap();
        assert_eq!(load(&path(&dir)), Settings::default());
        save(&path(&dir), &Settings::default()).unwrap();
        assert!(std::fs::metadata(path(&dir)).unwrap().len() < 4096);
        assert_eq!(load(&path(&dir)), Settings::default());
        assert!(std::fs::read(&aside).unwrap() == big.as_bytes());
        // The next save finds a small file: nothing is copied again.
        std::fs::write(&aside, "older copy").unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), "older copy");
        // Exactly the limit still reads.
        let pad = "x".repeat(SETTINGS_FILE_MAX as usize - 25);
        let at_limit = format!(r#"{{"pageSize":100,"pad":"{pad}"}}"#);
        assert_eq!(at_limit.len() as u64, SETTINGS_FILE_MAX);
        std::fs::write(path(&dir), &at_limit).unwrap();
        assert_eq!(load(&path(&dir)).page_size, 100);
    }

    #[test]
    fn the_interface_scale_is_written_short() {
        let dir = tempfile::tempdir().unwrap();
        let s = Settings {
            interface_scale: 1.1,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(text.contains(r#""interfaceScale": 1.1,"#), "{text}");
        assert_eq!(load(&path(&dir)).interface_scale, 1.1);
    }

    #[test]
    fn stale_temp_files_are_removed_at_startup() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join(".settings-1-0.tmp");
        let fresh = dir.path().join(".settings-2-0.tmp");
        let other = dir.path().join("other.tmp");
        let hour_ago = SystemTime::now() - Duration::from_secs(3600);
        for (p, at) in [(&old, Some(hour_ago)), (&fresh, None), (&other, Some(hour_ago))] {
            std::fs::write(p, "{").unwrap();
            if let Some(at) = at {
                std::fs::File::options().write(true).open(p).unwrap().set_modified(at).unwrap();
            }
        }
        assert_eq!(remove_stale_temp_files(dir.path()), 1);
        assert!(!old.exists());
        assert!(fresh.exists(), "may be another instance's save in progress");
        assert!(other.exists(), "not a settings temp file");
        assert_eq!(remove_stale_temp_files(&dir.path().join("missing")), 0);
    }

    #[test]
    fn atomic_write() {
        let dir = tempfile::tempdir().unwrap();
        save(&path(&dir), &Settings::default()).unwrap();
        let s = Settings {
            page_size: 100,
            ..Settings::default()
        };
        save(&path(&dir), &s).unwrap();
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["settings.json".to_string()]);
        assert_eq!(load(&path(&dir)).page_size, 100);
    }

    #[test]
    fn concurrent_saves_leave_a_valid_file() {
        let dir = tempfile::tempdir().unwrap();
        let p = path(&dir);
        let inputs: Vec<Settings> = (0..16)
            .map(|i| Settings {
                page_size: 100 + i,
                ..Settings::default()
            })
            .collect();
        let handles: Vec<_> = inputs
            .iter()
            .cloned()
            .map(|s| {
                let p = p.clone();
                std::thread::spawn(move || save(&p, &s))
            })
            .collect();
        for h in handles {
            h.join().unwrap().unwrap();
        }
        assert!(inputs.contains(&load(&p)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn font_family_grammar() {
        for ok in [
            "",
            "Fira Code",
            "\"Fira Code\", monospace",
            "JetBrains Mono, monospace",
            "'Source Code Pro',monospace",
            "my_font-2",
            // Names in any script (#53): letters and digits of every language.
            "Fíra Côde",
            "微软雅黑",
            "\"ヒラギノ角ゴ ProN W3\", monospace",
            "'Noto Sans CJK KR', 나눔고딕코딩",
            "ＭＳ ゴシック",
            "Шрифт-2",
        ] {
            assert!(is_valid_font_family(ok), "should accept {ok:?}");
        }
        // 200 characters, not bytes.
        assert!(is_valid_font_family(&"黑".repeat(200)));
        assert!(is_valid_font_family(&"\u{20000}".repeat(200)));
        assert!(!is_valid_font_family(&"黑".repeat(201)));
        let too_long = "a".repeat(201);
        for bad in [
            "x; } .a { color: red",
            "url(x)",
            "a:b",
            "\"Fira",
            "'Fira\"",
            "Fira'",
            "a/b",
            "a\\b",
            "<b>",
            "a{b}",
            "a,,b",
            "a,",
            "   ",
            "\"\"",
            "\"a\"b",
            "Fira\nCode",
            too_long.as_str(),
            // Non-ASCII that is not a letter or digit: punctuation, symbols, format characters.
            "a；b",
            "a｛b｝",
            "a\u{202e}b",
            "a\u{200b}b",
            "a\u{3000}b",
            "a\u{a0}b",
            "a•b",
            "a☃",
        ] {
            assert!(!is_valid_font_family(bad), "should reject {bad:?}");
        }
        assert!(is_valid_font_family(&"a".repeat(200)));
    }

    #[test]
    fn injected_font_family_resets_only_that_field() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            path(&dir),
            r#"{"theme":"dark","pageSize":100,"editorFontFamily":"x; } .a { color: red"}"#,
        )
        .unwrap();
        let s = load(&path(&dir));
        assert_eq!(s.editor_font_family, "");
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.page_size, 100);
        // settings_set stores what `clamped` returns: the bad family is dropped there too.
        let set = Settings {
            editor_font_family: "url(x)".into(),
            editor_font_size: 16,
            ..Settings::default()
        }
        .clamped();
        assert_eq!(set.editor_font_family, "");
        assert_eq!(set.editor_font_size, 16);
        let kept = Settings {
            editor_font_family: "\"Fira Code\", monospace".into(),
            ..Settings::default()
        }
        .clamped();
        assert_eq!(kept.editor_font_family, "\"Fira Code\", monospace");
    }

    #[test]
    fn keymap_action_ids_match_the_shared_fixture() {
        // The frontend registry (src/lib/keymap.ts) is checked against the same file.
        let fixture: Vec<String> =
            serde_json::from_str(include_str!("../../src/lib/keymap-actions.json")).unwrap();
        assert_eq!(KEYMAP_ACTION_IDS.to_vec(), fixture);
    }

    #[test]
    fn shortcut_grammar() {
        for ok in [
            "Mod+K",
            "Ctrl+Shift+Tab",
            "Shift+Mod+F",
            "Meta+Alt+Ctrl+Shift+Z",
            "Mod+,",
            "Mod+.",
            "Mod+/",
            "Mod+;",
            "Mod+-",
            "Mod+=",
            "Mod+[",
            "Mod+]",
            "Mod+\\",
            "Mod+`",
            "Alt+1",
            "Ctrl+0",
            "Mod+Enter",
            "Alt+Tab",
            "Ctrl+Escape",
            "Ctrl+Space",
            "Mod+Backspace",
            "Mod+Delete",
            "Alt+ArrowUp",
            "Alt+ArrowDown",
            "Alt+ArrowLeft",
            "Alt+ArrowRight",
            "Ctrl+PageUp",
            "Mod+Shift+PageDown",
            "Mod+NumpadAdd",
            "Mod+NumpadSubtract",
            "F5",
            "F12",
            "Shift+F1",
            "Meta+Ctrl+Alt+Shift+Mod+ArrowUp",
        ] {
            assert!(is_valid_shortcut(ok), "should accept {ok:?}");
        }
        for bad in [
            "",
            "K",
            "Enter",
            "1",
            "Mod",
            "Mod+",
            "+K",
            "Mod++",
            "Mod+k",
            "mod+K",
            "Cmd+K",
            "Mod+Mod+K",
            "Ctrl+Shift+Shift+K",
            "Mod-Enter",
            "Mod+KK",
            "Mod+F13",
            "Mod+F0",
            "F",
            "Mod+Home",
            "Mod+\u{e9}",
            "Mod+ K",
            "Mod+K ",
            "Mod+<",
            "Mod+'",
            "Mod+\"",
            "Ctrl+Meta+Alt+Shift+Mod+ArrowRight+",
            "Meta+Ctrl+Alt+Shift+Mod+Backspace",
        ] {
            assert!(!is_valid_shortcut(bad), "should reject {bad:?}");
        }
    }

    #[test]
    fn shift_alone_is_not_a_modifier_except_on_a_function_key() {
        for bad in [
            "Shift+K",
            "Shift+Tab",
            "Shift+1",
            "Shift+Enter",
            "Shift+/",
            "Shift+ArrowUp",
            "Shift+PageUp",
            "PageDown",
            "NumpadAdd",
            "Shift+NumpadSubtract",
        ] {
            assert!(!is_valid_shortcut(bad), "should reject {bad:?}");
        }
        for ok in [
            "Shift+F5",
            "Mod+Shift+K",
            "Ctrl+Shift+Tab",
            "Alt+Shift+1",
            "Meta+Shift+Enter",
        ] {
            assert!(is_valid_shortcut(ok), "should accept {ok:?}");
        }
    }

    #[test]
    fn clamped_drops_unknown_ids_and_invalid_specs() {
        let mut s = Settings {
            page_size: 100,
            ..Settings::default()
        };
        s.keymap.insert("editor.run".into(), "Mod+Shift+R".into());
        s.keymap.insert("grid.commit".into(), "Mod-S".into());
        s.keymap.insert("unknown.action".into(), "Mod+U".into());
        s.keymap.insert("query.new".into(), "Mod+<script>".into());
        let c = s.clamped();
        assert_eq!(
            c.keymap,
            BTreeMap::from([("editor.run".to_string(), "Mod+Shift+R".to_string())])
        );
        assert_eq!(c.page_size, 100);
    }

    #[test]
    fn a_keymap_entry_may_list_several_combinations() {
        // #156: the action's whole list, main combination first, one space between specs
        // (mirrors `keymapEntrySpecs` in src/lib/keymapRegistry.ts).
        for ok in ["Mod+K", "Ctrl+Tab Mod+J Mod+PageDown", "F1 F2 F3 F4"] {
            assert!(is_valid_keymap_entry(ok), "should accept {ok:?}");
        }
        for bad in [
            " ",
            "  ",
            "Mod+K ",
            " Mod+K",
            "Mod+K  Mod+J",
            "Mod+K Mod-J",
            "Mod+K,Mod+J",
            "Mod+K\tMod+J",
            "F1 F2 F3 F4 F5",
            "Mod+J Mod+J",
            "Mod+Shift+J Shift+Mod+J",
        ] {
            assert!(!is_valid_keymap_entry(bad), "should reject {bad:?}");
        }
        let mut s = Settings::default();
        s.keymap.insert("tab.next".into(), "Ctrl+Tab Mod+J Mod+PageDown".into());
        s.keymap.insert("tab.previous".into(), "Ctrl+Shift+Tab Mod-K".into());
        assert_eq!(
            s.clamped().keymap,
            BTreeMap::from([("tab.next".to_string(), "Ctrl+Tab Mod+J Mod+PageDown".to_string())])
        );
    }

    #[test]
    fn an_empty_keymap_entry_means_no_shortcut_for_a_known_action() {
        // #432: "" is valid (an absent entry is the defaults), a string of spaces is not.
        assert!(is_valid_keymap_entry(""));
        assert!(!is_valid_keymap_entry(" "));
        let mut s = Settings::default();
        s.keymap.insert("tab.next".into(), "".into());
        s.keymap.insert("unknown.action".into(), "".into());
        s.keymap.insert("query.new".into(), " ".into());
        s.keymap.insert("editor.run".into(), "Mod+Shift+R".into());
        let c = s.clamped();
        assert_eq!(
            c.keymap,
            BTreeMap::from([
                ("editor.run".to_string(), "Mod+Shift+R".to_string()),
                ("tab.next".to_string(), "".to_string()),
            ])
        );
        // Kept by a save / load round trip, and counted by the cap like any entry.
        let dir = tempfile::tempdir().unwrap();
        save(&path(&dir), &c).unwrap();
        assert_eq!(load(&path(&dir)).keymap, c.keymap);
        let all: BTreeMap<String, String> =
            KEYMAP_ACTION_IDS.iter().map(|id| (id.to_string(), String::new())).collect();
        assert_eq!(clean_keymap(all.clone(), KEYMAP_MAX_ENTRIES).len(), KEYMAP_ACTION_IDS.len());
        assert_eq!(clean_keymap(all, 2).len(), 2);
    }

    #[test]
    fn keymap_keeps_at_most_the_cap() {
        let all: BTreeMap<String, String> = KEYMAP_ACTION_IDS
            .iter()
            .map(|id| (id.to_string(), "F5".to_string()))
            .collect();
        assert_eq!(clean_keymap(all.clone(), KEYMAP_MAX_ENTRIES).len(), KEYMAP_ACTION_IDS.len());
        assert_eq!(clean_keymap(all, 2).len(), 2);
        // Hundreds of junk entries cost nothing: none survive.
        let junk: BTreeMap<String, String> =
            (0..500).map(|i| (format!("x{i}"), "Mod+K".to_string())).collect();
        assert!(clean_keymap(junk, KEYMAP_MAX_ENTRIES).is_empty());
        assert!(KEYMAP_ACTION_IDS.len() <= KEYMAP_MAX_ENTRIES);
    }

    #[test]
    fn a_bad_keymap_never_fails_the_load() {
        let dir = tempfile::tempdir().unwrap();
        for (raw, kept) in [
            (r#"{"pageSize":100,"keymap":{"editor.run":"Mod+R","grid.commit":5}}"#, 1),
            (r#"{"pageSize":100,"keymap":{"editor.run":"Mod+R","nope":"Mod+N","query.new":"Mod-N"}}"#, 1),
            (r#"{"pageSize":100,"keymap":["editor.run"]}"#, 0),
            (r#"{"pageSize":100,"keymap":"Mod+K"}"#, 0),
            (r#"{"pageSize":100,"keymap":null}"#, 0),
        ] {
            std::fs::write(path(&dir), raw).unwrap();
            let s = load(&path(&dir));
            assert_eq!(s.page_size, 100, "{raw}");
            assert_eq!(s.keymap.len(), kept, "{raw}");
            if kept == 1 {
                assert_eq!(s.keymap["editor.run"], "Mod+R");
            }
        }
    }
}
