//! File transfers: export of rows to a file and import of a file into a table.
//!
//! The files are read and written by Rust only. The webview never sends a path: the save
//! and open dialogs are opened from Rust ([`dialog`]), the path of a file to import stays
//! here behind an opaque id ([`jobs::Transfers::remember_pick`]), and no Tauri permission
//! is granted for it (`capabilities/default.json` stays `core:default`).
//!
//! A transfer runs as a job ([`jobs`]): at most [`MAX_JOBS_PER_WORKSPACE`] per workspace,
//! cancellable (`transfer_cancel`, workspace close, app exit), reporting
//! [`TransferEvent`]s — `progress` at most every [`PROGRESS_EVERY`], then exactly one
//! final event (`finished`, `failed` or `cancelled`). An export writes a hidden part file
//! next to the chosen one and renames it only once complete ([`file`]). A database backup
//! (`crate::backup`) is a job of the same registry (`JobKind::Backup`) and adds a `step` to
//! its progress and the tool's `log` to its final event.

pub mod csv_in;
pub mod ddl;
pub mod dialog;
pub mod documents;
pub mod export;
pub mod file;
pub mod formats;
pub mod image;
pub mod import;
pub mod infer;
pub mod jobs;
pub mod ledger;

use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;

use crate::error::AppError;

/// Transfers running at the same time in one workspace.
pub const MAX_JOBS_PER_WORKSPACE: usize = 4;
/// Shortest interval between two `progress` events of a job.
pub const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// What a running transfer reports (`on_event` channel of the start commands). Counts
/// only: no value, no secret.
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TransferEvent {
    /// `bytes`: written (export, backup) or read (import); `total_bytes`: the file size when
    /// known (import, a SQLite backup, a backup's compression). `step`: what a backup is
    /// doing ("Compressing"…; a new step may start its byte count again); never sent by an
    /// export or an import.
    Progress {
        rows: u64,
        bytes: u64,
        total_bytes: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        step: Option<String>,
    },
    /// `notes`: things the user should know about a complete transfer. `log`: a backup's
    /// tool log (last stderr lines, password scrubbed); absent when empty.
    Finished {
        rows: u64,
        bytes: u64,
        notes: Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        log: Vec<String>,
    },
    /// `line`: the file line the failure is about (import), 1 = the first line. `log`: as
    /// in `Finished`.
    Failed {
        rows: u64,
        line: Option<u64>,
        error: AppError,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        log: Vec<String>,
    },
    Cancelled {
        rows: u64,
    },
}

/// A started transfer: its job id (for `transfer_cancel`) and the file it writes or reads
/// (shown to the user, never sent back by the frontend).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TransferStart {
    pub job_id: String,
    pub file_name: String,
    pub path: String,
}

/// Where a job sends its events (a Tauri channel in the app, a collector in tests).
pub type EventSink = Arc<dyn Fn(TransferEvent) + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn transfer_event_serde_shape() {
        let j = |e: TransferEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            j(TransferEvent::Failed {
                rows: 3,
                line: Some(7),
                error: AppError::new(ErrorKind::Query, "bad value"),
                log: vec![],
            }),
            serde_json::json!({"event": "failed", "data": {"rows": 3, "line": 7,
                "error": {"kind": "query", "message": "bad value"}}})
        );
        assert_eq!(
            j(TransferEvent::Progress {
                rows: 256,
                bytes: 65536,
                total_bytes: None,
                step: None,
            }),
            serde_json::json!({"event": "progress",
                "data": {"rows": 256, "bytes": 65536, "totalBytes": null}})
        );
        assert_eq!(
            j(TransferEvent::Finished {
                rows: 2,
                bytes: 10,
                notes: vec!["1 selected row no longer exists".into()],
                log: vec![],
            }),
            serde_json::json!({"event": "finished", "data": {"rows": 2, "bytes": 10,
                "notes": ["1 selected row no longer exists"]}})
        );
        assert_eq!(
            j(TransferEvent::Cancelled { rows: 0 }),
            serde_json::json!({"event": "cancelled", "data": {"rows": 0}})
        );
        // A backup's step and tool log: absent when empty (export and import unchanged
        // above), present otherwise.
        assert_eq!(
            j(TransferEvent::Progress {
                rows: 0,
                bytes: 4096,
                total_bytes: Some(8192),
                step: Some("Compressing".into()),
            }),
            serde_json::json!({"event": "progress", "data": {"rows": 0, "bytes": 4096,
                "totalBytes": 8192, "step": "Compressing"}})
        );
        assert_eq!(
            j(TransferEvent::Finished {
                rows: 0,
                bytes: 10,
                notes: vec![],
                log: vec!["pg_dump: dumping contents of table \"public.t\"".into()],
            }),
            serde_json::json!({"event": "finished", "data": {"rows": 0, "bytes": 10,
                "notes": [], "log": ["pg_dump: dumping contents of table \"public.t\""]}})
        );
        assert_eq!(
            j(TransferEvent::Failed {
                rows: 0,
                line: None,
                error: AppError::new(ErrorKind::Auth, "password refused"),
                log: vec!["a".into(), "b".into()],
            }),
            serde_json::json!({"event": "failed", "data": {"rows": 0, "line": null,
                "error": {"kind": "auth", "message": "password refused"}, "log": ["a", "b"]}})
        );
        assert_eq!(
            serde_json::to_value(TransferStart {
                job_id: "j".into(),
                file_name: "items.csv".into(),
                path: "/home/u/items.csv".into(),
            })
            .unwrap(),
            serde_json::json!({"jobId": "j", "fileName": "items.csv", "path": "/home/u/items.csv"})
        );
    }

    /// Files are picked from Rust: the webview gets no dialog or fs permission. Tauri
    /// loads every file of `capabilities/` and any capability inline in
    /// `tauri.conf.json`, so all three are pinned.
    #[test]
    fn capabilities_stay_core_default() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities");
        let mut files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        files.sort();
        assert_eq!(files, vec!["default.json"], "one capability file only");
        let caps: serde_json::Value =
            serde_json::from_str(include_str!("../../capabilities/default.json")).unwrap();
        assert_eq!(
            caps,
            serde_json::json!({
                "$schema": "../gen/schemas/desktop-schema.json",
                "identifier": "default",
                "description": "Capability for the main window",
                "windows": ["main"],
                "permissions": ["core:default"]
            }),
            "no other permission, window, webview, platform or remote URL"
        );
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let security = &conf["app"]["security"];
        assert!(
            security.get("capabilities").is_none(),
            "no capability declared in tauri.conf.json: {security}"
        );
    }
}
