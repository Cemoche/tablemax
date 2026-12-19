//! The end-to-end update test's hook (`scripts/update-e2e.sh`, `.github/workflows/update-e2e.yml`).
//! Compiled into debug builds only (`#[cfg(debug_assertions)]` on the `mod` line): the release
//! workflow checks that the name of its variable is absent from the release binary.
//!
//! With `TABLEMAX_UPDATE_E2E=1` in the environment, at launch: `started <version>` is appended
//! to `<app_data_dir>/update-e2e.log`, then, whatever the update policy, one manual check,
//! the download and the install of what it finds, through the same [`UpdateManager`] and
//! install-mode decision as the app's commands, and the same restart as `update_install`.
//! Each outcome is a line of the same log (`up to date`, `installed <version>, restarting`,
//! `error: <message>`).
//!
//! The one difference with [`PluginSource`]: the test serves its feed on
//! `http://127.0.0.1:8765` (endpoint and public key given by the build's `--config` overlay,
//! never committed), so this source neither makes the client `https_only` nor requires the
//! package to be a TableMax release on GitHub (`package_url_allowed`). The signature check is
//! the plugin's own, unchanged: a feed signed by another key is refused.

use std::ffi::OsStr;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use super::{
    Available, CHECK_TIMEOUT, DOWNLOAD_TIMEOUT, STATE_FILE, UpdateEvent, UpdateManager, UpdateSource, available_of,
    current_install_mode, now_ms, plugin_error,
};
use crate::error::{AppError, AppResult, ErrorKind};

/// The variable that turns the hook on (value `1`).
pub const VAR: &str = "TABLEMAX_UPDATE_E2E";
/// The hook's log, in the app data directory.
pub const LOG_FILE: &str = "update-e2e.log";

/// The hook runs when `VAR` is exactly `1`.
pub fn asked(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

/// Appends one line to the log (best effort: the test reads the log, a failure is printed).
pub fn append(log: &Path, line: &str) {
    let written = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(e) = written {
        crate::stderr::notice(&format!("tablemax: could not write {}: {e}", log.display()));
    }
}

/// At launch (`lib.rs` setup): nothing unless `TABLEMAX_UPDATE_E2E=1`.
pub fn start_if_asked(app: &tauri::AppHandle, data_dir: &Path) {
    if !asked(std::env::var_os(VAR).as_deref()) {
        return;
    }
    let log = data_dir.join(LOG_FILE);
    let version = app.package_info().version.to_string();
    append(&log, &format!("started {version}"));
    let app = app.clone();
    let state_path = data_dir.join(STATE_FILE);
    tauri::async_runtime::spawn(async move {
        match update_now(&app, state_path, version).await {
            Ok(Some(new)) => {
                append(&log, &format!("installed {new}, restarting"));
                // As `commands::update_install`: the exit path, then the new AppImage.
                app.request_restart();
            }
            Ok(None) => append(&log, "up to date"),
            Err(e) => append(&log, &format!("error: {}", e.message)),
        }
    });
}

/// Check, download, install; the installed version, or `None` when there is nothing newer.
async fn update_now(app: &tauri::AppHandle, state_path: PathBuf, version: String) -> AppResult<Option<String>> {
    let manager = Arc::new(UpdateManager::new(
        Arc::new(LocalFeedSource { app: app.clone(), update: Mutex::new(None) }),
        state_path,
        version,
        current_install_mode(app),
    ));
    let Some(info) = manager.check(true, now_ms()).await? else {
        return Ok(None);
    };
    let last = Mutex::new(None);
    manager
        .download(|event| {
            if !matches!(event, UpdateEvent::Progress { .. }) {
                *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(event);
            }
        })
        .await?;
    match last.into_inner().unwrap_or_else(|e| e.into_inner()) {
        Some(UpdateEvent::Ready) => {}
        Some(UpdateEvent::Failed { error }) => return Err(error),
        other => {
            return Err(AppError::new(ErrorKind::Io, format!("the download ended without the package: {other:?}")));
        }
    }
    let installer = Arc::clone(&manager);
    tokio::task::spawn_blocking(move || installer.install(|| {})).await??;
    Ok(Some(info.version))
}

/// [`super::PluginSource`] without its `https_only` client and its package URL rule (module
/// docs): the plugin's check, download and install, signature checks included.
struct LocalFeedSource {
    app: tauri::AppHandle,
    update: Mutex<Option<tauri_plugin_updater::Update>>,
}

impl LocalFeedSource {
    fn last(&self) -> AppResult<tauri_plugin_updater::Update> {
        self.update
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "No update was found: check for updates first."))
    }
}

#[async_trait]
impl UpdateSource for LocalFeedSource {
    async fn check(&self) -> AppResult<Option<Available>> {
        use tauri_plugin_updater::UpdaterExt;
        let updater = self.app.updater_builder().timeout(CHECK_TIMEOUT).build().map_err(plugin_error)?;
        let found = tokio::time::timeout(CHECK_TIMEOUT + Duration::from_secs(5), updater.check())
            .await
            .map_err(|_| AppError::new(ErrorKind::Connection, "The update server did not answer in time."))?
            .map_err(plugin_error)?;
        let available = found.as_ref().map(available_of);
        *self.update.lock().unwrap_or_else(|e| e.into_inner()) = found;
        Ok(available)
    }

    async fn download(&self, progress: &(dyn Fn(u64, Option<u64>) + Sync)) -> AppResult<Vec<u8>> {
        let mut update = self.last()?;
        update.timeout = Some(DOWNLOAD_TIMEOUT);
        let mut downloaded = 0u64;
        update
            .download(
                |n, total| {
                    downloaded = downloaded.saturating_add(n as u64);
                    progress(downloaded, total);
                },
                || {},
            )
            .await
            .map_err(plugin_error)
    }

    fn install(&self, bytes: &[u8]) -> AppResult<()> {
        self.last()?.install(bytes).map_err(plugin_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_runs_only_when_the_variable_is_1() {
        assert!(asked(Some(OsStr::new("1"))));
        for value in [None, Some(""), Some("0"), Some("true"), Some("1 "), Some("yes")] {
            assert!(!asked(value.map(OsStr::new)), "{value:?}");
        }
    }

    #[test]
    fn log_lines_are_appended() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join(LOG_FILE);
        append(&log, "started 0.0.1");
        append(&log, "error: no");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "started 0.0.1\nerror: no\n");
    }
}
