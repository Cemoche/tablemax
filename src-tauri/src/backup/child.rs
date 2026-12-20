//! Child processes and secrets (Task 3 of the backup plan): the private run folder, the
//! owner-only password file a dump tool reads, the child process started with a cleared
//! environment, and its bounded, scrubbed stderr log.
//!
//! Where the password lives, and for how long:
//!
//! - In the caller's memory (the job, Task 7) from the keyring read until [`SecretFile::write`]
//!   returns; the job drops it then, except the copy a [`Scrubber`] keeps (memory only) to
//!   blank it out of the tool's stderr until the job ends.
//! - In the content buffer [`SecretFile::write`] builds ([`pgpass_line`] /
//!   [`mysql_option_file`]), dropped before it returns.
//! - In the file `<run dir>/backup-<16 hex>.cred`: created `O_EXCL` (never through a link),
//!   0600 on Unix, in this process's run folder `<base>/<pid>` (both 0700 and checked to be
//!   the user's own on Unix; `<base>` is `$XDG_RUNTIME_DIR/tablemax`, a tmpfs, on Linux and
//!   `$TMPDIR/tablemax` on macOS when that folder is the user's and closed to others, else
//!   `<local data>/run`). It is removed when the [`SecretFile`] is dropped (success,
//!   failure, cancel, panic unwinding), by [`remove_own`] at exit, and by [`sweep`] at the
//!   next start (a crash, a kill), which spares the folders of instances still running.
//! - Never in argv (the tool is given the file's path), in an environment (the child's is a
//!   short allow-list, [`child_env`]; the app's own is not inherited), stdin (null), a log,
//!   an error or a `Debug` output.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use zeroize::Zeroizing;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::Notify;

use super::Platform;
use crate::driver::Canceller;
use crate::error::{AppError, AppResult, ErrorKind};

/// Lines of stderr kept for the job's log: the last ones.
pub const MAX_LOG_LINES: usize = 200;
/// Bytes of stderr kept for the job's log, all lines together.
pub const MAX_LOG_BYTES: usize = 64 * 1024;
/// Bytes kept of one stderr line; the rest of the line is dropped.
pub const MAX_LINE_BYTES: usize = 4 * 1024;
/// What replaces the password wherever a tool would print it.
pub const REDACTED: &str = "<redacted>";
/// How long `--version` may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// Bytes of `--version` output kept (stdout then stderr).
pub const PROBE_MAX_BYTES: usize = 4 * 1024;
/// How long stderr is still read once the tool has exited (a process it left behind may
/// hold the pipe open).
pub const STDERR_DRAIN: Duration = Duration::from_secs(2);

const UNSAFE_PASSWORD: &str = "this password cannot be passed to the dump tool safely";
const CRED_PREFIX: &str = "backup-";
const CRED_SUFFIX: &str = ".cred";

/// The system's per-user private folder for short-lived files, for [`run_dir`]: Linux
/// `$XDG_RUNTIME_DIR` (a tmpfs), macOS `$TMPDIR` (the per-user `/var/folders/…/T`, outside
/// Time Machine). `None` on Windows, where the run folder stays in the local app data.
pub fn default_runtime() -> Option<PathBuf> {
    match Platform::current() {
        Platform::Linux => std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
        Platform::MacOs => std::env::var_os("TMPDIR").map(PathBuf::from),
        Platform::Windows => None,
    }
}

/// A runtime folder may hold the run folder only when it is the user's own (`uid` is the
/// effective user) and neither the group nor others may write in it: otherwise another
/// user could have created `tablemax` there first, or swap what is in it.
#[cfg(unix)]
fn runtime_is_private(uid: u32, mode: u32, euid: u32) -> bool {
    uid == euid && mode & 0o022 == 0
}

/// The run folder (and the per-process folder in it) must be the user's own and owner-only.
#[cfg(unix)]
fn folder_is_ours(uid: u32, mode: u32, euid: u32) -> bool {
    uid == euid && mode & 0o077 == 0
}

#[cfg(unix)]
fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether `runtime` (absolute, a folder) passes [`runtime_is_private`].
fn runtime_usable(runtime: &Path) -> bool {
    if !runtime.is_absolute() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(runtime)
            .is_ok_and(|m| m.is_dir() && runtime_is_private(m.uid(), m.mode() & 0o7777, euid()))
    }
    #[cfg(not(unix))]
    {
        std::fs::metadata(runtime).is_ok_and(|m| m.is_dir())
    }
}

/// Creates `dir` owner-only (an existing one tightened, a link refused), then checks through
/// a descriptor opened without following a link that it is a folder of this user, 0700.
fn private_folder(dir: &Path) -> std::io::Result<()> {
    crate::private_fs::create_private_dir_all(dir)?;
    crate::private_fs::restrict_mode(dir, 0o700)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)?;
        let m = f.metadata()?;
        if !m.is_dir() || !folder_is_ours(m.uid(), m.mode() & 0o7777, euid()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the folder belongs to another user or is open to others",
            ));
        }
    }
    #[cfg(not(unix))]
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a folder"));
    }
    Ok(())
}

/// This process's private run folder, `<base>/<pid>`: `<runtime>/tablemax` when `runtime`
/// ([`default_runtime`]) is absolute and [`runtime_is_private`], else `<local_data>/run`.
/// Both levels are created owner-only and checked to be this user's own, 0700 (Unix).
/// One folder per running instance, so one app's start-up [`sweep`] never removes another's
/// password file. Blocking.
pub fn run_dir(runtime: Option<PathBuf>, local_data: &Path) -> AppResult<PathBuf> {
    let base = match runtime {
        Some(r) if runtime_usable(&r) => r.join("tablemax"),
        _ => local_data.join("run"),
    };
    let dir = base.join(std::process::id().to_string());
    for d in [&base, &dir] {
        private_folder(d).map_err(|e| {
            AppError::new(ErrorKind::Io, format!("cannot prepare the private folder {}: {e}", d.display()))
        })?;
    }
    Ok(dir)
}

fn is_cred(name: &str) -> bool {
    name.starts_with(CRED_PREFIX) && name.ends_with(CRED_SUFFIX)
}

fn remove_creds(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        if entry.file_name().to_str().is_some_and(is_cred) {
            // `remove_file` on a link removes the link, never its target.
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Whether a process with this id runs (an access refusal counts as running).
pub fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        if pid <= 0 {
            return false;
        }
        // SAFETY: signal 0 only checks that the process exists.
        let found = unsafe { libc::kill(pid, 0) } == 0;
        found || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: plain Win32 calls on a handle opened here and closed before returning.
        unsafe {
            let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                return false;
            }
            let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            running
        }
    }
}

/// At start (Task 6 calls it from `setup`, before any backup can run): removes the password
/// files a crashed earlier run left. `run_dir` is this instance's [`run_dir`]: its own
/// leftovers go (a recycled pid), and so does the folder of every instance whose process
/// is gone; a live instance's folder is left alone. Errors are ignored: what cannot be
/// removed now is tried again at the next start.
pub fn sweep(run_dir: &Path) {
    remove_creds(run_dir);
    let Some(base) = run_dir.parent() else { return };
    remove_creds(base);
    let own = std::process::id();
    let Ok(entries) = std::fs::read_dir(base) else { return };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        if pid != own && !pid_alive(pid) {
            // Never follows a link: a link is removed, not its target.
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// At exit (Task 6 calls it after the transfers shut down): removes this instance's run
/// folder and what is left in it.
pub fn remove_own(run_dir: &Path) {
    let _ = std::fs::remove_dir_all(run_dir);
}

/// The file format the tool reads its password from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretFormat {
    /// libpq's password file (`passfile=` in the connection string).
    PgPass,
    /// A MySQL / MariaDB option file (`--defaults-file=`).
    MySqlOptions,
}

fn check_password(password: &str) -> AppResult<()> {
    if password.contains(['\n', '\r', '\0']) {
        return Err(AppError::new(ErrorKind::Invalid, UNSAFE_PASSWORD));
    }
    Ok(())
}

fn pgpass_escape(password: &str) -> String {
    password.replace('\\', "\\\\").replace(':', "\\:")
}

fn mysql_escape(password: &str) -> String {
    password.replace('\\', "\\\\").replace('"', "\\\"")
}

/// The one line of a libpq password file matching any server: `*:*:*:*:<password>`, `\` and
/// `:` escaped. A password with a line break or a NUL is refused (`Invalid`).
pub fn pgpass_line(password: &str) -> AppResult<Zeroizing<String>> {
    check_password(password)?;
    let escaped = Zeroizing::new(pgpass_escape(password));
    Ok(Zeroizing::new(format!("*:*:*:*:{}\n", escaped.as_str())))
}

/// A MySQL / MariaDB option file giving the password to the client: `\` and `"` escaped in a
/// double-quoted value. A password with a line break or a NUL is refused (`Invalid`).
pub fn mysql_option_file(password: &str) -> AppResult<Zeroizing<String>> {
    check_password(password)?;
    let escaped = Zeroizing::new(mysql_escape(password));
    Ok(Zeroizing::new(format!("[client]\npassword=\"{}\"\n", escaped.as_str())))
}

/// The password file of one job. It holds no copy of the password in memory: `Debug` prints
/// the path only. Dropping it removes the file.
pub struct SecretFile {
    path: PathBuf,
}

impl SecretFile {
    /// Writes the password in `format` to a new owner-only file of `dir` (the run folder).
    /// Blocking: call it in `spawn_blocking`.
    pub fn write(dir: &Path, format: SecretFormat, password: &str) -> AppResult<SecretFile> {
        let content = match format {
            SecretFormat::PgPass => pgpass_line(password)?,
            SecretFormat::MySqlOptions => mysql_option_file(password)?,
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = dir.join(format!("{CRED_PREFIX}{}{CRED_SUFFIX}", &id[..16]));
        let fail = |e: std::io::Error| {
            AppError::new(ErrorKind::Io, format!("cannot write the password file in {}: {e}", dir.display()))
        };
        let mut file = crate::private_fs::create_new_private_file(&path).map_err(fail)?;
        // From here the file exists: the guard removes it if the write fails.
        let secret = SecretFile { path };
        file.write_all(content.as_bytes()).map_err(fail)?;
        drop(content);
        Ok(secret)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl fmt::Debug for SecretFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretFile").field("path", &self.path).finish()
    }
}

impl Drop for SecretFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What to start: the tool, its arguments (never a password), its whole environment and its
/// working folder (the run folder).
#[derive(Debug, Clone)]
pub struct ChildSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, OsString)>,
    pub cwd: PathBuf,
}

/// The whole environment of a dump tool: an allow-list, nothing of the app's own (`PGHOST`,
/// `PGPASSWORD`, `PGSERVICE`, `MYSQL_PWD`, `LD_PRELOAD`… never reach it). `PATH` is the
/// tool's folder plus the system's; `HOME` (and `TEMP` / `TMP` on Windows) is the run folder,
/// so no `~/.pgpass`, `~/.my.cnf` or `~/.pg_service.conf` of the user is read;
/// `MYSQL_TEST_LOGIN_FILE` names a file that does not exist there (no `.mylogin.cnf`).
/// `sys` reads the app's environment (Windows: `SystemRoot`, `SystemDrive`).
pub fn child_env(
    p: Platform,
    tool_dir: &Path,
    run_dir: &Path,
    sys: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<(String, OsString)> {
    let windows = p == Platform::Windows;
    let (list_sep, dir_sep) = if windows { (";", "\\") } else { (":", "/") };
    let mut path = OsString::from(tool_dir.as_os_str());
    let root = if windows { sys("SystemRoot") } else { None };
    if windows {
        if let Some(root) = &root {
            path.push(list_sep);
            path.push(root);
            path.push("\\System32");
        }
    } else {
        path.push(":/usr/bin:/bin");
    }
    let mut login_file = OsString::from(run_dir.as_os_str());
    login_file.push(dir_sep);
    login_file.push("none");
    let mut env = vec![
        ("PATH".to_string(), path),
        ("LC_ALL".to_string(), OsString::from("C")),
        ("LANG".to_string(), OsString::from("C")),
        ("HOME".to_string(), run_dir.as_os_str().to_owned()),
        ("MYSQL_TEST_LOGIN_FILE".to_string(), login_file),
    ];
    if windows {
        if let Some(root) = root {
            env.push(("SystemRoot".to_string(), root));
        }
        if let Some(drive) = sys("SystemDrive") {
            env.push(("SystemDrive".to_string(), drive));
        }
        env.push(("TEMP".to_string(), run_dir.as_os_str().to_owned()));
        env.push(("TMP".to_string(), run_dir.as_os_str().to_owned()));
    }
    env
}

/// Blanks the password out of a tool's output: the password as typed and as written in the
/// password files (escaped) become [`REDACTED`]. Keeps its copy in memory only; `Debug`
/// never prints it. Its copies, and the unscrubbed text of a line, are wiped when dropped.
pub struct Scrubber {
    needles: Vec<Zeroizing<String>>,
}

impl Scrubber {
    pub fn new(secret: Option<&str>) -> Scrubber {
        let mut needles = Vec::new();
        if let Some(s) = secret.filter(|s| !s.is_empty()) {
            // Longest first: an escaped form contains pieces of the raw one.
            for n in [mysql_escape(s), pgpass_escape(s), s.to_string()].map(Zeroizing::new) {
                if !needles.contains(&n) {
                    needles.push(n);
                }
            }
            needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
        }
        Scrubber { needles }
    }

    /// Bytes of the longest form it blanks (0 when it blanks nothing).
    pub fn longest(&self) -> usize {
        self.needles.first().map_or(0, |n| n.len())
    }

    pub fn clean(&self, line: &str) -> String {
        let mut out = Zeroizing::new(line.to_string());
        for n in &self.needles {
            if out.contains(n.as_str()) {
                out = Zeroizing::new(out.replace(n.as_str(), REDACTED));
            }
        }
        out.as_str().to_string()
    }
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrubber").field("armed", &!self.needles.is_empty()).finish_non_exhaustive()
    }
}

/// The last lines of a tool's stderr: at most [`MAX_LOG_LINES`] lines and [`MAX_LOG_BYTES`]
/// bytes, each line cut to [`MAX_LINE_BYTES`]; the oldest go first.
#[derive(Debug, Default)]
pub struct LogRing {
    lines: std::collections::VecDeque<String>,
    bytes: usize,
}

impl LogRing {
    pub fn new() -> LogRing {
        LogRing::default()
    }

    pub fn push(&mut self, line: &str) {
        let line = cut(line, MAX_LINE_BYTES);
        self.bytes += line.len();
        self.lines.push_back(line.to_string());
        while self.lines.len() > MAX_LOG_LINES || self.bytes > MAX_LOG_BYTES {
            match self.lines.pop_front() {
                Some(old) => self.bytes -= old.len(),
                None => break,
            }
        }
    }

    pub fn lines(&self) -> Vec<String> {
        self.lines.iter().cloned().collect()
    }
}

/// `s` cut to at most `max` bytes on a character boundary.
fn cut(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Splits a byte stream into lines, each kept to `cap` bytes (the rest of a longer line is
/// dropped, so a tool printing without line breaks cannot grow memory).
struct LineSplitter {
    current: Vec<u8>,
    cap: usize,
}

impl LineSplitter {
    fn new(cap: usize) -> LineSplitter {
        LineSplitter { current: Vec::new(), cap }
    }

    fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(String)) {
        for &b in bytes {
            if b == b'\n' {
                emit(self.take());
            } else if self.current.len() < self.cap {
                self.current.push(b);
            }
        }
    }

    fn finish(&mut self, mut emit: impl FnMut(String)) {
        if !self.current.is_empty() {
            emit(self.take());
        }
    }

    fn take(&mut self) -> String {
        let mut line = std::mem::take(&mut self.current);
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        String::from_utf8_lossy(&line).into_owned()
    }
}

/// A tool's stderr as scrubbed lines of at most [`MAX_LINE_BYTES`]: a line is read up to
/// [`MAX_LINE_BYTES`] plus the longest form of the password, scrubbed, and only then cut,
/// so a password crossing the cap is blanked before anything of it is kept.
struct StderrLines<'a> {
    scrub: &'a Scrubber,
    split: LineSplitter,
}

impl<'a> StderrLines<'a> {
    fn new(scrub: &'a Scrubber) -> StderrLines<'a> {
        StderrLines { scrub, split: LineSplitter::new(MAX_LINE_BYTES + scrub.longest()) }
    }

    fn clean(scrub: &Scrubber, line: &str) -> String {
        cut(&scrub.clean(line), MAX_LINE_BYTES).to_string()
    }

    fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(String)) {
        let scrub = self.scrub;
        self.split.feed(bytes, |l| emit(Self::clean(scrub, &l)));
    }

    fn finish(&mut self, mut emit: impl FnMut(String)) {
        let scrub = self.scrub;
        self.split.finish(|l| emit(Self::clean(scrub, &l)));
    }
}

/// How a tool ended. `log` is the scrubbed tail of its stderr.
#[derive(Debug, Clone, PartialEq)]
pub struct ChildExit {
    pub success: bool,
    pub code: Option<i32>,
    pub killed: bool,
    pub log: Vec<String>,
}

#[derive(Debug, Default)]
struct KillSwitch {
    fired: AtomicBool,
    notify: Notify,
}

impl KillSwitch {
    fn fire(&self) {
        if !self.fired.swap(true, Ordering::SeqCst) {
            // A permit is stored when nobody waits yet: `wait` sees it when it starts.
            self.notify.notify_one();
        }
    }
}

struct Killer(Arc<KillSwitch>);

#[async_trait]
impl Canceller for Killer {
    async fn cancel(&self) -> AppResult<()> {
        self.0.fire();
        Ok(())
    }
}

/// A running dump tool. It runs in its own process group on Unix and in its own job object on
/// Windows: a kill reaches what it started too (a Scoop or Chocolatey shim's real tool).
/// Dropped before [`Running::wait`] returned (a panic, an aborted task), the tool and its
/// group / job are killed. If the app itself dies, the tool dies with it: on Linux by
/// `PR_SET_PDEATHSIG`, on Windows because the job is closed with the app's last handle
/// (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`). macOS has neither: a tool outlives a crashed app.
#[derive(Debug)]
pub struct Running {
    child: Child,
    /// The tool's process group / job and whether it was reaped, shared with every
    /// [`TreeKiller`]: checked and changed under its lock.
    tree: Arc<std::sync::Mutex<Tree>>,
    kill: Arc<KillSwitch>,
    program: PathBuf,
}

/// How often [`Running::wait`] reaps: `try_wait` under the tree's lock, so a
/// [`TreeKiller`] never signals a pid the system may have given to another process.
const REAP_POLL: Duration = Duration::from_millis(20);

fn lock_tree(tree: &std::sync::Mutex<Tree>) -> std::sync::MutexGuard<'_, Tree> {
    tree.lock().unwrap_or_else(|e| e.into_inner())
}

/// Kills a running tool's tree synchronously, from any thread (app exit:
/// `Transfers::shutdown`). Does nothing once the tool was reaped or its `Running` dropped.
#[derive(Clone)]
pub struct TreeKiller(Arc<std::sync::Mutex<Tree>>);

impl TreeKiller {
    pub fn kill_now(&self) {
        let tree = lock_tree(&self.0);
        if !tree.reaped {
            signal_tree(&tree);
        }
    }
}

impl fmt::Debug for TreeKiller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TreeKiller").finish_non_exhaustive()
    }
}

/// The tool as the relay of a backup through SSH sees it (#316): see [`Running::probe`].
#[derive(Clone)]
pub struct ToolProbe {
    pid: u32,
    tree: Arc<std::sync::Mutex<Tree>>,
}

impl fmt::Debug for ToolProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolProbe").field("pid", &self.pid).finish_non_exhaustive()
    }
}

impl crate::relay::ToolProcess for ToolProbe {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn reaped(&self) -> bool {
        lock_tree(&self.tree).reaped
    }

    fn contains(&self, pid: u32) -> bool {
        #[cfg(windows)]
        {
            let tree = lock_tree(&self.tree);
            !tree.reaped && tree.job.contains(pid)
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            false
        }
    }
}

fn spawn_error(program: &Path, e: std::io::Error) -> AppError {
    AppError::new(ErrorKind::Io, format!("cannot start {}: {e}", program.display()))
}

/// What a kill must reach besides the tool itself.
#[derive(Debug)]
struct Tree {
    pid: Option<u32>,
    /// The tool was waited for (or its `Running` dropped, after a kill): its pid and group
    /// id may belong to another process now, nothing is signalled any more.
    reaped: bool,
    #[cfg(windows)]
    job: JobObject,
}

impl Tree {
    /// Puts the tool just started in its own job object (Windows); on failure the tool is
    /// killed and nothing runs uncontained.
    fn of(child: &mut Child, program: &Path) -> AppResult<Tree> {
        let pid = child.id();
        #[cfg(windows)]
        {
            match JobObject::for_child(child) {
                Ok(job) => Ok(Tree { pid, reaped: false, job }),
                Err(e) => {
                    let _ = child.start_kill();
                    Err(AppError::new(ErrorKind::Io, format!("cannot contain {}: {e}", program.display())))
                }
            }
        }
        #[cfg(not(windows))]
        {
            let _ = program;
            Ok(Tree { pid, reaped: false })
        }
    }
}

/// A Windows job object that kills its processes when it is terminated or when its last
/// handle closes (a drop, or the app's end, crash included).
#[cfg(windows)]
#[derive(Debug)]
struct JobObject(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: a job object handle may be used and closed from any thread.
#[cfg(windows)]
unsafe impl Send for JobObject {}
// SAFETY: as above; the handle is only read.
#[cfg(windows)]
unsafe impl Sync for JobObject {}

#[cfg(windows)]
impl JobObject {
    fn for_child(child: &Child) -> std::io::Result<JobObject> {
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
        };
        let process = child.raw_handle().ok_or_else(|| std::io::Error::other("the tool already ended"))?;
        // SAFETY: Win32 calls on a job created here (closed by `Drop`) and on the child's own
        // process handle, which tokio keeps open while `child` lives.
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = JobObject(handle);
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            if AssignProcessToJobObject(job.0, process.cast()) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }
    }

    /// Whether process `pid` is in this job (the tool, or a process it started: a shim's
    /// real tool). Only the app assigns processes to the job. False when it cannot be told.
    fn contains(&self, pid: u32) -> bool {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::IsProcessInJob;
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: a process handle opened here for a query and closed once; the job handle
        // is open until `Drop`; `inside` is a BOOL the call writes.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return false;
            }
            let mut inside = 0;
            let ok = IsProcessInJob(process, self.0, &mut inside);
            CloseHandle(process);
            ok != 0 && inside != 0
        }
    }

    fn terminate(&self) {
        // SAFETY: the handle is open until `Drop`.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for JobObject {
    fn drop(&mut self) {
        // SAFETY: closes the handle created in `for_child`, once.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn command(spec: &ChildSpec) -> Command {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (OsStr::new(k), v.as_os_str())))
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(target_os = "linux")]
    {
        let parent = std::process::id();
        // SAFETY: between fork and exec only async-signal-safe calls run (prctl, getppid).
        // The death signal follows the THREAD that spawns: call `Running::spawn` from an async
        // task (a runtime worker lives as long as the runtime), never from `spawn_blocking`,
        // whose idle threads exit.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // The app died before the signal was armed: do not run orphaned.
                if libc::getppid() != parent as libc::pid_t {
                    return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Signals the tool's process group (Unix) or terminates its job (Windows). Called under
/// the tree's lock while it is not reaped: its pid, and so its group id, cannot belong to
/// anyone else yet.
fn signal_tree(tree: &Tree) {
    #[cfg(windows)]
    tree.job.terminate();
    #[cfg(unix)]
    if let Some(pid) = tree.pid.and_then(|p| libc::pid_t::try_from(p).ok()).filter(|p| *p > 0) {
        // SAFETY: sends SIGKILL to the process group the tool leads (`process_group(0)`).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = tree;
}

/// Kills the tool and its group / job unless it was reaped.
fn kill_tree(child: &mut Child, tree: &std::sync::Mutex<Tree>) {
    let tree = lock_tree(tree);
    if !tree.reaped {
        signal_tree(&tree);
        let _ = child.start_kill();
    }
}

impl Running {
    /// Starts the tool: no shell, arguments as given, the environment of `spec` only, stdin
    /// and stdout null (the tool writes its output file itself), stderr read by `wait`.
    /// The error names the tool's path, never its arguments.
    pub fn spawn(spec: &ChildSpec) -> AppResult<Running> {
        Self::spawn_to(spec, Stdio::null())
    }

    /// [`Self::spawn`] with `stdout` as the tool's standard output (a backup's part file,
    /// given as an open handle so the tool never opens a path the app does not hold).
    pub fn spawn_to(spec: &ChildSpec, stdout: Stdio) -> AppResult<Running> {
        let mut cmd = command(spec);
        cmd.stdout(stdout).stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(|e| spawn_error(&spec.program, e))?;
        let tree = Tree::of(&mut child, &spec.program)?;
        Ok(Running {
            tree: Arc::new(std::sync::Mutex::new(tree)),
            child,
            kill: Arc::new(KillSwitch::default()),
            program: spec.program.clone(),
        })
    }

    pub fn id(&self) -> Option<u32> {
        lock_tree(&self.tree).pid
    }

    /// What the SSH relay of the job asks about the tool (`relay::ToolProcess`): its pid,
    /// whether it was reaped (read under the tree's lock, where [`Running::wait`] reaps it),
    /// and on Windows whether a process is in its job object. `None` once it has no pid.
    pub fn probe(&self) -> Option<ToolProbe> {
        Some(ToolProbe {
            pid: self.id()?,
            tree: self.tree.clone(),
        })
    }

    /// A synchronous kill of the tool's tree (see [`TreeKiller`]).
    pub fn tree_killer(&self) -> TreeKiller {
        TreeKiller(self.tree.clone())
    }

    /// Kills the tool (and its group) through [`Running::wait`]: idempotent, a cancel after
    /// the tool ended does nothing.
    pub fn killer(&self) -> Arc<dyn Canceller> {
        Arc::new(Killer(self.kill.clone()))
    }

    /// Waits for the tool and for the end of its stderr (at most [`STDERR_DRAIN`] after it
    /// exited), each line scrubbed, kept in the log and handed to `on_line`.
    pub async fn wait(
        mut self,
        scrub: &Scrubber,
        on_line: &mut (dyn FnMut(&str) + Send),
    ) -> AppResult<ChildExit> {
        let mut stderr = self.child.stderr.take();
        let mut ring = LogRing::new();
        let mut splitter = StderrLines::new(scrub);
        let mut buf = vec![0u8; 8 * 1024];
        let mut status = None;
        let mut killed = false;
        let mut drain_until = tokio::time::Instant::now() + Duration::from_secs(86_400);
        let kill = self.kill.clone();
        let mut reap = tokio::time::interval(REAP_POLL);
        reap.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut handle = |line: String| {
            ring.push(&line);
            on_line(&line);
        };
        loop {
            if status.is_some() && stderr.is_none() {
                break;
            }
            tokio::select! {
                read = read_some(stderr.as_mut(), &mut buf), if stderr.is_some() => match read {
                    Ok(n) if n > 0 => splitter.feed(&buf[..n], &mut handle),
                    _ => stderr = None,
                },
                _ = reap.tick(), if status.is_none() => {
                    // Reaped under the tree's lock: a `TreeKiller` sees `reaped` set before
                    // the pid can be reused.
                    let mut tree = lock_tree(&self.tree);
                    match self.child.try_wait() {
                        Ok(Some(s)) => {
                            tree.reaped = true;
                            status = Some(s);
                            drain_until = tokio::time::Instant::now() + STDERR_DRAIN;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            return Err(AppError::new(
                                ErrorKind::Io,
                                format!("lost {}: {e}", self.program.display()),
                            ));
                        }
                    }
                }
                _ = kill.notify.notified(), if status.is_none() && !killed => {
                    killed = true;
                    kill_tree(&mut self.child, &self.tree);
                }
                _ = tokio::time::sleep_until(drain_until), if status.is_some() && stderr.is_some() => {
                    stderr = None;
                }
            }
        }
        splitter.finish(&mut handle);
        let status = status.expect("the loop ends once the tool exited");
        Ok(ChildExit { success: status.success(), code: status.code(), killed, log: ring.lines() })
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        kill_tree(&mut self.child, &self.tree);
        // Tokio reaps a dropped child on its own, at a time we do not see: from here on
        // nothing may signal its pid.
        lock_tree(&self.tree).reaped = true;
    }
}

async fn read_some<R: AsyncRead + Unpin>(r: Option<&mut R>, buf: &mut [u8]) -> std::io::Result<usize> {
    match r {
        Some(r) => r.read(buf).await,
        None => std::future::pending().await,
    }
}

/// Reads all of `r`, keeping the first `max` bytes.
async fn read_capped<R: AsyncRead + Unpin>(r: Option<R>, max: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let Some(mut r) = r else { return kept };
    let mut buf = [0u8; 1024];
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        let room = max.saturating_sub(kept.len());
        kept.extend_from_slice(&buf[..n.min(room)]);
    }
    kept
}

/// `<program> --version` with the same cleared environment as a dump: its stdout then its
/// stderr, cut to [`PROBE_MAX_BYTES`]. Killed after [`PROBE_TIMEOUT`].
pub async fn probe_version(program: &Path, run_dir: &Path) -> AppResult<String> {
    probe_within(program, run_dir, PROBE_TIMEOUT).await
}

async fn probe_within(program: &Path, run_dir: &Path, limit: Duration) -> AppResult<String> {
    let tool_dir = program.parent().unwrap_or(Path::new(""));
    let spec = ChildSpec {
        program: program.to_path_buf(),
        args: vec![OsString::from("--version")],
        env: child_env(Platform::current(), tool_dir, run_dir, &|k| std::env::var_os(k)),
        cwd: run_dir.to_path_buf(),
    };
    let mut cmd = command(&spec);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| spawn_error(program, e))?;
    let tree = Tree::of(&mut child, program)?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let reaped = AtomicBool::new(false);
    let run = async {
        let (out, err, status) = tokio::join!(
            read_capped(out, PROBE_MAX_BYTES),
            read_capped(err, PROBE_MAX_BYTES),
            async {
                let s = child.wait().await;
                reaped.store(true, Ordering::SeqCst);
                s
            }
        );
        (out, err, status)
    };
    let answer = tokio::time::timeout(limit, run).await;
    let Ok((mut out, err, status)) = answer else {
        if !reaped.load(Ordering::SeqCst) {
            signal_tree(&tree);
            let _ = child.start_kill();
        }
        return Err(AppError::new(
            ErrorKind::Io,
            format!("{} did not answer --version in time", program.display()),
        ));
    };
    let status = status.map_err(|e| spawn_error(program, e))?;
    out.extend_from_slice(&err);
    out.truncate(PROBE_MAX_BYTES);
    let text = String::from_utf8_lossy(&out).into_owned();
    if !status.success() && text.trim().is_empty() {
        return Err(AppError::new(ErrorKind::Io, format!("{} --version failed", program.display())));
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "p:a\\ss\"w'o#rd ;$x";

    #[test]
    fn pgpass_escapes_colon_and_backslash() {
        assert_eq!(pgpass_line(HOSTILE).unwrap().as_str(), "*:*:*:*:p\\:a\\\\ss\"w'o#rd ;$x\n");
        assert_eq!(pgpass_line("plain").unwrap().as_str(), "*:*:*:*:plain\n");
    }

    #[test]
    fn mysql_option_value_escapes_quotes_and_backslash() {
        assert_eq!(
            mysql_option_file(HOSTILE).unwrap().as_str(),
            "[client]\npassword=\"p:a\\\\ss\\\"w'o#rd ;$x\"\n"
        );
    }

    #[test]
    fn newline_or_nul_refused() {
        for bad in ["a\nb", "a\rb", "a\0b"] {
            for e in [pgpass_line(bad).unwrap_err(), mysql_option_file(bad).unwrap_err()] {
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert_eq!(e.message, UNSAFE_PASSWORD);
            }
            let dir = tempfile::tempdir().unwrap();
            assert!(SecretFile::write(dir.path(), SecretFormat::PgPass, bad).is_err());
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "nothing written");
        }
    }

    #[cfg(unix)]
    fn mode(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    #[test]
    fn secret_file_is_0600_in_0700_dir() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let dir = run_dir(None, data.path()).unwrap();
        assert_eq!(dir, data.path().join("run").join(std::process::id().to_string()));
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
        let f = SecretFile::write(&dir, SecretFormat::MySqlOptions, HOSTILE).unwrap();
        assert_eq!(mode(f.path()), 0o600);
        assert_eq!(f.path().parent().unwrap(), dir);
        let name = f.path().file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("backup-") && name.ends_with(".cred") && name.len() == 7 + 16 + 5, "{name}");
        assert_eq!(std::fs::read_to_string(f.path()).unwrap(), mysql_option_file(HOSTILE).unwrap().as_str());
        drop(f);
        // An existing, more open folder is brought back to 0700.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(run_dir(None, data.path()).unwrap(), dir);
        assert_eq!(mode(&dir), 0o700);
        // A link in its place is refused, its target untouched.
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::set_permissions(elsewhere.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let data2 = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), data2.path().join("run")).unwrap();
        assert!(run_dir(None, data2.path()).is_err());
        assert_eq!(mode(elsewhere.path()), 0o755);
    }

    #[test]
    fn secret_file_refuses_an_existing_name() {
        let dir = tempfile::tempdir().unwrap();
        let a = SecretFile::write(dir.path(), SecretFormat::PgPass, "x").unwrap();
        let b = SecretFile::write(dir.path(), SecretFormat::PgPass, "x").unwrap();
        assert_ne!(a.path(), b.path(), "a fresh random name each time");
    }

    #[test]
    fn secret_file_removed_on_drop_and_by_sweep() {
        let dir = tempfile::tempdir().unwrap();
        let f = SecretFile::write(dir.path(), SecretFormat::PgPass, "pw").unwrap();
        let path = f.path().to_path_buf();
        assert!(path.exists());
        drop(f);
        assert!(!path.exists());
        // Left behind by a crash: the sweep removes it, and only it.
        let f = SecretFile::write(dir.path(), SecretFormat::PgPass, "pw").unwrap();
        let left = f.path().to_path_buf();
        std::mem::forget(f);
        std::fs::write(dir.path().join("other.txt"), "keep").unwrap();
        std::fs::write(dir.path().join("backup-x.part"), "keep").unwrap();
        sweep(dir.path());
        assert!(!left.exists());
        assert!(dir.path().join("other.txt").exists());
        assert!(dir.path().join("backup-x.part").exists());
        sweep(&dir.path().join("missing"));
    }

    #[test]
    fn secret_file_removed_when_a_panic_unwinds() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let r = std::panic::catch_unwind(move || {
            let _f = SecretFile::write(&d, SecretFormat::PgPass, "pw").unwrap();
            panic!("job panicked");
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn secret_file_debug_has_no_password() {
        let dir = tempfile::tempdir().unwrap();
        let f = SecretFile::write(dir.path(), SecretFormat::PgPass, "hunter-secret").unwrap();
        let shown = format!("{f:?} {:?}", Scrubber::new(Some("hunter-secret")));
        assert!(!shown.contains("hunter"), "{shown}");
        assert!(shown.contains("backup-"));
    }

    #[test]
    fn run_dir_prefers_xdg_runtime() {
        let rt = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let pid = std::process::id().to_string();
        let dir = run_dir(Some(rt.path().to_path_buf()), data.path()).unwrap();
        assert_eq!(dir, rt.path().join("tablemax").join(&pid));
        assert!(dir.is_dir());
        // A relative runtime folder is not trusted.
        let dir = run_dir(Some(PathBuf::from("relative")), data.path()).unwrap();
        assert_eq!(dir, data.path().join("run").join(&pid));
    }

    #[test]
    fn windows_env_keeps_system_root() {
        let sys = |k: &str| match k {
            "SystemRoot" => Some(OsString::from("C:\\Windows")),
            "SystemDrive" => Some(OsString::from("C:")),
            "PGPASSWORD" | "PATH" | "USERPROFILE" => Some(OsString::from("leak")),
            _ => None,
        };
        let env = child_env(Platform::Windows, Path::new("C:\\PG\\bin"), Path::new("C:\\run"), &sys);
        let get = |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.to_str().unwrap().to_string());
        assert_eq!(get("PATH").unwrap(), "C:\\PG\\bin;C:\\Windows\\System32");
        assert_eq!(get("SystemRoot").unwrap(), "C:\\Windows");
        assert_eq!(get("SystemDrive").unwrap(), "C:");
        assert_eq!(get("TEMP").unwrap(), "C:\\run");
        assert_eq!(get("TMP").unwrap(), "C:\\run");
        assert_eq!(get("HOME").unwrap(), "C:\\run");
        assert_eq!(get("MYSQL_TEST_LOGIN_FILE").unwrap(), "C:\\run\\none");
        let names: Vec<&str> = env.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["PATH", "LC_ALL", "LANG", "HOME", "MYSQL_TEST_LOGIN_FILE", "SystemRoot", "SystemDrive", "TEMP", "TMP"]
        );
        let unix = child_env(Platform::Linux, Path::new("/opt/pg/bin"), Path::new("/run/u/tablemax"), &sys);
        assert_eq!(
            unix,
            vec![
                ("PATH".to_string(), OsString::from("/opt/pg/bin:/usr/bin:/bin")),
                ("LC_ALL".to_string(), OsString::from("C")),
                ("LANG".to_string(), OsString::from("C")),
                ("HOME".to_string(), OsString::from("/run/u/tablemax")),
                ("MYSQL_TEST_LOGIN_FILE".to_string(), OsString::from("/run/u/tablemax/none")),
            ]
        );
    }

    #[test]
    fn scrubber_blanks_raw_and_escaped_forms() {
        let s = Scrubber::new(Some(HOSTILE));
        let line = format!("a {HOSTILE} b {} c {}", pgpass_escape(HOSTILE), mysql_escape(HOSTILE));
        let clean = s.clean(&line);
        assert_eq!(clean, "a <redacted> b <redacted> c <redacted>");
        assert_eq!(Scrubber::new(None).clean("x"), "x");
        assert_eq!(Scrubber::new(Some("")).clean("x"), "x");
    }

    #[test]
    fn log_ring_bounds_lines_and_bytes() {
        let mut r = LogRing::new();
        for i in 0..1000 {
            r.push(&format!("line {i}"));
        }
        let lines = r.lines();
        assert_eq!(lines.len(), MAX_LOG_LINES);
        assert_eq!(lines[0], "line 800");
        let mut r = LogRing::new();
        for _ in 0..100 {
            r.push(&"é".repeat(10_000));
        }
        let lines = r.lines();
        assert!(lines.iter().map(String::len).sum::<usize>() <= MAX_LOG_BYTES);
        assert!(lines.iter().all(|l| l.len() <= MAX_LINE_BYTES));
    }

    #[test]
    fn splitter_caps_long_lines() {
        let mut s = LineSplitter::new(MAX_LINE_BYTES);
        let mut out = Vec::new();
        let mut long = vec![b'x'; MAX_LINE_BYTES * 3];
        long.extend_from_slice(b"\r\nnext");
        s.feed(&long, |l| out.push(l));
        s.finish(|l| out.push(l));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].len(), MAX_LINE_BYTES);
        assert_eq!(out[1], "next");
    }

    // ---- with a fake tool (a `/bin/sh` script; run through `/bin/sh`, so the script file is
    // never executed directly and no "text file busy" race with other tests' forks) ----

    #[cfg(unix)]
    struct Fake {
        dir: tempfile::TempDir,
        run: PathBuf,
    }

    #[cfg(unix)]
    impl Fake {
        fn new() -> Fake {
            let dir = tempfile::tempdir().unwrap();
            let run = run_dir(None, dir.path()).unwrap();
            Fake { dir, run }
        }

        fn spec(&self, script: &str) -> ChildSpec {
            let path = self.dir.path().join("tool.sh");
            std::fs::write(&path, script).unwrap();
            ChildSpec {
                program: PathBuf::from("/bin/sh"),
                args: vec![path.into_os_string()],
                env: child_env(Platform::current(), Path::new("/nonexistent-tool-dir"), &self.run, &|_| None),
                cwd: self.run.clone(),
            }
        }

        async fn run(&self, script: &str, scrub: &Scrubber) -> (ChildExit, Vec<String>) {
            let running = Running::spawn(&self.spec(script)).unwrap();
            let mut seen = Vec::new();
            let exit = running.wait(scrub, &mut |l| seen.push(l.to_string())).await.unwrap();
            (exit, seen)
        }
    }

    /// Variables a shell adds to the environment of what it runs.
    #[cfg(unix)]
    const SHELL_OWN: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_"];

    #[cfg(unix)]
    const ENV_CHILD: &str = "TABLEMAX_TEST_BACKUP_ENV_CHILD";

    /// Runs in a copy of the test binary whose own environment is hostile (see
    /// [`env_is_whitelist_only`]): the tool must see none of it.
    #[cfg(unix)]
    #[tokio::test]
    async fn env_is_whitelist_only() {
        if std::env::var_os(ENV_CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["backup::child::tests::env_is_whitelist_only", "--exact", "--nocapture", "--test-threads=1"])
                .env(ENV_CHILD, "1")
                .env("PGHOST", "evil.example")
                .env("PGPASSWORD", "leaked")
                .env("PGSERVICE", "evil")
                .env("MYSQL_PWD", "leaked")
                .env("LD_PRELOAD", "")
                .env("HOME", "/home/demo")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && stdout.contains("env-checked"),
                "child failed: {:?}\n{stdout}\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        assert_eq!(std::env::var("PGPASSWORD").unwrap(), "leaked", "the hostile environment is set");
        let fake = Fake::new();
        let (exit, _) = fake.run("exec env >&2\n", &Scrubber::new(None)).await;
        assert!(exit.success, "{exit:?}");
        let mut names = Vec::new();
        for line in &exit.log {
            let (name, value) = line.split_once('=').unwrap();
            if SHELL_OWN.contains(&name) {
                continue;
            }
            names.push(name.to_string());
            if name == "HOME" {
                assert_eq!(Path::new(value), fake.run);
            }
        }
        names.sort();
        assert_eq!(names, ["HOME", "LANG", "LC_ALL", "MYSQL_TEST_LOGIN_FILE", "PATH"]);
        println!("env-checked");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdin_is_null_and_cwd_private() {
        let fake = Fake::new();
        let script = "pwd -P >&2\nif read x; then echo \"stdin:$x\" >&2; else echo stdin-eof >&2; fi\necho to-stdout\n";
        let (exit, seen) = fake.run(script, &Scrubber::new(None)).await;
        assert!(exit.success);
        assert_eq!(Path::new(&exit.log[0]), fake.run.canonicalize().unwrap());
        assert_eq!(exit.log[1], "stdin-eof");
        assert_eq!(exit.log.len(), 2, "stdout is not read: {:?}", exit.log);
        assert_eq!(seen, exit.log);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_ring_and_scrub() {
        let fake = Fake::new();
        // The password goes into the script through a file of the test, never argv.
        std::fs::write(fake.dir.path().join("pw"), HOSTILE).unwrap();
        let pw = fake.dir.path().join("pw");
        let script = format!(
            "p=$(cat '{}')\ni=0\nwhile [ $i -lt 1000 ]; do echo \"line $i auth $p\" >&2; i=$((i+1)); done\nexit 3\n",
            pw.display()
        );
        let (exit, seen) = fake.run(&script, &Scrubber::new(Some(HOSTILE))).await;
        assert!(!exit.success);
        assert_eq!(exit.code, Some(3));
        assert!(!exit.killed);
        assert_eq!(exit.log.len(), MAX_LOG_LINES);
        assert_eq!(exit.log[0], "line 800 auth <redacted>");
        assert_eq!(seen.len(), 1000);
        assert!(seen.iter().chain(&exit.log).all(|l| !l.contains(HOSTILE) && !l.contains("ss\"w")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn kill_stops_within_a_second() {
        let fake = Fake::new();
        // `sleep` in the background holds stderr open: only a group kill ends it.
        let running = Running::spawn(&fake.spec("sleep 30 &\nsleep 30\n")).unwrap();
        let killer = running.killer();
        let start = std::time::Instant::now();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            killer.cancel().await.unwrap();
            killer.cancel().await.unwrap();
        });
        let exit = running.wait(&Scrubber::new(None), &mut |_| {}).await.unwrap();
        assert!(exit.killed && !exit.success, "{exit:?}");
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancel_before_wait_and_after_exit() {
        let fake = Fake::new();
        let running = Running::spawn(&fake.spec("sleep 30\n")).unwrap();
        running.killer().cancel().await.unwrap();
        let exit = tokio::time::timeout(Duration::from_secs(5), running.wait(&Scrubber::new(None), &mut |_| {}))
            .await
            .unwrap()
            .unwrap();
        assert!(exit.killed);
        let running = Running::spawn(&fake.spec("exit 0\n")).unwrap();
        let killer = running.killer();
        let exit = running.wait(&Scrubber::new(None), &mut |_| {}).await.unwrap();
        assert!(exit.success && !exit.killed);
        killer.cancel().await.unwrap();
    }

    #[cfg(unix)]
    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return false;
        }
        // A zombie nobody reaped yet (in a container without an init) is dead too.
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => !stat.rsplit_once(')').is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
            Err(_) => true,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn drop_kills_the_child() {
        let fake = Fake::new();
        let pidfile = fake.dir.path().join("pid");
        let script = format!("sleep 30 &\necho $! > '{}'\nwait\n", pidfile.display());
        let running = Running::spawn(&fake.spec(&script)).unwrap();
        let tool = running.id().unwrap() as i32;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let grandchild: i32 = loop {
            if let Ok(s) = std::fs::read_to_string(&pidfile)
                && let Ok(p) = s.trim().parse()
            {
                break p;
            }
            assert!(std::time::Instant::now() < deadline, "the tool never started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        drop(running);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while alive(tool) || alive(grandchild) {
            assert!(std::time::Instant::now() < deadline, "still alive after drop");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_error_names_the_tool_not_the_args() {
        let fake = Fake::new();
        let mut spec = fake.spec("");
        spec.program = PathBuf::from("/nonexistent/pg_dump");
        spec.args = vec![OsString::from("--dbname=secret-arg")];
        let e = Running::spawn(&spec).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.contains("/nonexistent/pg_dump") && !e.message.contains("secret-arg"), "{}", e.message);
    }

    /// Writes an executable fake tool; a "text file busy" spawn (another test forked while
    /// the file was open for writing) is retried.
    #[cfg(unix)]
    async fn probe_fake(fake: &Fake, script: &str, limit: Duration) -> AppResult<String> {
        use std::os::unix::fs::PermissionsExt;
        let path = fake.dir.path().join("pg_dump");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        for _ in 0..20 {
            match probe_within(&path, &fake.run, limit).await {
                Err(e) if e.message.contains("busy") => tokio::time::sleep(Duration::from_millis(50)).await,
                r => return r,
            }
        }
        panic!("text file stayed busy");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_version_reads_output_and_times_out() {
        let fake = Fake::new();
        let out = probe_fake(&fake, "#!/bin/sh\necho \"pg_dump (PostgreSQL) 16.2 $1\"\necho warn >&2\n", PROBE_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(out, "pg_dump (PostgreSQL) 16.2 --version\nwarn\n");
        let big = probe_fake(&fake, "#!/bin/sh\nhead -c 100000 /dev/zero | tr '\\0' x\n", PROBE_TIMEOUT).await.unwrap();
        assert_eq!(big.len(), PROBE_MAX_BYTES);
        let start = std::time::Instant::now();
        let e = probe_fake(&fake, "#!/bin/sh\nsleep 30\n", Duration::from_millis(300)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(probe_fake(&fake, "#!/bin/sh\nexit 1\n", PROBE_TIMEOUT).await.is_err());
    }

    // ---- review of #961 ----

    /// A password that crosses the line cap is scrubbed before the line is cut.
    #[cfg(unix)]
    #[tokio::test]
    async fn scrub_happens_before_the_line_is_cut() {
        let fake = Fake::new();
        std::fs::write(fake.dir.path().join("pw"), HOSTILE).unwrap();
        let script = format!(
            "p=$(cat '{}')\nprintf '%*s' {} '' | tr ' ' x >&2\nprintf '%s\\n' \"$p\" >&2\n",
            fake.dir.path().join("pw").display(),
            MAX_LINE_BYTES - 6
        );
        let (exit, seen) = fake.run(&script, &Scrubber::new(Some(HOSTILE))).await;
        assert!(exit.success);
        for line in seen.iter().chain(&exit.log) {
            assert!(line.len() <= MAX_LINE_BYTES);
            assert!(!line.contains("p:a"), "a piece of the password escaped the scrub");
        }
        assert!(exit.log[0].ends_with("<redac"), "{}", &exit.log[0][MAX_LINE_BYTES - 12..]);
    }

    #[cfg(unix)]
    #[test]
    fn foreign_or_open_folders_are_refused() {
        let me = 1000;
        assert!(runtime_is_private(me, 0o700, me));
        assert!(runtime_is_private(me, 0o755, me), "readable by others is fine for the parent");
        assert!(!runtime_is_private(0, 0o700, me), "another user's runtime folder (su without -)");
        assert!(!runtime_is_private(me, 0o1777, me), "a world-writable /tmp");
        assert!(!runtime_is_private(me, 0o770, me), "group-writable");
        assert!(!runtime_is_private(me, 0o700, 0), "root (sudo -E) with the user's folder");
        assert!(folder_is_ours(me, 0o700, me));
        assert!(!folder_is_ours(1001, 0o700, me), "pre-created by another user");
        assert!(!folder_is_ours(me, 0o750, me));
        // The real refusals: a runtime folder another user owns falls back to the local data.
        let data = tempfile::tempdir().unwrap();
        if euid() != 0 {
            let dir = run_dir(Some(PathBuf::from("/")), data.path()).unwrap();
            assert!(dir.starts_with(data.path()), "{}", dir.display());
        }
    }

    /// A runtime folder other users can write to is not used.
    #[cfg(unix)]
    #[test]
    fn open_runtime_dir_falls_back() {
        use std::os::unix::fs::PermissionsExt;
        let rt = tempfile::tempdir().unwrap();
        std::fs::set_permissions(rt.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let data = tempfile::tempdir().unwrap();
        let dir = run_dir(Some(rt.path().to_path_buf()), data.path()).unwrap();
        assert!(dir.starts_with(data.path().join("run")), "{}", dir.display());
        assert!(!rt.path().join("tablemax").exists());
    }

    /// Each instance has its own folder; the start-up sweep spares live instances' files.
    #[cfg(unix)]
    #[test]
    fn run_dir_is_per_process_and_sweep_spares_live_instances() {
        let data = tempfile::tempdir().unwrap();
        let dir = run_dir(None, data.path()).unwrap();
        assert_eq!(dir, data.path().join("run").join(std::process::id().to_string()));
        let base = data.path().join("run");
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let dead = gone.id();
        gone.wait().unwrap();
        let live = std::os::unix::process::parent_id();
        for pid in [dead, live] {
            std::fs::create_dir(base.join(pid.to_string())).unwrap();
            std::fs::write(base.join(pid.to_string()).join("backup-0123456789abcdef.cred"), "x").unwrap();
        }
        let mine = SecretFile::write(&dir, SecretFormat::PgPass, "pw").unwrap();
        let mine_path = mine.path().to_path_buf();
        std::mem::forget(mine);
        sweep(&dir);
        assert!(!base.join(dead.to_string()).exists(), "a dead instance's folder is removed");
        assert!(base.join(live.to_string()).join("backup-0123456789abcdef.cred").exists(), "a live one is kept");
        assert!(!mine_path.exists(), "this instance's own leftovers are removed");
        remove_own(&dir);
        assert!(!dir.exists(), "removed at exit");
    }

    #[cfg(target_os = "linux")]
    const APP_CHILD: &str = "TABLEMAX_TEST_BACKUP_APP_CHILD";

    /// The app dies without dropping anything (a crash, a SIGKILL): its tool dies with it.
    #[cfg(target_os = "linux")]
    #[test]
    fn tool_dies_with_the_app() {
        if let Some(pidfile) = std::env::var_os(APP_CHILD) {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(async {
                let fake = Fake::new();
                let running = Running::spawn(&fake.spec("sleep 30\n")).unwrap();
                std::fs::write(&pidfile, running.id().unwrap().to_string()).unwrap();
                // Leave without any destructor, as a crash would.
                std::process::exit(0);
            });
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["backup::child::tests::tool_dies_with_the_app", "--exact", "--test-threads=1"])
            .env(APP_CHILD, &pidfile)
            .status()
            .unwrap();
        assert!(status.success());
        let tool: i32 = std::fs::read_to_string(&pidfile).unwrap().trim().parse().unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while alive(tool) {
            assert!(std::time::Instant::now() < deadline, "the tool outlived the app");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const SHIM: &str = "TABLEMAX_TEST_BACKUP_SHIM";
    const SHIM_PIDFILE: &str = "TABLEMAX_TEST_BACKUP_SHIM_PIDFILE";

    fn this_test_binary(name: &str) -> Vec<OsString> {
        ["--exact", "--test-threads=1", "--nocapture"]
            .iter()
            .map(OsString::from)
            .chain(std::iter::once(OsString::from(format!("backup::child::tests::{name}"))))
            .collect()
    }

    /// Plays a shim (Scoop, Chocolatey) and the real tool behind it, when a test asks for it;
    /// does nothing in an ordinary run.
    #[test]
    fn shim_helper() {
        match std::env::var(SHIM).as_deref() {
            Ok("parent") => {
                let mut real = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(this_test_binary("shim_helper"))
                    .env(SHIM, "tool")
                    .spawn()
                    .unwrap();
                std::fs::write(std::env::var_os(SHIM_PIDFILE).unwrap(), real.id().to_string()).unwrap();
                let _ = real.wait();
            }
            Ok("tool") => std::thread::sleep(Duration::from_secs(30)),
            _ => {}
        }
    }

    fn test_alive(pid: u32) -> bool {
        #[cfg(unix)]
        return alive(pid as i32);
        #[cfg(windows)]
        return pid_alive(pid);
    }

    /// Cancel, and a drop, end the process a shim started too (Unix: the group; Windows:
    /// the job object).
    #[tokio::test]
    async fn cancel_and_drop_end_a_shims_child() {
        for cancel in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let run = run_dir(None, dir.path()).unwrap();
            let pidfile = dir.path().join("real.pid");
            let exe = std::env::current_exe().unwrap();
            let mut env = child_env(Platform::current(), exe.parent().unwrap(), &run, &|k| std::env::var_os(k));
            env.push((SHIM.to_string(), OsString::from("parent")));
            env.push((SHIM_PIDFILE.to_string(), pidfile.clone().into_os_string()));
            let spec = ChildSpec { program: exe, args: this_test_binary("shim_helper"), env, cwd: run.clone() };
            let running = Running::spawn(&spec).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            let real: u32 = loop {
                if let Ok(s) = std::fs::read_to_string(&pidfile)
                    && let Ok(p) = s.trim().parse()
                {
                    break p;
                }
                assert!(std::time::Instant::now() < deadline, "the shim never started its tool");
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            if cancel {
                let killer = running.killer();
                killer.cancel().await.unwrap();
                let exit = tokio::time::timeout(Duration::from_secs(5), running.wait(&Scrubber::new(None), &mut |_| {}))
                    .await
                    .expect("cancel ends the wait")
                    .unwrap();
                assert!(exit.killed);
            } else {
                drop(running);
            }
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while test_alive(real) {
                assert!(std::time::Instant::now() < deadline, "the shim's tool survived (cancel: {cancel})");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}
