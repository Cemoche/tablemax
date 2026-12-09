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
    }
}

/// CSV-like files first (the dialog's default), then any file ("*" is "*" for the XDG
/// portal and "*.*" for GTK and Windows).
pub fn open_filters() -> &'static [DialogFilter] {
    &[("CSV files", &["csv", "tsv", "txt"]), ("All files", &["*"])]
}

/// Device names Windows reserves whatever the extension (`con.png` is the console).
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "com¹", "com²", "com³", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5",
    "lpt6", "lpt7", "lpt8", "lpt9", "lpt¹", "lpt²", "lpt³",
];

/// Characters that reorder, hide or break text, so that a name shown with them can read as
/// another one: every format character (Unicode category Cf: bidirectional controls,
/// zero-width characters, the byte order mark, tag characters…, as of Unicode 16), the line
/// and paragraph separators, and the Hangul fillers, which show as blanks.
fn is_invisible(c: char) -> bool {
    matches!(c,
        // Cf
        '\u{00AD}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}'
        | '\u{0890}'..='\u{0891}' | '\u{08E2}' | '\u{180E}' | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}' | '\u{E0020}'..='\u{E007F}'
        // Zl, Zp
        | '\u{2028}' | '\u{2029}'
        // Hangul fillers
        | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}')
}

/// The file name the save dialog proposes for `stem` (a table name, …): characters that
/// are not allowed in a file name on some system (`/ \ : * ? " < > |`, controls), invisible
/// characters ([`is_invisible`]), a leading dot (a hidden file) and a leading `-` become
/// `_`, a name Windows
/// reserves for a device gets a `_` in front, at most [`MAX_NAME_CHARS`] characters and
/// [`MAX_NAME_BYTES`] bytes, then the extension of `kind`, always (a stem `x.exe` gives
/// `x.exe.png`). An empty stem gives `export`. The result is one plain file name: no
/// separator, so never a path.
pub fn suggested_name(stem: &str, kind: SaveKind) -> String {
    let mut name = String::new();
    for c in stem.trim().chars().take(MAX_NAME_CHARS) {
        let c = if c.is_control() || is_invisible(c) || r#"/\:*?"<>|"#.contains(c) {
            '_'
        } else {
            c
        };
        if name.len() + c.len_utf8() > MAX_NAME_BYTES {
            break;
        }
        name.push(c);
    }
    // Not hidden, and not read as an option by a command line (`-rf.png`).
    if name.starts_with(['.', '-']) {
        name.replace_range(..1, "_");
    }
    let device = name.split('.').next().unwrap_or_default().trim_end().to_lowercase();
    if RESERVED_WINDOWS_NAMES.contains(&device.as_str()) {
        name.insert(0, '_');
    }
    if name.is_empty() {
        name.push_str("export");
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
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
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
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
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
        let long = "a".repeat(200);
        let name = suggested_name(&long, SaveKind::Json);
        assert_eq!(name, format!("{}.json", "a".repeat(MAX_NAME_CHARS)));
        // Bounded in bytes too: 120 two-byte characters would make the part file's name
        // (`.<name>.<8 hex>.tablemax-part`) longer than 255 bytes.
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
        assert_eq!(suggested_name("console", SaveKind::Png), "console.png");
        assert_eq!(suggested_name("auxiliary", SaveKind::Png), "auxiliary.png");
        // Invisible formatting: a right-to-left override would show `x\u{202E}gnp.exe`
        // as another name.
        assert_eq!(suggested_name("x\u{202E}gnp.exe", SaveKind::Png), "x_gnp.exe.png");
        assert_eq!(suggested_name("a\u{200B}b\u{FEFF}c\u{2066}d", SaveKind::Svg), "a_b_c_d.svg");
        for invisible in [
            '\u{3164}', '\u{115F}', '\u{FFA0}', '\u{E0041}', '\u{E0001}', '\u{E007F}',
            '\u{206A}', '\u{206F}', '\u{2028}', '\u{2029}', '\u{00AD}', '\u{0600}',
            '\u{13430}', '\u{1D173}',
        ] {
            let name = suggested_name(&format!("a{invisible}b"), SaveKind::Png);
            assert_eq!(name, "a_b.png", "U+{:04X}", u32::from(invisible));
        }
        // Not read as an option.
        assert_eq!(suggested_name("-rf", SaveKind::Png), "_rf.png");
        assert_eq!(suggested_name("--help", SaveKind::Svg), "_-help.svg");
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
                assert!(!name.starts_with(['.', '-']), "{stem:?} -> {name:?}");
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
