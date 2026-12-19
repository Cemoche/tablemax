//! Updates: when TableMax looks for a new version, how it downloads it and when it may
//! install it (spec `2026-12-08-tablemax-distribution-design.md` §3 D and §6).
//!
//! - **Policy** (`settings::UpdateCheck`): `Ask` (the default) and `Off` never check on their
//!   own; `Auto` checks at most once a day (`auto_check_due`), 15 s after the launch and then
//!   every hour ([`run_auto_checks`]). A manual check is the user's action and works under
//!   every policy. Under `Ask`, the interface asks once from the second launch on
//!   (`should_ask`, launches counted in `updates.json`).
//! - **What goes out**: only the plugin's `GET` of the public manifest (the one endpoint of
//!   `tauri.conf.json`, the same URL for everyone, no identifier, no version in it), then,
//!   when the user installs, the `GET` of the package the manifest names. Nothing else.
//! - **Integrity**: the plugin (`tauri-plugin-updater`, called from Rust only: the webview
//!   has no `updater:*` permission) verifies the package's minisign signature against the
//!   public key compiled into the app at the end of `Update::download`, and again in
//!   `Update::install`; no path here installs bytes another way. A download is bounded in
//!   size ([`MAX_DOWNLOAD_BYTES`]) and time ([`DOWNLOAD_TIMEOUT`]) and cancellable.
//! - **Install**: only a downloaded package, only for an install that can replace itself
//!   ([`InstallMode::InPlace`]: AppImage, NSIS, a macOS app outside a disk image or App
//!   Translocation). Nothing here restarts the app on its own: `commands::update_install`
//!   restarts after the user asked for the install (the page warns about pending work and
//!   flushes its session first).
//!
//! State kept between launches: `<app_data_dir>/updates.json` ([`UpdateState`]), written
//! atomically and owner-only like `settings.json`; a file that does not read gives the
//! defaults.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tauri::utils::config::BundleType;
use tokio::sync::Notify;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::settings::{self, UpdateCheck};

/// The end-to-end update test's hook: debug builds only, never in a release binary.
#[cfg(debug_assertions)]
pub mod e2e;

/// The one manifest the app reads (`plugins.updater.endpoints` in `tauri.conf.json`): the
/// release `update-feed`, which every release updates, beta or stable (GitHub's
/// `releases/latest/` never serves a pre-release). Its tag is not a `v*` tag: the manifest is
/// trusted for nothing but the version it announces; the packages are pinned by
/// `package_url_allowed` and signed (`requireSignedVersion`).
pub const ENDPOINT: &str = "https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json";
/// Every package the app downloads sits under this, plus `<announced version>/<file name>`
/// (`package_url_allowed`).
pub const PACKAGE_URL_PREFIX: &str = "https://github.com/Cemoche/tablemax/releases/download/v";
/// Where a `.deb` install is sent to download the new package (`DownloadPage`), plus `v<version>`.
pub const RELEASE_PAGE: &str = "https://github.com/Cemoche/tablemax/releases/tag/v";
/// The state file, in the app data directory (`private_fs::PRIVATE_FILES`).
pub const STATE_FILE: &str = "updates.json";
/// An automatic check is due once the last one is this old.
pub const AUTO_CHECK_INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
/// The first automatic check waits this long after the launch…
pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(15);
/// …then whether one is due is looked at this often.
pub const RECHECK_EVERY: Duration = Duration::from_secs(60 * 60);
/// The manifest request's time bound.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// A package larger than this is refused while it downloads (the released ones are about
/// 10 MB for Windows, 25 MB for macOS and 91 MB for the AppImage).
pub const MAX_DOWNLOAD_BYTES: u64 = 200 * 1024 * 1024;
/// The whole download's time bound (91 MB at about 50 KB/s).
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Release notes are cut to this many characters (shown as plain text).
pub const NOTES_MAX_CHARS: usize = 20_000;
/// A progress event at most every this many bytes (and at the last one).
pub const PROGRESS_STEP: u64 = 256 * 1024;
/// Longest version kept as "skipped".
const VERSION_MAX_LEN: usize = 64;

// ---- State between launches ----

/// `<app_data_dir>/updates.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateState {
    /// Launches counted so far (saturating); the question comes from the second one.
    pub launches: u32,
    /// When the last check succeeded, in ms since the Unix epoch.
    pub last_check: Option<i64>,
    /// When the last check was made, failed or not: an automatic check waits a day after it
    /// too, so a manifest that cannot be read is not asked for every hour.
    pub last_attempt: Option<i64>,
    /// The version the user chose to skip: an automatic check does not announce it.
    pub skipped: Option<String>,
}

/// Reads the state; a missing, unreadable or invalid file gives the defaults, and a skipped
/// version that is not a version is dropped.
pub fn load_state(path: &Path) -> UpdateState {
    // An object only: serde would also read a struct from an array (`[1, 2]`).
    let mut state: UpdateState = settings::read_small_file(path)
        .and_then(|bytes| match serde_json::from_slice(&bytes) {
            Ok(object @ serde_json::Value::Object(_)) => serde_json::from_value(object).ok(),
            _ => None,
        })
        .unwrap_or_default();
    if state.skipped.as_deref().is_some_and(|v| !is_version(v)) {
        state.skipped = None;
    }
    state
}

/// Writes the state atomically and owner-only (`settings::write_small_file`).
pub fn save_state(path: &Path, state: &UpdateState) -> AppResult<()> {
    let json = serde_json::to_vec_pretty(state).map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
    settings::write_small_file(path, &json).map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
}

/// At startup: one more launch in the state file. Best effort: a failure is logged.
pub fn record_launch(path: &Path) -> UpdateState {
    let mut state = load_state(path);
    state.launches = state.launches.saturating_add(1);
    if let Err(e) = save_state(path, &state) {
        crate::stderr::notice(&format!("tablemax: could not record the launch in {STATE_FILE}: {}", e.message));
    }
    state
}

/// `text` is a semantic version (`0.3.0`, `0.3.0-beta.1`), short enough to keep.
fn is_version(text: &str) -> bool {
    text.len() <= VERSION_MAX_LEN && semver::Version::parse(text).is_ok()
}

/// Milliseconds since the Unix epoch, now.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

// ---- Policy ----

/// An automatic check is due: the policy is `Auto` and the last check is a day old, missing,
/// or in the future (the clock went back).
pub fn auto_check_due(policy: UpdateCheck, last_check: Option<i64>, now: i64) -> bool {
    policy == UpdateCheck::Auto
        && last_check.is_none_or(|t| t > now || now.saturating_sub(t) >= AUTO_CHECK_INTERVAL_MS)
}

/// The interface asks whether to check automatically: the policy is still `Ask` and this is
/// the second launch or a later one.
pub fn should_ask(policy: UpdateCheck, launches: u32) -> bool {
    policy == UpdateCheck::Ask && launches >= 2
}

// ---- What this install can do with an update ----

/// What the interface offers for an update, from how TableMax was installed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InstallMode {
    /// The update replaces this install (AppImage, NSIS, macOS app).
    InPlace,
    /// The package manager owns this install (`.deb`): the interface gives the release page.
    DownloadPage { url: String },
    /// This copy cannot update itself; `reason` says why.
    Unsupported { reason: String },
}

pub const REASON_DEVELOPMENT: &str = "This is a development build: it does not update itself.";
pub const REASON_MOVE_TO_APPLICATIONS: &str =
    "Move TableMax to the Applications folder to update it (it runs from a disk image or a quarantined location).";
pub const REASON_APPIMAGE: &str =
    "TableMax cannot replace its AppImage: the file or its folder is not writable.";
pub const REASON_PACKAGE: &str = "This package type does not update itself: download the new version from the releases page.";
pub const REASON_VERSION: &str = "The announced version is not valid.";

/// How an install of `bundle` (`tauri::utils::platform::bundle_type`), running `exe`, can take
/// `version`: an AppImage whose file (`$APPIMAGE`) can be replaced, an NSIS install, or a
/// macOS app outside `/Volumes/` and App Translocation update in place; a `.deb` gets the
/// release page of `version` (only when it is a semantic version); a development build (no
/// bundle type), an `.rpm` or an MSI cannot update.
pub fn install_mode(bundle: Option<BundleType>, exe: &Path, appimage: Option<&Path>, version: &str) -> InstallMode {
    let unsupported = |reason: &str| InstallMode::Unsupported { reason: reason.to_owned() };
    match bundle {
        Some(BundleType::Nsis) => InstallMode::InPlace,
        Some(BundleType::AppImage) => match appimage {
            Some(path) if appimage_replaceable(path) => InstallMode::InPlace,
            _ => unsupported(REASON_APPIMAGE),
        },
        Some(BundleType::App | BundleType::Dmg) => macos_app_mode(exe),
        Some(BundleType::Deb) if is_version(version) => InstallMode::DownloadPage {
            url: format!("{RELEASE_PAGE}{version}"),
        },
        Some(BundleType::Deb) => unsupported(REASON_VERSION),
        Some(BundleType::Rpm | BundleType::Msi) => unsupported(REASON_PACKAGE),
        None => unsupported(REASON_DEVELOPMENT),
    }
}

/// A macOS app updates in place only from inside a `.app` bundle that is neither on a mounted
/// disk image (`/Volumes/`) nor translocated (`/AppTranslocation/`: a quarantined app run
/// from where it was downloaded, on a read-only mount). Outside a bundle: a development build.
fn macos_app_mode(exe: &Path) -> InstallMode {
    let text = exe.to_string_lossy();
    let in_bundle = exe
        .ancestors()
        .any(|p| p.extension().is_some_and(|e| e == "app"))
        && text.contains(".app/Contents/MacOS/");
    if !in_bundle {
        return InstallMode::Unsupported { reason: REASON_DEVELOPMENT.to_owned() };
    }
    if text.starts_with("/Volumes/") || text.contains("/AppTranslocation/") {
        return InstallMode::Unsupported { reason: REASON_MOVE_TO_APPLICATIONS.to_owned() };
    }
    InstallMode::InPlace
}

/// The plugin replaces an AppImage by renaming it aside and writing the new one at its name:
/// the file must be a regular file and its folder writable. (Asking the running AppImage
/// itself for write access answers "text file busy" on Linux.)
fn appimage_replaceable(path: &Path) -> bool {
    let is_file = std::fs::metadata(path).is_ok_and(|m| m.is_file());
    is_file && path.parent().is_some_and(dir_writable)
}

#[cfg(unix)]
fn dir_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string that outlives the call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn dir_writable(_dir: &Path) -> bool {
    false
}

// ---- Wire types ----

/// `update_status`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    pub policy: UpdateCheck,
    pub last_check: Option<i64>,
    /// Ask "Check for updates automatically?" now (`should_ask`).
    pub ask_now: bool,
    pub current_version: String,
}

/// An update found by a check (`update_check`, event `update-available`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    /// The release date, RFC 3339, when the manifest gives one.
    pub date: Option<String>,
    /// Release notes, plain text, at most `NOTES_MAX_CHARS` characters.
    pub notes: String,
    pub install: InstallMode,
}

/// What a download reports on its channel: `progress` (at most every `PROGRESS_STEP` bytes),
/// then exactly one of `ready`, `failed` or `cancelled`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", content = "data", rename_all = "camelCase")]
pub enum UpdateEvent {
    Progress { downloaded: u64, total: Option<u64> },
    Ready,
    Failed { error: AppError },
    Cancelled,
}

// ---- Where updates come from ----

/// An update a source found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub version: String,
    pub current_version: String,
    pub date: Option<String>,
    pub notes: String,
}

/// Where updates come from: the plugin ([`PluginSource`]) or a fake in the tests.
#[async_trait]
pub trait UpdateSource: Send + Sync {
    /// Reads the manifest: the update for this system when it is newer, else `None`.
    async fn check(&self) -> AppResult<Option<Available>>;
    /// Downloads the update of the last check and returns its bytes once its signature was
    /// verified. `progress(downloaded, total)` after each chunk.
    async fn download(&self, progress: &(dyn Fn(u64, Option<u64>) + Sync)) -> AppResult<Vec<u8>>;
    /// Verifies `bytes` again and installs them (blocking; on Windows the installer then
    /// closes the app).
    fn install(&self, bytes: &[u8]) -> AppResult<()>;
}

/// The updater plugin, configured by `plugins.updater` in `tauri.conf.json` (endpoint and
/// public key).
pub struct PluginSource<R: tauri::Runtime> {
    app: tauri::AppHandle<R>,
    update: Mutex<Option<tauri_plugin_updater::Update>>,
}

impl<R: tauri::Runtime> PluginSource<R> {
    pub fn new(app: tauri::AppHandle<R>) -> Self {
        Self { app, update: Mutex::new(None) }
    }

    fn last(&self) -> AppResult<tauri_plugin_updater::Update> {
        self.update
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "No update was found: check for updates first."))
    }
}

/// The plugin's error, as the app shows it.
fn plugin_error(e: tauri_plugin_updater::Error) -> AppError {
    use tauri_plugin_updater::Error as E;
    match e {
        E::Reqwest(_) | E::Network(_) | E::ReleaseNotFound => {
            AppError::new(ErrorKind::Connection, format!("Could not reach the update server: {e}"))
        }
        E::Minisign(_) | E::Base64(_) | E::SignatureUtf8(_) | E::SignedVersionMismatch { .. } | E::MissingSignedVersion => {
            AppError::new(
                ErrorKind::Invalid,
                "The update's signature does not match TableMax's public key: it was not installed.",
            )
        }
        other => AppError::new(ErrorKind::Io, format!("Update failed: {other}")),
    }
}

/// The manifest names a package for `version` where TableMax releases are: `https`, host
/// `github.com` on its default port, no user, query or fragment, path
/// `/Cemoche/tablemax/releases/download/v<version>/<file name>` (one plain segment). The
/// manifest is not signed: this keeps a forged one from pointing the download anywhere else
/// (the plugin itself only warns on a non-`https` package URL). Redirects: reqwest's default
/// policy follows up to 10 (GitHub sends release downloads to its asset host), and the
/// client is `https_only`, so none of them may go to plain HTTP; the final host is not
/// pinned, the signature is what makes the bytes trusted.
pub fn package_url_allowed(url: &tauri::Url, version: &str) -> bool {
    if !is_version(version)
        || url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    let prefix = format!("/Cemoche/tablemax/releases/download/v{version}/");
    url.path()
        .strip_prefix(prefix.as_str())
        .is_some_and(|file| !file.is_empty() && !file.contains(['/', '%', '\\']))
}

fn available_of(update: &tauri_plugin_updater::Update) -> Available {
    Available {
        version: update.version.clone(),
        current_version: update.current_version.clone(),
        date: update
            .date
            .and_then(|d| d.format(&time::format_description::well_known::Rfc3339).ok()),
        notes: update.body.clone().unwrap_or_default(),
    }
}

#[async_trait]
impl<R: tauri::Runtime> UpdateSource for PluginSource<R> {
    async fn check(&self) -> AppResult<Option<Available>> {
        use tauri_plugin_updater::UpdaterExt;
        let updater = self
            .app
            .updater_builder()
            .timeout(CHECK_TIMEOUT)
            // Kept by the update this check returns: its download refuses plain HTTP too,
            // redirects included.
            .configure_client(|client| client.https_only(true))
            .build()
            .map_err(plugin_error)?;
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
        if !package_url_allowed(&update.download_url, &update.version) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "The update's download address is not a TableMax release on GitHub: it was not downloaded.",
            ));
        }
        update.timeout = Some(DOWNLOAD_TIMEOUT);
        let mut downloaded = 0u64;
        // `download` verifies the signature before it returns the bytes.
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
        // `install` verifies the signature again before it writes anything.
        self.last()?.install(bytes).map_err(plugin_error)
    }
}

// ---- The manager (managed state) ----

/// The update found by the last check, the downloaded package and the running download.
pub struct UpdateManager {
    source: Arc<dyn UpdateSource>,
    state_path: PathBuf,
    current_version: String,
    install_mode: Box<dyn Fn(&str) -> InstallMode + Send + Sync>,
    inner: Mutex<Inner>,
    next_job: AtomicU64,
}

#[derive(Default)]
struct Inner {
    found: Option<UpdateInfo>,
    /// Verified bytes of `version`.
    ready: Option<(String, Arc<Vec<u8>>)>,
    job: Option<(u64, Arc<Notify>)>,
}

impl UpdateManager {
    /// `install_mode(version)`: what this install can do with `version` (`install_mode`).
    pub fn new(
        source: Arc<dyn UpdateSource>,
        state_path: PathBuf,
        current_version: String,
        install_mode: impl Fn(&str) -> InstallMode + Send + Sync + 'static,
    ) -> Self {
        Self {
            source,
            state_path,
            current_version,
            install_mode: Box::new(install_mode),
            inner: Mutex::default(),
            next_job: AtomicU64::new(1),
        }
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    async fn state(&self) -> UpdateState {
        let path = self.state_path.clone();
        tokio::task::spawn_blocking(move || load_state(&path)).await.unwrap_or_default()
    }

    async fn change_state(&self, change: impl FnOnce(&mut UpdateState) + Send + 'static) -> AppResult<()> {
        let path = self.state_path.clone();
        tokio::task::spawn_blocking(move || {
            let mut state = load_state(&path);
            change(&mut state);
            save_state(&path, &state)
        })
        .await?
    }

    /// `update_status`: no request is made.
    pub async fn status(&self, policy: UpdateCheck) -> UpdateStatus {
        let state = self.state().await;
        UpdateStatus {
            policy,
            last_check: state.last_check,
            ask_now: should_ask(policy, state.launches),
            current_version: self.current_version.clone(),
        }
    }

    /// Reads the manifest (one request) and records the time of a successful check. A newer
    /// version is returned, except a skipped one when `manual` is false. A check that finds
    /// another version (or none) drops the package downloaded before and stops a running
    /// download. A failure is `Connection`.
    pub async fn check(&self, manual: bool, now: i64) -> AppResult<Option<UpdateInfo>> {
        let found = self.source.check().await;
        let succeeded = found.is_ok();
        if let Err(e) = self
            .change_state(move |s| {
                s.last_attempt = Some(now);
                if succeeded {
                    s.last_check = Some(now);
                }
            })
            .await
        {
            crate::stderr::notice(&format!("tablemax: could not record the update check: {}", e.message));
        }
        let found = found.map_err(|e| {
            let message = if e.kind == ErrorKind::Connection {
                e.message
            } else {
                format!("Could not check for updates: {}", e.message)
            };
            AppError::new(ErrorKind::Connection, message)
        })?;
        let found = found.filter(|a| is_version(&a.version));
        let info = found.map(|a| UpdateInfo {
            install: (self.install_mode)(&a.version),
            version: a.version,
            current_version: a.current_version,
            date: a.date,
            notes: a.notes.chars().take(NOTES_MAX_CHARS).collect(),
        });
        {
            let mut inner = self.inner();
            let version = info.as_ref().map(|i| i.version.as_str());
            if inner.found.as_ref().map(|f| f.version.as_str()) != version {
                inner.ready = None;
                if let Some((_, cancel)) = inner.job.take() {
                    cancel.notify_one();
                }
            }
            inner.found = info.clone();
        }
        let Some(info) = info else { return Ok(None) };
        if !manual && self.state().await.skipped.as_deref() == Some(info.version.as_str()) {
            return Ok(None);
        }
        Ok(Some(info))
    }

    /// An automatic check, made only when `auto_check_due` says so (never under `Ask` or
    /// `Off`), counted from the last attempt, failed or not: at most one request a day.
    /// Its failure is logged, never shown.
    pub async fn auto_check(&self, policy: UpdateCheck, now: i64) -> Option<UpdateInfo> {
        if policy != UpdateCheck::Auto {
            return None;
        }
        let state = self.state().await;
        if !auto_check_due(policy, state.last_check.max(state.last_attempt), now) {
            return None;
        }
        match self.check(false, now).await {
            Ok(info) => info,
            Err(e) => {
                crate::stderr::notice(&format!("tablemax: automatic update check failed: {}", e.message));
                None
            }
        }
    }

    /// Downloads the update found by the last check, for an install that updates in place
    /// only. Events go to `on_event`, the last one `ready`, `failed` or `cancelled`; a package
    /// already downloaded is `ready` at once. Refused (`Invalid`, no event) without an update,
    /// for another install mode, or while a download runs.
    pub async fn download(&self, on_event: impl Fn(UpdateEvent) + Send + Sync) -> AppResult<()> {
        let (id, cancel, version) = {
            let mut inner = self.inner();
            let Some(found) = inner.found.clone() else {
                return Err(AppError::new(ErrorKind::Invalid, "No update was found: check for updates first."));
            };
            if found.install != InstallMode::InPlace {
                return Err(AppError::new(ErrorKind::Invalid, "This copy of TableMax cannot install updates itself."));
            }
            if inner.job.is_some() {
                return Err(AppError::new(ErrorKind::Invalid, "The update is already downloading."));
            }
            if inner.ready.as_ref().is_some_and(|(v, _)| *v == found.version) {
                drop(inner);
                on_event(UpdateEvent::Ready);
                return Ok(());
            }
            let id = self.next_job.fetch_add(1, Ordering::Relaxed);
            let cancel = Arc::new(Notify::new());
            inner.job = Some((id, cancel.clone()));
            (id, cancel, found.version)
        };

        let too_big = AtomicBool::new(false);
        let too_big_now = Notify::new();
        let last_sent = AtomicU64::new(u64::MAX);
        let progress = |downloaded: u64, total: Option<u64>| {
            if downloaded > MAX_DOWNLOAD_BYTES || total.is_some_and(|t| t > MAX_DOWNLOAD_BYTES) {
                too_big.store(true, Ordering::SeqCst);
                too_big_now.notify_one();
                return;
            }
            let last = last_sent.load(Ordering::Relaxed);
            if last == u64::MAX || downloaded.saturating_sub(last) >= PROGRESS_STEP || total == Some(downloaded) {
                last_sent.store(downloaded, Ordering::Relaxed);
                on_event(UpdateEvent::Progress { downloaded, total });
            }
        };
        let too_large = || {
            AppError::new(
                ErrorKind::Invalid,
                format!("The update is larger than {} MB: it was not downloaded.", MAX_DOWNLOAD_BYTES / (1024 * 1024)),
            )
        };
        let outcome = tokio::select! {
            biased;
            _ = cancel.notified() => None,
            _ = too_big_now.notified() => Some(Err(too_large())),
            r = tokio::time::timeout(DOWNLOAD_TIMEOUT, self.source.download(&progress)) => Some(match r {
                Ok(r) => r,
                Err(_) => Err(AppError::new(ErrorKind::Connection, "The update download took too long and was stopped.")),
            }),
        };
        let outcome = match outcome {
            Some(Ok(bytes)) if too_big.load(Ordering::SeqCst) || bytes.len() as u64 > MAX_DOWNLOAD_BYTES => {
                Some(Err(too_large()))
            }
            other => other,
        };

        let mut inner = self.inner();
        let current = inner.job.as_ref().is_some_and(|(j, _)| *j == id);
        if current {
            inner.job = None;
        }
        let event = match outcome {
            // Kept only when this download is still the one asked for the update now found.
            Some(Ok(bytes)) if current && inner.found.as_ref().is_some_and(|f| f.version == version) => {
                inner.ready = Some((version, Arc::new(bytes)));
                UpdateEvent::Ready
            }
            Some(Ok(_)) | None => UpdateEvent::Cancelled,
            Some(Err(error)) => UpdateEvent::Failed { error },
        };
        drop(inner);
        on_event(event);
        Ok(())
    }

    /// Stops the running download, if any (it reports `cancelled`); what it got is dropped.
    pub fn cancel(&self) {
        if let Some((_, cancel)) = self.inner().job.take() {
            cancel.notify_one();
        }
    }

    /// Installs the downloaded package (blocking). `Invalid` without one, or when this install
    /// does not update in place. `before` runs once those checks passed, right before the
    /// source installs (on Windows the installer then ends the process with `exit(0)`, so
    /// what `RunEvent::Exit` would do must happen there). The source verifies the signature
    /// again before installing. Never restarts the app: the caller does, after the user
    /// asked for the install.
    pub fn install(&self, before: impl FnOnce()) -> AppResult<()> {
        let bytes = {
            let inner = self.inner();
            let Some(found) = inner.found.as_ref() else {
                return Err(AppError::new(ErrorKind::Invalid, "No update was found: check for updates first."));
            };
            if found.install != InstallMode::InPlace {
                return Err(AppError::new(ErrorKind::Invalid, "This copy of TableMax cannot install updates itself."));
            }
            match &inner.ready {
                Some((version, bytes)) if *version == found.version => bytes.clone(),
                _ => return Err(AppError::new(ErrorKind::Invalid, "The update has not been downloaded yet.")),
            }
        };
        before();
        self.source.install(&bytes)
    }

    /// The user skips `version`: automatic checks no longer announce it.
    pub async fn skip(&self, version: String) -> AppResult<()> {
        if !is_version(&version) {
            return Err(AppError::new(ErrorKind::Invalid, "Not a version."));
        }
        self.change_state(move |s| s.skipped = Some(version)).await
    }
}

/// The automatic checks: `FIRST_CHECK_DELAY` after the launch, then every `RECHECK_EVERY`,
/// `UpdateManager::auto_check` with the policy read then (`policy`): no request unless it is
/// `Auto` and the last check is a day old. A found update goes to `announce`. Never returns.
pub async fn run_auto_checks<P, F>(
    manager: Arc<UpdateManager>,
    policy: P,
    now: impl Fn() -> i64,
    announce: impl Fn(UpdateInfo),
) where
    P: Fn() -> F,
    F: Future<Output = UpdateCheck>,
{
    tokio::time::sleep(FIRST_CHECK_DELAY).await;
    loop {
        let policy = policy().await;
        if let Some(info) = manager.auto_check(policy, now()).await {
            announce(info);
        }
        tokio::time::sleep(RECHECK_EVERY).await;
    }
}

/// What this running copy can do with an update (`install_mode` on the bundle type the
/// bundler wrote into the binary, the executable's path and `$APPIMAGE`).
pub fn current_install_mode<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> impl Fn(&str) -> InstallMode + Send + Sync + 'static {
    let exe = tauri::utils::platform::current_exe().unwrap_or_default();
    #[cfg(target_os = "linux")]
    let appimage = tauri::Manager::env(app).appimage.map(PathBuf::from);
    #[cfg(not(target_os = "linux"))]
    let appimage: Option<PathBuf> = {
        let _ = app;
        None
    };
    move |version| install_mode(tauri::utils::platform::bundle_type(), &exe, appimage.as_deref(), version)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    /// A source that counts its calls and serves a scripted update.
    #[derive(Default)]
    struct FakeSource {
        checks: AtomicUsize,
        downloads: AtomicUsize,
        installed: Mutex<Vec<usize>>,
        /// What happened around an install, in order.
        log: Mutex<Vec<&'static str>>,
        available: Mutex<Option<Available>>,
        fail_check: AtomicBool,
        /// Chunk sizes reported by `download`, one every `chunk_delay`.
        chunks: Vec<u64>,
        total: Option<u64>,
        chunk_delay: Duration,
    }

    #[async_trait]
    impl UpdateSource for FakeSource {
        async fn check(&self) -> AppResult<Option<Available>> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            if self.fail_check.load(Ordering::SeqCst) {
                return Err(AppError::new(ErrorKind::Io, "dns failure"));
            }
            Ok(self.available.lock().unwrap().clone())
        }

        async fn download(&self, progress: &(dyn Fn(u64, Option<u64>) + Sync)) -> AppResult<Vec<u8>> {
            self.downloads.fetch_add(1, Ordering::SeqCst);
            let mut done = 0;
            for chunk in &self.chunks {
                tokio::time::sleep(self.chunk_delay).await;
                done += chunk;
                progress(done, self.total);
            }
            // The bytes themselves do not matter: a few, not `done`.
            Ok(vec![7; done.min(16) as usize])
        }

        fn install(&self, bytes: &[u8]) -> AppResult<()> {
            self.installed.lock().unwrap().push(bytes.len());
            self.log.lock().unwrap().push("install");
            Ok(())
        }
    }

    fn available(version: &str) -> Available {
        Available {
            version: version.into(),
            current_version: "0.2.0".into(),
            date: Some("2026-12-20T10:00:00Z".into()),
            notes: "- Faster grids".into(),
        }
    }

    fn fake(version: Option<&str>) -> FakeSource {
        FakeSource {
            available: Mutex::new(version.map(available)),
            chunks: vec![300_000, 300_000, 100],
            total: Some(600_100),
            chunk_delay: Duration::from_millis(10),
            ..FakeSource::default()
        }
    }

    fn manager(source: Arc<FakeSource>, dir: &tempfile::TempDir, mode: InstallMode) -> UpdateManager {
        UpdateManager::new(source, dir.path().join(STATE_FILE), "0.2.0".into(), move |_| mode.clone())
    }

    const DAY: i64 = AUTO_CHECK_INTERVAL_MS;

    #[test]
    fn due_only_when_auto_and_older_than_a_day() {
        let now = 100 * DAY;
        assert!(auto_check_due(UpdateCheck::Auto, None, now));
        assert!(auto_check_due(UpdateCheck::Auto, Some(now - DAY), now));
        assert!(!auto_check_due(UpdateCheck::Auto, Some(now - DAY + 1), now));
        assert!(!auto_check_due(UpdateCheck::Auto, Some(now), now));
        // A last check in the future (the clock went back) does not stop checks for good.
        assert!(auto_check_due(UpdateCheck::Auto, Some(now + 1), now));
        for policy in [UpdateCheck::Ask, UpdateCheck::Off] {
            assert!(!auto_check_due(policy, None, now));
            assert!(!auto_check_due(policy, Some(0), now));
        }
    }

    #[test]
    fn ask_on_second_launch_only() {
        assert!(!should_ask(UpdateCheck::Ask, 0));
        assert!(!should_ask(UpdateCheck::Ask, 1));
        assert!(should_ask(UpdateCheck::Ask, 2));
        assert!(should_ask(UpdateCheck::Ask, 9));
        assert!(!should_ask(UpdateCheck::Auto, 2));
        assert!(!should_ask(UpdateCheck::Off, 2));
        // Counted by the launches recorded at startup.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        assert_eq!(record_launch(&path).launches, 1);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mgr = manager(Arc::new(fake(None)), &dir, InstallMode::InPlace);
        assert!(!rt.block_on(mgr.status(UpdateCheck::Ask)).ask_now);
        assert_eq!(record_launch(&path).launches, 2);
        let status = rt.block_on(mgr.status(UpdateCheck::Ask));
        assert!(status.ask_now);
        assert_eq!(status.current_version, "0.2.0");
        assert!(!rt.block_on(mgr.status(UpdateCheck::Off)).ask_now);
    }

    /// The scheduler with a source that counts its calls, over 48 simulated hours: `Ask` and
    /// `Off` never reach the source; `Auto` checks at 15 s and a day later.
    #[tokio::test(start_paused = true)]
    async fn ask_and_off_never_check_automatically() {
        for (policy, expected) in [(UpdateCheck::Ask, 0), (UpdateCheck::Off, 0), (UpdateCheck::Auto, 2)] {
            let dir = tempfile::tempdir().unwrap();
            let source = Arc::new(fake(Some("0.3.0")));
            let mgr = Arc::new(manager(source.clone(), &dir, InstallMode::InPlace));
            let start = tokio::time::Instant::now();
            let announced = AtomicUsize::new(0);
            let run = run_auto_checks(
                mgr,
                || async move { policy },
                || 1_000 * DAY + start.elapsed().as_millis() as i64,
                |_| {
                    announced.fetch_add(1, Ordering::SeqCst);
                },
            );
            let ran = tokio::time::timeout(Duration::from_secs(48 * 3600), run).await;
            assert!(ran.is_err(), "the scheduler never returns");
            assert_eq!(source.checks.load(Ordering::SeqCst), expected, "{policy:?}");
            assert_eq!(announced.load(Ordering::SeqCst), expected, "{policy:?}");
            assert_eq!(source.downloads.load(Ordering::SeqCst), 0, "a check never downloads");
        }
    }

    /// Under `auto`, a manifest that cannot be read (no release carries one yet: 404) is asked
    /// for once a day, not at every hourly look.
    #[tokio::test(start_paused = true)]
    async fn failed_automatic_checks_are_retried_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(fake(Some("0.3.0")));
        source.fail_check.store(true, Ordering::SeqCst);
        let mgr = Arc::new(manager(source.clone(), &dir, InstallMode::InPlace));
        let start = tokio::time::Instant::now();
        let run = run_auto_checks(
            mgr,
            || async { UpdateCheck::Auto },
            || 1_000 * DAY + start.elapsed().as_millis() as i64,
            |_| panic!("nothing found"),
        );
        assert!(tokio::time::timeout(Duration::from_secs(72 * 3600), run).await.is_err());
        // At 15 s, 24 h 15 s and 48 h 15 s.
        assert_eq!(source.checks.load(Ordering::SeqCst), 3);
        let state = load_state(&dir.path().join(STATE_FILE));
        assert_eq!(state.last_check, None, "never succeeded");
        assert!(state.last_attempt.is_some());
    }

    #[tokio::test]
    async fn skipped_version_is_not_announced_but_manual_check_shows_it() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(fake(Some("0.3.0")));
        let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
        let now = 1_000 * DAY;
        let info = mgr.check(false, now).await.unwrap().unwrap();
        assert_eq!(info.version, "0.3.0");
        assert_eq!(info.current_version, "0.2.0");
        assert_eq!(info.install, InstallMode::InPlace);
        assert_eq!(load_state(&dir.path().join(STATE_FILE)).last_check, Some(now));

        assert!(mgr.skip("not a version".into()).await.is_err());
        mgr.skip("0.3.0".into()).await.unwrap();
        assert_eq!(mgr.auto_check(UpdateCheck::Auto, now + DAY).await, None, "skipped");
        assert_eq!(source.checks.load(Ordering::SeqCst), 2, "the check was made");
        let manual = mgr.check(true, now + DAY).await.unwrap();
        assert_eq!(manual.map(|i| i.version).as_deref(), Some("0.3.0"));
        // A newer version than the skipped one is announced again.
        *source.available.lock().unwrap() = Some(available("0.3.1"));
        let info = mgr.auto_check(UpdateCheck::Auto, now + 2 * DAY).await;
        assert_eq!(info.map(|i| i.version).as_deref(), Some("0.3.1"));
    }

    #[tokio::test]
    async fn manual_check_failure_is_a_connection_error_and_keeps_last_check() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(fake(Some("0.3.0")));
        source.fail_check.store(true, Ordering::SeqCst);
        let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
        let e = mgr.check(true, 5).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
        let state = load_state(&dir.path().join(STATE_FILE));
        assert_eq!(state.last_check, None);
        assert_eq!(state.last_attempt, Some(5));
        // Automatic: logged, never raised.
        assert_eq!(mgr.auto_check(UpdateCheck::Auto, 5).await, None);
    }

    #[test]
    fn installability_by_bundle_type() {
        let exe = Path::new("/opt/tablemax/tablemax");
        let v = "0.3.0";
        assert_eq!(install_mode(Some(BundleType::Nsis), exe, None, v), InstallMode::InPlace);
        let reason = |m: InstallMode| match m {
            InstallMode::Unsupported { reason } => reason,
            other => panic!("{other:?}"),
        };
        assert_eq!(reason(install_mode(None, exe, None, v)), REASON_DEVELOPMENT);
        assert_eq!(reason(install_mode(Some(BundleType::Rpm), exe, None, v)), REASON_PACKAGE);
        assert_eq!(reason(install_mode(Some(BundleType::Msi), exe, None, v)), REASON_PACKAGE);
        // AppImage: its file must exist in a folder the user can write.
        let dir = tempfile::tempdir().unwrap();
        let appimage = dir.path().join("TableMax_0.2.0_amd64.AppImage");
        assert_eq!(reason(install_mode(Some(BundleType::AppImage), exe, None, v)), REASON_APPIMAGE);
        assert_eq!(reason(install_mode(Some(BundleType::AppImage), exe, Some(&appimage), v)), REASON_APPIMAGE);
        std::fs::write(&appimage, b"\x7fELF").unwrap();
        #[cfg(unix)]
        assert_eq!(install_mode(Some(BundleType::AppImage), exe, Some(&appimage), v), InstallMode::InPlace);
        #[cfg(not(unix))]
        assert_eq!(reason(install_mode(Some(BundleType::AppImage), exe, Some(&appimage), v)), REASON_APPIMAGE);
        // A macOS app in Applications (or anywhere the user put it).
        let app = Path::new("/Applications/TableMax.app/Contents/MacOS/tablemax");
        assert_eq!(install_mode(Some(BundleType::App), app, None, v), InstallMode::InPlace);
        let home_app = Path::new("/Users/demo/Apps/TableMax.app/Contents/MacOS/tablemax");
        assert_eq!(install_mode(Some(BundleType::App), home_app, None, v), InstallMode::InPlace);
    }

    #[test]
    fn translocated_or_dmg_app_cannot_update_in_place() {
        let reason = |exe: &str| match install_mode(Some(BundleType::App), Path::new(exe), None, "0.3.0") {
            InstallMode::Unsupported { reason } => reason,
            other => panic!("{exe}: {other:?}"),
        };
        assert_eq!(
            reason("/private/var/folders/xy/abc/T/AppTranslocation/1F2E/d/TableMax.app/Contents/MacOS/tablemax"),
            REASON_MOVE_TO_APPLICATIONS
        );
        assert_eq!(reason("/Volumes/TableMax/TableMax.app/Contents/MacOS/tablemax"), REASON_MOVE_TO_APPLICATIONS);
        // `bundle_type` says `App` for any macOS binary: outside a bundle it is `cargo run`.
        assert_eq!(reason("/Users/demo/tablemax/src-tauri/target/debug/tablemax"), REASON_DEVELOPMENT);
        assert_eq!(reason("/Users/demo/TableMax.app.bak/tablemax"), REASON_DEVELOPMENT);
    }

    #[test]
    fn deb_gets_a_semver_checked_download_page() {
        let exe = Path::new("/usr/bin/tablemax");
        assert_eq!(
            install_mode(Some(BundleType::Deb), exe, None, "0.3.0"),
            InstallMode::DownloadPage { url: "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0".into() }
        );
        assert_eq!(
            install_mode(Some(BundleType::Deb), exe, None, "0.3.0-beta.2"),
            InstallMode::DownloadPage { url: "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0-beta.2".into() }
        );
        for bad in ["../../evil", "0.3.0?x=1", "0.3", "", "0.3.0/../../x", &"1".repeat(80)] {
            assert_eq!(
                install_mode(Some(BundleType::Deb), exe, None, bad),
                InstallMode::Unsupported { reason: REASON_VERSION.into() },
                "{bad}"
            );
        }
    }

    #[test]
    fn package_url_must_be_a_tablemax_release_on_github() {
        let ok = |url: &str, version: &str| package_url_allowed(&tauri::Url::parse(url).unwrap(), version);
        for (url, version) in [
            ("https://github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax_0.3.0_amd64.AppImage", "0.3.0"),
            ("https://github.com:443/Cemoche/tablemax/releases/download/v0.3.0/TableMax_0.3.0_x64-setup.exe", "0.3.0"),
            (
                "https://github.com/Cemoche/tablemax/releases/download/v0.4.0-beta.1/TableMax_0.4.0-beta.1_universal.app.tar.gz",
                "0.4.0-beta.1",
            ),
        ] {
            assert!(ok(url, version), "{url}");
        }
        let v = "0.3.0";
        for url in [
            "http://github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://github.com.evil.example/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://evil.example/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://objects.githubusercontent.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://github.com:8443/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://user@github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://github.com/Someone/tablemax/releases/download/v0.3.0/TableMax.AppImage",
            "https://github.com/Cemoche/tablemax2/releases/download/v0.3.0/TableMax.AppImage",
            // An older release under the announced version's number.
            "https://github.com/Cemoche/tablemax/releases/download/v0.2.0/TableMax.AppImage",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/../v0.2.0/TableMax.AppImage",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/sub/TableMax.AppImage",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/..%2Fv0.2.0%2FTableMax.AppImage",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage?x=1",
            "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage#x",
            "https://github.com/Cemoche/tablemax/releases/latest/download/TableMax.AppImage",
            // The feed's own release holds the manifest only, never a package.
            "https://github.com/Cemoche/tablemax/releases/download/update-feed/TableMax.AppImage",
        ] {
            assert!(!ok(url, v), "{url}");
        }
        let good = "https://github.com/Cemoche/tablemax/releases/download/v0.3.0/TableMax.AppImage";
        assert!(!ok(good, "../0.3.0"));
        assert!(!ok(good, "0.3"));
    }

    #[test]
    fn state_file_round_trip_and_corrupt_file_resets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data").join(STATE_FILE);
        assert_eq!(load_state(&path), UpdateState::default());
        let state = UpdateState {
            launches: 3,
            last_check: Some(1_765_000_000_000),
            last_attempt: Some(1_765_000_000_001),
            skipped: Some("0.3.0".into()),
        };
        save_state(&path, &state).unwrap();
        assert_eq!(load_state(&path), state);
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(raw, serde_json::json!({"launches": 3, "lastCheck": 1_765_000_000_000i64, "lastAttempt": 1_765_000_000_001i64, "skipped": "0.3.0"}));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        for corrupt in ["not json", "[1,2]", r#"{"launches":-1}"#, ""] {
            std::fs::write(&path, corrupt).unwrap();
            assert_eq!(load_state(&path), UpdateState::default(), "{corrupt}");
        }
        std::fs::write(&path, r#"{"launches":2,"skipped":"../x"}"#).unwrap();
        assert_eq!(load_state(&path), UpdateState { launches: 2, ..UpdateState::default() });
        // A corrupt file is replaced by the next save.
        std::fs::write(&path, "garbage").unwrap();
        assert_eq!(record_launch(&path).launches, 1);
        assert_eq!(load_state(&path).launches, 1);
    }

    fn collect() -> (Arc<Mutex<Vec<serde_json::Value>>>, impl Fn(UpdateEvent) + Send + Sync) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        (events, move |e: UpdateEvent| sink.lock().unwrap().push(serde_json::to_value(&e).unwrap()))
    }

    #[tokio::test(start_paused = true)]
    async fn download_reports_progress_then_ready() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(fake(Some("0.3.0")));
        let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
        // Nothing found yet: nothing to download.
        assert_eq!(mgr.download(|_| {}).await.unwrap_err().kind, ErrorKind::Invalid);
        mgr.check(true, 1).await.unwrap().unwrap();
        let (events, sink) = collect();
        mgr.download(sink).await.unwrap();
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                serde_json::json!({"event": "progress", "data": {"downloaded": 300_000, "total": 600_100}}),
                serde_json::json!({"event": "progress", "data": {"downloaded": 600_000, "total": 600_100}}),
                serde_json::json!({"event": "progress", "data": {"downloaded": 600_100, "total": 600_100}}),
                serde_json::json!({"event": "ready"}),
            ]
        );
        // Ready: asking again answers at once, without a second download.
        let (events, sink) = collect();
        mgr.download(sink).await.unwrap();
        assert_eq!(*events.lock().unwrap(), vec![serde_json::json!({"event": "ready"})]);
        assert_eq!(source.downloads.load(Ordering::SeqCst), 1);
        // What must happen before the install (transfers shut down) happens first, once.
        let log_source = source.clone();
        mgr.install(move || log_source.log.lock().unwrap().push("before")).unwrap();
        assert_eq!(*source.installed.lock().unwrap(), vec![16]);
        assert_eq!(*source.log.lock().unwrap(), vec!["before", "install"]);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_drops_partial_download() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(FakeSource {
            chunks: vec![100_000; 10],
            total: Some(1_000_000),
            chunk_delay: Duration::from_secs(1),
            ..fake(Some("0.3.0"))
        });
        let mgr = Arc::new(manager(source.clone(), &dir, InstallMode::InPlace));
        mgr.check(true, 1).await.unwrap();
        let (events, sink) = collect();
        let running = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.download(sink).await }
        });
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        // A second download while one runs is refused.
        assert_eq!(mgr.download(|_| {}).await.unwrap_err().kind, ErrorKind::Invalid);
        mgr.cancel();
        running.await.unwrap().unwrap();
        let events = events.lock().unwrap().clone();
        assert_eq!(events.last(), Some(&serde_json::json!({"event": "cancelled"})), "{events:?}");
        assert!(events.len() >= 2, "progress came first: {events:?}");
        assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid, "nothing kept");
        assert!(source.installed.lock().unwrap().is_empty());
        // Cancelling with nothing running does nothing; a new download starts again.
        mgr.cancel();
        let (events, sink) = collect();
        mgr.download(sink).await.unwrap();
        assert_eq!(events.lock().unwrap().last(), Some(&serde_json::json!({"event": "ready"})));
    }

    #[tokio::test(start_paused = true)]
    async fn download_over_the_cap_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (chunks, total) in [
            // Announced too large.
            (vec![1_000], Some(MAX_DOWNLOAD_BYTES + 1)),
            // Announced small (or not at all), then more bytes than the cap.
            (vec![MAX_DOWNLOAD_BYTES, 1, 1], None),
            (vec![MAX_DOWNLOAD_BYTES, 1], Some(10)),
        ] {
            let source = Arc::new(FakeSource { chunks, total, ..fake(Some("0.3.0")) });
            let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
            mgr.check(true, 1).await.unwrap();
            let (events, sink) = collect();
            mgr.download(sink).await.unwrap();
            let events = events.lock().unwrap().clone();
            let last = events.last().unwrap();
            assert_eq!(last["event"], "failed", "{events:?}");
            assert_eq!(last["data"]["error"]["kind"], "invalid");
            assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid);
            assert!(source.installed.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn install_without_download_is_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let source = Arc::new(fake(Some("0.3.0")));
        let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
        // A refused install does not run what comes before an install.
        assert!(mgr.install(|| panic!("ran before a refused install")).is_err());
        assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid, "nothing found");
        mgr.check(true, 1).await.unwrap();
        assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid, "found, not downloaded");
        assert!(source.installed.lock().unwrap().is_empty());
        // A `.deb` (or an install that cannot update) never downloads nor installs.
        for mode in [
            InstallMode::DownloadPage { url: format!("{RELEASE_PAGE}0.3.0") },
            InstallMode::Unsupported { reason: REASON_DEVELOPMENT.into() },
        ] {
            let mgr = manager(source.clone(), &dir, mode);
            mgr.check(true, 1).await.unwrap();
            assert_eq!(mgr.download(|_| {}).await.unwrap_err().kind, ErrorKind::Invalid);
            assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid);
        }
        assert_eq!(source.downloads.load(Ordering::SeqCst), 0);
        // A later check finding another version drops the package of the earlier one.
        let mgr = manager(source.clone(), &dir, InstallMode::InPlace);
        mgr.check(true, 1).await.unwrap();
        mgr.download(|_| {}).await.unwrap();
        *source.available.lock().unwrap() = Some(available("0.3.1"));
        mgr.check(true, 2).await.unwrap();
        assert_eq!(mgr.install(|| {}).unwrap_err().kind, ErrorKind::Invalid);
        assert!(source.installed.lock().unwrap().is_empty());
    }

    #[test]
    fn wire_shapes() {
        let info = UpdateInfo {
            version: "0.3.0".into(),
            current_version: "0.2.0".into(),
            date: None,
            notes: "n".into(),
            install: InstallMode::DownloadPage { url: format!("{RELEASE_PAGE}0.3.0") },
        };
        assert_eq!(
            serde_json::to_value(&info).unwrap(),
            serde_json::json!({"version": "0.3.0", "currentVersion": "0.2.0", "date": null, "notes": "n",
                "install": {"kind": "downloadPage", "url": "https://github.com/Cemoche/tablemax/releases/tag/v0.3.0"}})
        );
        assert_eq!(serde_json::to_value(InstallMode::InPlace).unwrap(), serde_json::json!({"kind": "inPlace"}));
        assert_eq!(
            serde_json::to_value(InstallMode::Unsupported { reason: "r".into() }).unwrap(),
            serde_json::json!({"kind": "unsupported", "reason": "r"})
        );
        let status = UpdateStatus { policy: UpdateCheck::Ask, last_check: Some(5), ask_now: true, current_version: "0.2.0".into() };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            serde_json::json!({"policy": "ask", "lastCheck": 5, "askNow": true, "currentVersion": "0.2.0"})
        );
        assert_eq!(serde_json::to_value(UpdateEvent::Cancelled).unwrap(), serde_json::json!({"event": "cancelled"}));
        assert_eq!(
            serde_json::to_value(UpdateEvent::Failed { error: AppError::new(ErrorKind::Connection, "x") }).unwrap(),
            serde_json::json!({"event": "failed", "data": {"error": {"kind": "connection", "message": "x"}}})
        );
    }

    /// The webview gets no permission for updates: the frontend goes through the app's own
    /// `update_*` commands, the plugin's commands stay out of its reach.
    #[test]
    fn capabilities_stay_core_default() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/capabilities");
        let files: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files, vec!["default.json"]);
        let caps: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json")).unwrap();
        assert_eq!(caps["permissions"], serde_json::json!(["core:default"]));
        assert!(!caps.to_string().contains("updater"));
    }

    /// Every `tauri*.conf.json` names the updater keys only as the plan says: one `https`
    /// endpoint (ours), a public key that decodes to a minisign public key, no `dangerous*`
    /// option, and no updater artefacts built outside the release job.
    #[test]
    fn updater_config_is_https_only() {
        fn keys(value: &serde_json::Value, out: &mut Vec<String>) {
            match value {
                serde_json::Value::Object(map) => {
                    for (k, v) in map {
                        out.push(k.clone());
                        keys(v, out);
                    }
                }
                serde_json::Value::Array(items) => items.iter().for_each(|v| keys(v, out)),
                _ => {}
            }
        }
        let main: serde_json::Value = serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &main["plugins"]["updater"];
        assert_eq!(updater["endpoints"], serde_json::json!([ENDPOINT]));
        // A package's signature must carry the version the manifest announces (the release
        // signs with `--app-version`): a replayed older signed package is refused.
        assert_eq!(updater["requireSignedVersion"], serde_json::json!(true));
        assert!(ENDPOINT.starts_with("https://"));
        // Not releases/latest/: GitHub's latest release is never a pre-release, so a beta
        // install would never be offered the next beta.
        assert_eq!(ENDPOINT, "https://github.com/Cemoche/tablemax/releases/download/update-feed/latest.json");
        let pubkey = updater["pubkey"].as_str().unwrap();
        let decoded = data_encoding::BASE64.decode(pubkey.as_bytes()).unwrap();
        assert!(
            String::from_utf8(decoded).unwrap().starts_with("untrusted comment: minisign public key"),
            "pubkey is a base64 minisign public key"
        );
        let mut seen = 0;
        for entry in std::fs::read_dir(env!("CARGO_MANIFEST_DIR")).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if !(name.starts_with("tauri") && name.ends_with(".conf.json")) {
                continue;
            }
            seen += 1;
            let text = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(&name)).unwrap();
            let conf: serde_json::Value = serde_json::from_str(&text).unwrap();
            let mut all = Vec::new();
            keys(&conf, &mut all);
            assert!(!all.iter().any(|k| k.to_ascii_lowercase().contains("dangerous")), "{name}");
            let artefacts = &conf["bundle"]["createUpdaterArtifacts"];
            assert!(artefacts.is_null() || *artefacts == serde_json::json!(false), "{name}");
            if name != "tauri.conf.json" {
                assert!(conf["plugins"]["updater"]["endpoints"].is_null(), "{name}: one endpoint, in tauri.conf.json");
            }
        }
        assert!(seen >= 1);
    }
}
