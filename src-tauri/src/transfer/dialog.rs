//! Native save and open dialogs for transfers, opened from Rust like `commands::file_pick`:
//! the webview has no dialog or fs permission, and the chosen path stays in the backend.

use std::path::PathBuf;

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{DialogExt, FileDialogBuilder, FilePath};

use crate::error::{AppError, AppResult, ErrorKind};

/// A dialog filter: its name and the extensions it shows (`"*"`: any file).
pub type DialogFilter = (&'static str, &'static [&'static str]);

/// Longest file name stem [`suggested_name`] proposes, in characters.
pub const MAX_NAME_CHARS: usize = 120;
/// Longest file name stem [`suggested_name`] proposes, in UTF-8 bytes: the hidden part file
/// (`.<stem>.<ext>.<8 hex>.tablemax-part`, `file::part_path`) still fits the 255-byte name
/// limit of common file systems.
pub const MAX_NAME_BYTES: usize = 200;

/// What an export writes, for the save dialog's filter and the suggested extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKind {
    Csv,
    /// CSV with a tab delimiter.
    Tsv,
    Json,
    Sql,
    /// A diagram image (`transfer::image`).
    Png,
    Svg,
    /// A database backup (`backup`): `pg_dump`'s custom archive.
    Dump,
    /// A gzipped plain SQL backup.
    SqlGz,
    /// A copy of a SQLite database.
    Sqlite,
}

impl SaveKind {
    pub fn extension(self) -> &'static str {
        match self {
            SaveKind::Csv => "csv",
            SaveKind::Tsv => "tsv",
            SaveKind::Json => "json",
            SaveKind::Sql => "sql",
            SaveKind::Png => "png",
            SaveKind::Svg => "svg",
            SaveKind::Dump => "dump",
            SaveKind::SqlGz => "sql.gz",
            SaveKind::Sqlite => "sqlite",
        }
    }
}

pub fn save_filters(kind: SaveKind) -> &'static [DialogFilter] {
    match kind {
        SaveKind::Csv => &[("CSV files", &["csv"])],
        SaveKind::Tsv => &[("TSV files", &["tsv"])],
        SaveKind::Json => &[("JSON files", &["json"])],
        SaveKind::Sql => &[("SQL files", &["sql"])],
        SaveKind::Png => &[("PNG images", &["png"])],
        SaveKind::Svg => &[("SVG images", &["svg"])],
        SaveKind::Dump => &[("PostgreSQL archives", &["dump"])],
        SaveKind::SqlGz => &[("Gzipped SQL files", &["sql.gz"])],
        SaveKind::Sqlite => &[("SQLite databases", &["sqlite", "db"])],
    }
}

/// CSV-like files first (the dialog's default), then any file ("*" is "*" for the XDG
/// portal and "*.*" for GTK and Windows).
pub fn open_filters() -> &'static [DialogFilter] {
    &[("CSV files", &["csv", "tsv", "txt"]), ("All files", &["*"])]
}

/// Names Windows keeps for devices, whatever their extension (`CON.csv` is the console).
/// Windows also reserves the superscript forms (`COM¹`, `LPT³`…) and, in Microsoft's naming
/// rules, `COM0` and `LPT0`; `CONIN$` and `CONOUT$` are the console's handles, kept out as a
/// conservative choice.
const WINDOWS_DEVICES: [&str; 32] = [
    "CON", "PRN", "AUX", "NUL", "COM0", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
    "COM8", "COM9", "LPT0", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
    "LPT9", "COM¹", "COM²", "COM³", "LPT¹", "LPT²", "LPT³", "CONIN$", "CONOUT$",
];

/// The file name the save dialog proposes for `stem` (a table name, …): characters that
/// are not allowed in a file name on some system (`/ \ : * ? " < > |`, controls) and a
/// leading dot (a hidden file) become `_`; format characters (bidirectional overrides such
/// as U+202E, which would show the name in another order, zero-width characters) are left
/// out; a name Windows keeps for a device (`CON`, `NUL`, `COM0`…`COM9`, `LPT0`…`LPT9`, `CONIN$`, `CONOUT$`, also before a
/// dot) gets a leading `_`. At most [`MAX_NAME_CHARS`] characters and [`MAX_NAME_BYTES`]
/// bytes, then the extension of `kind`. An empty stem gives `export`.
pub fn suggested_name(stem: &str, kind: SaveKind) -> String {
    let mut name: String = stem
        .chars()
        .filter(|&c| c.is_control() || !crate::driver::ddl::fragment::is_control_or_format(c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // The hidden part file of an export (`file::part_path`) must fit the 255-byte name limit
    // of common file systems too, and 120 characters can be 480 bytes.
    while name.len() > MAX_NAME_BYTES {
        name.pop();
    }
    if name.starts_with('.') {
        name.replace_range(..1, "_");
    }
    if name.is_empty() {
        name.push_str("export");
    }
    let device = name.split('.').next().unwrap_or("").trim_end();
    if WINDOWS_DEVICES.iter().any(|d| d.eq_ignore_ascii_case(device)) {
        name.insert(0, '_');
    }
    format!("{name}.{}", kind.extension())
}

/// A dialog attached to the main window (stays above it, modal where the system can).
fn file_dialog(app: &AppHandle) -> FileDialogBuilder<tauri::Wry> {
    let dialog = app.dialog().file();
    match app.get_webview_window("main") {
        Some(main) => dialog.set_parent(&main),
        None => dialog,
    }
}

fn into_path(picked: Option<FilePath>) -> AppResult<Option<PathBuf>> {
    picked
        .map(|p| {
            p.into_path()
                .map_err(|e| AppError::new(ErrorKind::Io, format!("unusable file path: {e}")))
        })
        .transpose()
}

/// The native save dialog, run off the async threads, proposing [`suggested_name`]. The
/// dialog itself asks before replacing an existing file. `None` when cancelled.
pub async fn pick_save(app: &AppHandle, stem: &str, kind: SaveKind) -> AppResult<Option<PathBuf>> {
    save_dialog(file_dialog(app), stem, kind).await
}

/// [`pick_save`] attached to `window`, the window the command was called from (with several
/// windows, the dialog must not open over another one).
pub async fn pick_save_over(
    window: &tauri::Window,
    stem: &str,
    kind: SaveKind,
) -> AppResult<Option<PathBuf>> {
    save_dialog(window.dialog().file().set_parent(window), stem, kind).await
}

async fn save_dialog(
    mut dialog: FileDialogBuilder<tauri::Wry>,
    stem: &str,
    kind: SaveKind,
) -> AppResult<Option<PathBuf>> {
    for (name, extensions) in save_filters(kind) {
        dialog = dialog.add_filter(*name, extensions);
    }
    let dialog = dialog.set_file_name(suggested_name(stem, kind));
    let picked = tokio::task::spawn_blocking(move || dialog.blocking_save_file())
        .await
        .map_err(AppError::from)?;
    into_path(picked)
}

/// The native open dialog for a file to import, run off the async threads. `None` when
/// cancelled.
pub async fn pick_open(app: &AppHandle) -> AppResult<Option<PathBuf>> {
    let mut dialog = file_dialog(app);
    for (name, extensions) in open_filters() {
        dialog = dialog.add_filter(*name, extensions);
    }
    let picked = tokio::task::spawn_blocking(move || dialog.blocking_pick_file())
        .await
        .map_err(AppError::from)?;
    into_path(picked)
}

/// The native folder dialog (a folder of backup tools), attached to `window` (the one the
/// command came from), run off the async threads. `None` when cancelled.
pub async fn pick_folder(window: &tauri::Window) -> AppResult<Option<PathBuf>> {
    let dialog = window.dialog().file().set_parent(window);
    let picked = tokio::task::spawn_blocking(move || dialog.blocking_pick_folder())
        .await
        .map_err(AppError::from)?;
    into_path(picked)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn suggested_name_is_safe() {
        assert_eq!(suggested_name("items", SaveKind::Csv), "items.csv");
        assert_eq!(
            suggested_name(r#"a/b\c:d*e?f"g<h>i|j"#, SaveKind::Json),
            "a_b_c_d_e_f_g_h_i_j.json"
        );
        assert_eq!(suggested_name("tab\there\nline\u{7f}", SaveKind::Sql), "tab_here_line_.sql");
        assert_eq!(suggested_name(".hidden", SaveKind::Tsv), "_hidden.tsv");
        assert_eq!(suggested_name("..", SaveKind::Csv), "_..csv");
        assert_eq!(suggested_name("", SaveKind::Csv), "export.csv");
        assert_eq!(suggested_name("  ", SaveKind::Csv), "export.csv");
        assert_eq!(suggested_name("Café été", SaveKind::Csv), "Café été.csv");
        // Format characters are left out: the name shows in the order it is written.
        assert_eq!(
            suggested_name("invoice\u{202E}vsc.exe", SaveKind::Csv),
            "invoicevsc.exe.csv"
        );
        assert_eq!(suggested_name("a\u{200B}b\u{FEFF}\u{2066}c", SaveKind::Json), "abc.json");
        assert_eq!(suggested_name("\u{202E}", SaveKind::Csv), "export.csv");
        // Windows device names, with or without an extension, in any case.
        for device in ["CON", "con", "Nul", "PRN", "AUX", "COM1", "com9", "LPT1", "lpt9"] {
            assert_eq!(
                suggested_name(device, SaveKind::Csv),
                format!("_{device}.csv")
            );
            assert_eq!(
                suggested_name(&format!("{device}.backup"), SaveKind::Sql),
                format!("_{device}.backup.sql")
            );
        }
        for device in ["COM0", "lpt0", "CONIN$", "conout$"] {
            assert_eq!(
                suggested_name(device, SaveKind::Csv),
                format!("_{device}.csv")
            );
        }
        assert_eq!(suggested_name("COM0.x", SaveKind::Csv), "_COM0.x.csv");
        assert_eq!(suggested_name("CONSOLE", SaveKind::Csv), "CONSOLE.csv");
        assert_eq!(suggested_name("COM10", SaveKind::Csv), "COM10.csv");
        let long = "é".repeat(200);
        let name = suggested_name(&long, SaveKind::Json);
        assert_eq!(name, format!("{}.json", "é".repeat(MAX_NAME_BYTES / 2)));
        let wide = "😀".repeat(100);
        let name = suggested_name(&wide, SaveKind::Png);
        assert_eq!(name, format!("{}.png", "😀".repeat(MAX_NAME_BYTES / 4)));
        let part = crate::transfer::file::part_path(Path::new(&format!("/d/{name}"))).unwrap();
        assert!(part.file_name().unwrap().len() <= 255, "{}", part.display());
    }

    #[test]
    fn suggested_name_is_one_plain_file_name() {
        // Reserved device names on Windows, whatever the case or the extension.
        assert_eq!(suggested_name("con", SaveKind::Png), "_con.png");
        assert_eq!(suggested_name("CON.txt", SaveKind::Svg), "_CON.txt.svg");
        assert_eq!(suggested_name("Lpt1 ", SaveKind::Png), "_Lpt1.png");
        assert_eq!(suggested_name("nul.x", SaveKind::Png), "_nul.x.png");
        assert_eq!(suggested_name("com¹", SaveKind::Png), "_com¹.png");
        for device in ["COM¹", "com²", "Lpt³", "LPT¹"] {
            assert_eq!(suggested_name(device, SaveKind::Png), format!("_{device}.png"));
        }
        assert_eq!(suggested_name("console", SaveKind::Png), "console.png");
        assert_eq!(suggested_name("auxiliary", SaveKind::Png), "auxiliary.png");
        // Invisible formatting: a right-to-left override would show `x\u{202E}gnp.exe`
        // as another name.
        assert_eq!(suggested_name("x\u{202E}gnp.exe", SaveKind::Png), "xgnp.exe.png");
        assert_eq!(suggested_name("a\u{200B}b\u{FEFF}c\u{2066}d", SaveKind::Svg), "abcd.svg");
        for invisible in [
            '\u{E0041}', '\u{E0001}', '\u{E007F}',
            '\u{206A}', '\u{206F}', '\u{2028}', '\u{2029}', '\u{00AD}', '\u{0600}',
            '\u{13430}', '\u{1D173}',
        ] {
            let name = suggested_name(&format!("a{invisible}b"), SaveKind::Png);
            assert_eq!(name, "ab.png", "U+{:04X}", u32::from(invisible));
        }
        // A leading `-` is harmless in a save dialog: kept.
        assert_eq!(suggested_name("-rf", SaveKind::Png), "-rf.png");
        assert_eq!(suggested_name("a-b", SaveKind::Svg), "a-b.svg");
        // The extension of the kind is always added: never `.exe`, `.desktop`, `.html`, nor
        // an extension that lies about the content.
        assert_eq!(suggested_name("x.svg", SaveKind::Png), "x.svg.png");
        assert_eq!(suggested_name("run.exe", SaveKind::Svg), "run.exe.svg");
        assert_eq!(suggested_name("app.desktop", SaveKind::Png), "app.desktop.png");
        assert_eq!(suggested_name("page.html", SaveKind::Svg), "page.html.svg");
        for stem in [
            "public/../x",
            "..\\..\\windows\\x",
            "/etc/passwd",
            "C:\\x",
            "\\\\server\\share",
            "..",
            ".",
            "a\0b",
            "~/x",
            "-x",
        ] {
            for kind in [SaveKind::Png, SaveKind::Svg] {
                let name = suggested_name(stem, kind);
                let path = Path::new(&name);
                assert_eq!(path.components().count(), 1, "{stem:?} -> {name:?}");
                assert!(
                    matches!(path.components().next(), Some(std::path::Component::Normal(_))),
                    "{stem:?} -> {name:?}"
                );
                assert!(!name.contains(['/', '\\', '\0', ':']), "{stem:?} -> {name:?}");
                assert!(!name.starts_with('.'), "{stem:?} -> {name:?}");
                assert!(name.ends_with(&format!(".{}", kind.extension())), "{name}");
            }
        }
    }

    #[test]
    fn save_filters_for_png_and_svg() {
        assert_eq!(save_filters(SaveKind::Png).to_vec(), vec![("PNG images", &["png"][..])]);
        assert_eq!(save_filters(SaveKind::Svg).to_vec(), vec![("SVG images", &["svg"][..])]);
        assert_eq!(suggested_name("shop-diagram", SaveKind::Png), "shop-diagram.png");
        assert_eq!(suggested_name("orders-neighbours", SaveKind::Svg), "orders-neighbours.svg");
    }

    /// The backup files (backup plan Task 6): `<base>-<stamp>.<ext>`.
    #[test]
    fn backup_names_and_filters() {
        assert_eq!(suggested_name("shop-20261220-101500", SaveKind::Dump), "shop-20261220-101500.dump");
        assert_eq!(suggested_name("shop-20261220-101500", SaveKind::SqlGz), "shop-20261220-101500.sql.gz");
        assert_eq!(suggested_name("app-20261220-101500", SaveKind::Sqlite), "app-20261220-101500.sqlite");
        assert_eq!(save_filters(SaveKind::SqlGz)[0].1, &["sql.gz"][..]);
    }

    #[test]
    fn save_filters_per_kind() {
        let exts = |k| {
            save_filters(k)
                .iter()
                .map(|(_, e)| e.to_vec())
                .collect::<Vec<_>>()
        };
        assert_eq!(exts(SaveKind::Csv), vec![vec!["csv"]]);
        assert_eq!(exts(SaveKind::Tsv), vec![vec!["tsv"]]);
        assert_eq!(exts(SaveKind::Json), vec![vec!["json"]]);
        assert_eq!(exts(SaveKind::Sql), vec![vec!["sql"]]);
        let all = [
            SaveKind::Csv,
            SaveKind::Tsv,
            SaveKind::Json,
            SaveKind::Sql,
            SaveKind::Png,
            SaveKind::Svg,
            SaveKind::Dump,
            SaveKind::SqlGz,
            SaveKind::Sqlite,
        ];
        for k in all {
            // The proposed name matches the dialog's filter.
            assert_eq!(save_filters(k)[0].1[0], k.extension());
        }
        assert_eq!(
            open_filters().to_vec(),
            vec![
                ("CSV files", &["csv", "tsv", "txt"][..]),
                ("All files", &["*"][..]),
            ]
        );
    }
}
