//! A start that cannot go on (#736): `run()`'s setup failed after the data folder (#593),
//! before any window exists. The app then shows ONE native message naming the cause, and
//! exits with [`EXIT_CODE`] once the user dismisses it (it used to end silently: Tauri
//! panics on a setup error, and nothing is on screen yet).
//!
//! - [`cause`] decides which text a failure gets: a plain function, tested on every system.
//! - [`handle`] logs the failure (stderr, with its detail), asks for the webview folder check
//!   only when the window could not be built, and hands the fixed texts to a
//!   [`FailureDialog`]: the seam. [`NativeDialog`] is the real one; the tests use a fake.
//!   [`report`] is [`handle`] contained (`panics`), what `lib.rs`'s `setup` calls.
//! - The texts are fixed, in `src/lib/native-dialogs.json` (`setupFailure`), shared with the
//!   frontend's strings: never a path, an error's text or anything read at run time.
//!
//! The webview's data folder. On Linux and Windows Tauri gives the webview the app's LOCAL
//! data directory when the window sets none (`manager/webview.rs` of tauri 2.12, which also
//! creates it first and fails the build when it cannot), and on macOS WKWebView keeps its
//! data where the system decides. WebView2 needs to create its user data folder there and
//! fails the environment creation when it cannot (`E_ACCESSDENIED`; a file in the way:
//! `ERROR_FILE_EXISTS`), which reaches us as the window build's error. WebKitGTK takes the
//! folder as its website data manager's base data and cache directories (wry 0.57): its
//! documented API has no error path for an unwritable folder, so the window is built and only
//! the page's stored data (local storage) is lost. So the folder is checked ([`check_folder`])
//! only once the build failed, to tell "that folder cannot be written" apart from "the web
//! view did not start": a check before the build would refuse starts that WebKitGTK serves.

use std::io::Write;
use std::path::Path;

/// The process's exit code after a failed start.
pub const EXIT_CODE: i32 = 1;

/// Set once a failed start shows its dialog: from then on any exit request (⌘Q, the Dock's
/// Quit on macOS) ends the process with [`EXIT_CODE`], not 0 (`lib.rs`, `on_run_event`).
pub static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The exit code a quit must use while `failed` is set, `None` when the start did not fail.
pub fn forced_exit_code(failed: &std::sync::atomic::AtomicBool) -> Option<i32> {
    failed.load(std::sync::atomic::Ordering::SeqCst).then_some(EXIT_CODE)
}

/// Ends the process with [`EXIT_CODE`] when the start failed (`on_run_event`).
pub fn exit_if_failed() {
    if let Some(code) = forced_exit_code(&FAILED) {
        std::process::exit(code);
    }
}

/// The step of the start that failed (`lib.rs`, `start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The app's data directory could not be resolved (no user profile folder).
    DataFolder,
    /// The app's state could not be made (not even an empty store).
    State,
    /// The configuration has no main window (a packaging fault).
    WindowConfig,
    /// The main window, and its webview, could not be built.
    Window,
    /// A panic, contained (`panics`).
    Panic,
}

/// A failed start: its step, and the error's own text for the log only (never shown).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupError {
    pub step: Step,
    pub detail: String,
}

impl SetupError {
    pub fn new(step: Step, detail: impl std::fmt::Display) -> Self {
        Self { step, detail: detail.to_string() }
    }

    /// For `map_err`: the error of `step`.
    pub fn at<E: std::fmt::Display>(step: Step) -> impl FnOnce(E) -> Self {
        move |e| Self::new(step, e)
    }

    /// A panic in the start, contained (its payload is never read).
    pub fn panicked() -> Self {
        Self::new(Step::Panic, "a panic was contained")
    }
}

/// Whether a folder can be written ([`check_folder`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderCheck {
    Writable,
    NotWritable,
    /// Not checked: not asked, or no folder to check on this system.
    NotChecked,
}

/// What the message names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    DataFolder,
    WebviewFolder,
    Webview,
    Internal,
}

/// Which cause a failed step shows. A window that could not be built names its webview's
/// data folder only when that folder was found not writable.
pub fn cause(step: Step, webview_folder: FolderCheck) -> Cause {
    match step {
        Step::DataFolder => Cause::DataFolder,
        Step::Window if webview_folder == FolderCheck::NotWritable => Cause::WebviewFolder,
        Step::Window => Cause::Webview,
        Step::State | Step::WindowConfig | Step::Panic => Cause::Internal,
    }
}

/// The texts of the message, from `src/lib/native-dialogs.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetupFailureTexts {
    pub title: String,
    pub quit: String,
    pub data_folder: String,
    pub webview_folder: String,
    pub webview: String,
    pub internal: String,
}

impl SetupFailureTexts {
    pub fn text(&self, cause: Cause) -> &str {
        match cause {
            Cause::DataFolder => &self.data_folder,
            Cause::WebviewFolder => &self.webview_folder,
            Cause::Webview => &self.webview,
            Cause::Internal => &self.internal,
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeDialogs {
    setup_failure: SetupFailureTexts,
}

/// [`SetupFailureTexts`], read once (compiled in; a test reads it, so it cannot fail at run time).
pub fn texts() -> &'static SetupFailureTexts {
    static TEXTS: std::sync::OnceLock<SetupFailureTexts> = std::sync::OnceLock::new();
    TEXTS.get_or_init(|| {
        serde_json::from_str::<NativeDialogs>(include_str!("../../src/lib/native-dialogs.json"))
            .expect("src/lib/native-dialogs.json")
            .setup_failure
    })
}

/// One message: what the dialog shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message<'a> {
    pub title: &'a str,
    pub text: &'a str,
    pub quit: &'a str,
}

/// The seam: shows `message` with its one button, then ends the process with `code` once it
/// is dismissed (at once when it cannot be shown). Called on the main thread, from the setup
/// hook: it must not block it (the dialog needs the event loop on Linux and macOS).
pub trait FailureDialog {
    fn show_then_exit(&self, message: Message<'_>, code: i32);
}

/// A failed start: logged with its detail, the webview folder checked when the window could
/// not be built, and the message of its cause shown through `dialog`.
pub fn handle(error: &SetupError, webview_folder: impl FnOnce() -> FolderCheck, dialog: &dyn FailureDialog) {
    let folder = if error.step == Step::Window { webview_folder() } else { FolderCheck::NotChecked };
    crate::stderr::notice(&format!(
        "tablemax: the app could not start ({:?}, webview folder {folder:?}): {}",
        error.step, error.detail
    ));
    FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
    let texts = texts();
    dialog.show_then_exit(
        Message {
            title: &texts.title,
            text: texts.text(cause(error.step, folder)),
            quit: &texts.quit,
        },
        EXIT_CODE,
    );
}

/// [`handle`], contained (`panics`): a panic while reporting ends the process at once with
/// [`EXIT_CODE`], as the failure itself would have.
pub fn report(error: &SetupError, webview_folder: impl FnOnce() -> FolderCheck, dialog: &dyn FailureDialog) {
    crate::panics::contain(
        "app setup failure",
        || {
            std::process::exit(EXIT_CODE);
        },
        || handle(error, webview_folder, dialog),
    );
}

/// Whether `dir` can be written: created if missing, then a small probe file written, synced
/// and removed (a full disk often still creates an empty file).
pub fn check_folder(dir: &Path) -> FolderCheck {
    if std::fs::create_dir_all(dir).is_err() {
        return FolderCheck::NotWritable;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let probe = dir.join(format!(".tablemax-write-check-{}-{nanos}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .and_then(|mut file| {
            file.write_all(&[0u8; 4096])?;
            file.sync_all()
        });
    let _ = std::fs::remove_file(&probe);
    if written.is_ok() { FolderCheck::Writable } else { FolderCheck::NotWritable }
}

/// The real dialog (rfd, as `close_gate`'s question): an application-level message, attached
/// to no window (there is none), shown without blocking the main thread; a thread of its own
/// waits for its answer, then ends the process.
pub struct NativeDialog;

impl FailureDialog for NativeDialog {
    fn show_then_exit(&self, message: Message<'_>, code: i32) {
        let pending = rfd::AsyncMessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title(message.title)
            .set_description(message.text)
            .set_buttons(rfd::MessageButtons::OkCustom(message.quit.to_string()))
            .show();
        let waiter = std::thread::Builder::new()
            .name("setup-failure-dialog".into())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    tauri::async_runtime::block_on(pending)
                }));
                std::process::exit(code);
            });
        if waiter.is_err() {
            std::process::exit(code);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A dialog that records what it was asked to show.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(String, String, String, i32)>>);

    impl FailureDialog for Recorder {
        fn show_then_exit(&self, message: Message<'_>, code: i32) {
            self.0.lock().unwrap().push((
                message.title.to_string(),
                message.text.to_string(),
                message.quit.to_string(),
                code,
            ));
        }
    }

    #[test]
    fn a_quit_while_the_dialog_is_up_exits_non_zero() {
        let flag = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(forced_exit_code(&flag), None);
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(forced_exit_code(&flag), Some(EXIT_CODE));
        assert_ne!(EXIT_CODE, 0);
        // `handle` raises the real flag, and `on_run_event` reads it.
        handle(&SetupError::new(Step::State, "x"), || FolderCheck::NotChecked, &Recorder::default());
        assert_eq!(forced_exit_code(&FAILED), Some(EXIT_CODE));
        let lib = include_str!("lib.rs");
        let body = &lib[lib.find("fn run_event<").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("setup_failure::exit_if_failed();"), "{body}");
    }

    #[test]
    fn a_failed_start_counts_no_launch_and_checks_nothing() {
        let lib = include_str!("lib.rs");
        let start = &lib[lib.find("fn start(app: &mut tauri::App)").unwrap()..];
        let start = &start[..start.find("\n}\n").unwrap()];
        let built = start.find("commands::build_window(").unwrap();
        assert!(start.find("updates::record_launch(").unwrap() > built);
        assert!(start.find("start_auto_checks(").unwrap() > built);
        let setup = &lib[lib.find("fn setup(app: &mut tauri::App)").unwrap()..];
        let setup = &setup[..setup.find("\n}\n").unwrap()];
        assert!(setup.find("app.webview_windows()").unwrap() < setup.find("setup_failure::report(").unwrap());
    }

    #[test]
    fn each_failed_step_names_its_cause() {
        use FolderCheck::*;
        for check in [Writable, NotWritable, NotChecked] {
            assert_eq!(cause(Step::DataFolder, check), Cause::DataFolder);
            for step in [Step::State, Step::WindowConfig, Step::Panic] {
                assert_eq!(cause(step, check), Cause::Internal, "{step:?}");
            }
        }
        assert_eq!(cause(Step::Window, NotWritable), Cause::WebviewFolder);
        assert_eq!(cause(Step::Window, Writable), Cause::Webview);
        assert_eq!(cause(Step::Window, NotChecked), Cause::Webview);
    }

    #[test]
    fn a_failed_window_shows_its_folder_message_and_exits_non_zero() {
        let dialog = Recorder::default();
        handle(&SetupError::new(Step::Window, "E_ACCESSDENIED"), || FolderCheck::NotWritable, &dialog);
        let t = texts();
        assert_eq!(
            *dialog.0.lock().unwrap(),
            vec![(t.title.clone(), t.webview_folder.clone(), t.quit.clone(), EXIT_CODE)]
        );
        assert_ne!(EXIT_CODE, 0);
    }

    #[test]
    fn the_folder_is_checked_only_for_the_window() {
        for step in [Step::DataFolder, Step::State, Step::WindowConfig, Step::Panic] {
            let dialog = Recorder::default();
            handle(&SetupError::new(step, "x"), || panic!("checked for {step:?}"), &dialog);
            let shown = dialog.0.lock().unwrap();
            assert_eq!(shown.len(), 1, "{step:?}");
            assert_eq!(shown[0].1, texts().text(cause(step, FolderCheck::NotChecked)));
        }
        let dialog = Recorder::default();
        handle(&SetupError::new(Step::Window, "x"), || FolderCheck::Writable, &dialog);
        assert_eq!(dialog.0.lock().unwrap()[0].1, texts().webview);
    }

    /// The error's own text (a path, a system message) never reaches the message.
    #[test]
    fn the_detail_is_never_shown() {
        let dialog = Recorder::default();
        let detail = "/home/demo/.local/share/x: Permission denied (os error 13)";
        handle(&SetupError::new(Step::DataFolder, detail), || FolderCheck::NotChecked, &dialog);
        let (title, text, quit, _) = dialog.0.lock().unwrap()[0].clone();
        for shown in [title, text, quit] {
            assert!(!shown.contains("/home/demo") && !shown.contains("os error"), "{shown}");
        }
    }

    #[test]
    fn the_texts_come_from_the_file_the_frontend_shares() {
        let t = texts();
        let file: serde_json::Value = serde_json::from_str(include_str!("../../src/lib/native-dialogs.json")).unwrap();
        let file = &file["setupFailure"];
        assert_eq!(t.title, file["title"].as_str().unwrap());
        assert_eq!(t.quit, file["quit"].as_str().unwrap());
        let causes = [Cause::DataFolder, Cause::WebviewFolder, Cause::Webview, Cause::Internal];
        let keys = ["dataFolder", "webviewFolder", "webview", "internal"];
        for (cause, key) in causes.iter().zip(keys) {
            assert_eq!(t.text(*cause), file[key].as_str().unwrap());
        }
        let mut all: Vec<&str> = causes.iter().map(|c| t.text(*c)).collect();
        all.extend([t.title.as_str(), t.quit.as_str()]);
        for text in &all {
            assert!(!text.trim().is_empty());
            // Fixed texts: no path, no placeholder for one.
            assert!(!text.contains(['/', '\\', '{', '}']), "{text}");
        }
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 6, "every cause has its own text");
        let strings = include_str!("../../src/lib/strings.ts");
        assert!(strings.contains("import nativeDialogs from \"./native-dialogs.json\";"));
    }

    #[test]
    fn a_writable_folder_is_created_and_left_as_found() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a").join("b");
        assert_eq!(check_folder(&folder), FolderCheck::Writable);
        assert!(folder.is_dir());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0, "the probe is removed");
        assert_eq!(check_folder(dir.path()), FolderCheck::Writable);
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_not_writable() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        // A file in the way (WebView2's ERROR_FILE_EXISTS), and a folder under a file.
        assert_eq!(check_folder(&file), FolderCheck::NotWritable);
        assert_eq!(check_folder(&file.join("sub")), FolderCheck::NotWritable);
    }

    /// A read-only folder (Unix modes; root ignores them, so the test says nothing then).
    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_not_writable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ro");
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let writable_anyway = std::fs::write(folder.join("x"), b"x").is_ok();
        let _ = std::fs::remove_file(folder.join("x"));
        if !writable_anyway {
            assert_eq!(check_folder(&folder), FolderCheck::NotWritable);
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// `report` shows the message through the dialog, and contains a panic while it does so
    /// (its fallback ends the process, so only the normal path runs here).
    #[test]
    fn report_shows_the_message_through_the_dialog() {
        let dialog = Recorder::default();
        report(&SetupError::panicked(), || FolderCheck::NotChecked, &dialog);
        assert_eq!(dialog.0.lock().unwrap()[0].1, texts().internal);
        let source = include_str!("setup_failure.rs");
        let body = &source[source.find("pub fn report(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("crate::panics::contain("), "{body}");
        assert!(body.contains("std::process::exit(EXIT_CODE);"), "{body}");
    }

    /// The real dialog: rfd's non-blocking message, attached to no window, one button, and
    /// the process ended with the code once it is answered or cannot be waited for.
    #[test]
    fn the_native_dialog_needs_no_window_and_exits_with_the_code() {
        let source = include_str!("setup_failure.rs");
        let body = &source[source.find("impl FailureDialog for NativeDialog {").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("rfd::AsyncMessageDialog::new()"), "{body}");
        assert!(body.contains("rfd::MessageButtons::OkCustom(message.quit.to_string())"), "{body}");
        assert!(!body.contains("set_parent("), "{body}");
        assert_eq!(body.matches("std::process::exit(code);").count(), 2, "{body}");
    }

    /// `run()`'s setup sends every failure of the start here, and returns `Ok` (an `Err`
    /// makes Tauri panic, which is the silent end this replaces).
    #[test]
    fn the_setup_hook_reports_every_failure() {
        let lib = include_str!("lib.rs");
        let setup = &lib[lib.find("fn setup(app: &mut tauri::App)").unwrap()..];
        let setup = &setup[..setup.find("\n}\n").unwrap()];
        assert!(setup.contains("|| Err(SetupError::panicked())"), "{setup}");
        assert!(setup.contains("setup_failure::report(&error,"), "{setup}");
        assert!(setup.contains("&setup_failure::NativeDialog"), "{setup}");
        assert!(setup.trim_end().ends_with("Ok(())"), "{setup}");
        let start = &lib[lib.find("fn start(app: &mut tauri::App)").unwrap()..];
        let start = &start[..start.find("\n}\n").unwrap()];
        assert!(start.contains("-> Result<(), SetupError>"), "{start}");
        // Every `?` of the start names its step.
        for (at, _) in start.match_indices(")?") {
            let line_start = start[..at].rfind('\n').map_or(0, |i| i + 1);
            let line = &start[line_start..at + 2];
            assert!(line.contains("SetupError"), "a step without its cause: {line}");
        }
    }
}
