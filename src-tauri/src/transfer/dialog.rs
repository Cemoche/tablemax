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

/// What an export writes, for the save dialog's filter and the suggested extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKind {
    Csv,
    /// CSV with a tab delimiter.
    Tsv,
    Json,
    Sql,
}

impl SaveKind {
    pub fn extension(self) -> &'static str {
        match self {
            SaveKind::Csv => "csv",
            SaveKind::Tsv => "tsv",
            SaveKind::Json => "json",
            SaveKind::Sql => "sql",
        }
    }
}

pub fn save_filters(kind: SaveKind) -> &'static [DialogFilter] {
    match kind {
        SaveKind::Csv => &[("CSV files", &["csv"])],
        SaveKind::Tsv => &[("TSV files", &["tsv"])],
        SaveKind::Json => &[("JSON files", &["json"])],
        SaveKind::Sql => &[("SQL files", &["sql"])],
    }
}

/// CSV-like files first (the dialog's default), then any file ("*" is "*" for the XDG
/// portal and "*.*" for GTK and Windows).
pub fn open_filters() -> &'static [DialogFilter] {
    &[("CSV files", &["csv", "tsv", "txt"]), ("All files", &["*"])]
}

/// The file name the save dialog proposes for `stem` (a table name, …): characters that
/// are not allowed in a file name on some system (`/ \ : * ? " < > |`, controls) and a
/// leading dot (a hidden file) become `_`, at most [`MAX_NAME_CHARS`] characters, then the
/// extension of `kind`. An empty stem gives `export`.
pub fn suggested_name(stem: &str, kind: SaveKind) -> String {
    let mut name: String = stem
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
    if name.starts_with('.') {
        name.replace_range(..1, "_");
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
    let mut dialog = file_dialog(app);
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
        let long = "é".repeat(200);
        let name = suggested_name(&long, SaveKind::Json);
        assert_eq!(name, format!("{}.json", "é".repeat(MAX_NAME_CHARS)));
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
        for k in [SaveKind::Csv, SaveKind::Tsv, SaveKind::Json, SaveKind::Sql] {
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
