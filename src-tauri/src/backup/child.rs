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
//!   0600 on Unix, in the run folder (0700 on Unix; `$XDG_RUNTIME_DIR/tablemax`, a tmpfs, on
//!   Linux when it exists). It is removed when the [`SecretFile`] is dropped (success,
//!   failure, cancel, panic unwinding) and by [`sweep`] at the next start (a crash, a kill).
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

/// The private run folder: `<runtime>/tablemax` when the system has a per-user runtime folder
/// (`$XDG_RUNTIME_DIR` on Linux, an absolute path), else `<local_data>/run`. Created 0700 on
/// Unix, an existing one tightened to 0700; a symbolic link there is refused. Blocking.
pub fn run_dir(runtime: Option<PathBuf>, local_data: &Path) -> AppResult<PathBuf> {
    let dir = match runtime {
        Some(r) if r.is_absolute() => r.join("tablemax"),
        _ => local_data.join("run"),
    };
    let fail = |e: std::io::Error| {
        AppError::new(ErrorKind::Io, format!("cannot prepare the private folder {}: {e}", dir.display()))
    };
    crate::private_fs::create_private_dir_all(&dir).map_err(fail)?;
    let meta = std::fs::symlink_metadata(&dir).map_err(fail)?;
    if !meta.is_dir() {
        return Err(fail(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a folder")));
    }
    crate::private_fs::restrict_mode(&dir, 0o700).map_err(fail)?;
    Ok(dir)
}

/// Removes the password files a previous run left in `run_dir` (a crash, a kill). Errors
/// are ignored: a file that cannot be removed now is tried again at the next start.
pub fn sweep(run_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(run_dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with(CRED_PREFIX) && name.ends_with(CRED_SUFFIX) {
            // `remove_file` on a link removes the link, never its target.
            let _ = std::fs::remove_file(entry.path());
        }
    }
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
pub fn pgpass_line(password: &str) -> AppResult<String> {
    check_password(password)?;
    Ok(format!("*:*:*:*:{}\n", pgpass_escape(password)))
}

/// A MySQL / MariaDB option file giving the password to the client: `\` and `"` escaped in a
/// double-quoted value. A password with a line break or a NUL is refused (`Invalid`).
pub fn mysql_option_file(password: &str) -> AppResult<String> {
    check_password(password)?;
    Ok(format!("[client]\npassword=\"{}\"\n", mysql_escape(password)))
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
/// never prints it.
pub struct Scrubber {
    needles: Vec<String>,
}

impl Scrubber {
    pub fn new(secret: Option<&str>) -> Scrubber {
        let mut needles = Vec::new();
        if let Some(s) = secret.filter(|s| !s.is_empty()) {
            // Longest first: an escaped form contains pieces of the raw one.
            for n in [mysql_escape(s), pgpass_escape(s), s.to_string()] {
                if !needles.contains(&n) {
                    needles.push(n);
                }
            }
            needles.sort_by_key(|n| std::cmp::Reverse(n.len()));
        }
        Scrubber { needles }
    }

    pub fn clean(&self, line: &str) -> String {
        let mut out = line.to_string();
        for n in &self.needles {
            if out.contains(n.as_str()) {
                out = out.replace(n.as_str(), REDACTED);
            }
        }
        out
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

/// Splits a byte stream into lines, each kept to [`MAX_LINE_BYTES`] (the rest of a longer
/// line is dropped, so a tool printing without line breaks cannot grow memory).
#[derive(Default)]
struct LineSplitter {
    current: Vec<u8>,
}

impl LineSplitter {
    fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(String)) {
        for &b in bytes {
            if b == b'\n' {
                emit(self.take());
            } else if self.current.len() < MAX_LINE_BYTES {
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

/// A running dump tool. It runs in its own process group on Unix: a kill reaches what it
/// started too. Dropped before [`Running::wait`] returned (a panic, an aborted task), the
/// tool and its group are killed.
#[derive(Debug)]
pub struct Running {
    child: Child,
    pid: Option<u32>,
    /// The tool was waited for: its pid (and group id) may belong to another process now.
    reaped: bool,
    kill: Arc<KillSwitch>,
    program: PathBuf,
}

fn spawn_error(program: &Path, e: std::io::Error) -> AppError {
    AppError::new(ErrorKind::Io, format!("cannot start {}: {e}", program.display()))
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
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Kills the tool and, on Unix, its process group. Only called while the tool has not been
/// reaped: its pid, and so its group id, cannot belong to anyone else yet.
fn kill_tree(child: &mut Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| libc::pid_t::try_from(p).ok()).filter(|p| *p > 0) {
        // SAFETY: sends SIGKILL to the process group the tool leads (`process_group(0)`).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    let _ = pid;
    let _ = child.start_kill();
}

impl Running {
    /// Starts the tool: no shell, arguments as given, the environment of `spec` only, stdin
    /// and stdout null (the tool writes its output file itself), stderr read by `wait`.
    /// The error names the tool's path, never its arguments.
    pub fn spawn(spec: &ChildSpec) -> AppResult<Running> {
        let mut cmd = command(spec);
        cmd.stdout(Stdio::null()).stderr(Stdio::piped());
        let child = cmd.spawn().map_err(|e| spawn_error(&spec.program, e))?;
        Ok(Running {
            pid: child.id(),
            child,
            reaped: false,
            kill: Arc::new(KillSwitch::default()),
            program: spec.program.clone(),
        })
    }

    pub fn id(&self) -> Option<u32> {
        self.pid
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
        let mut splitter = LineSplitter::default();
        let mut buf = vec![0u8; 8 * 1024];
        let mut status = None;
        let mut killed = false;
        let mut drain_until = tokio::time::Instant::now() + Duration::from_secs(86_400);
        let kill = self.kill.clone();
        let mut handle = |line: String| {
            let clean = scrub.clean(&line);
            ring.push(&clean);
            on_line(&clean);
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
                s = self.child.wait(), if status.is_none() => {
                    self.reaped = true;
                    status = Some(s.map_err(|e| {
                        AppError::new(ErrorKind::Io, format!("lost {}: {e}", self.program.display()))
                    })?);
                    drain_until = tokio::time::Instant::now() + STDERR_DRAIN;
                }
                _ = kill.notify.notified(), if status.is_none() && !killed => {
                    killed = true;
                    kill_tree(&mut self.child, self.pid);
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
        if !self.reaped {
            kill_tree(&mut self.child, self.pid);
        }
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
    let pid = child.id();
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
            kill_tree(&mut child, pid);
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
        assert_eq!(pgpass_line(HOSTILE).unwrap(), "*:*:*:*:p\\:a\\\\ss\"w'o#rd ;$x\n");
        assert_eq!(pgpass_line("plain").unwrap(), "*:*:*:*:plain\n");
    }

    #[test]
    fn mysql_option_value_escapes_quotes_and_backslash() {
        assert_eq!(
            mysql_option_file(HOSTILE).unwrap(),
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
        assert_eq!(dir, data.path().join("run"));
        assert_eq!(mode(&dir), 0o700);
        let f = SecretFile::write(&dir, SecretFormat::MySqlOptions, HOSTILE).unwrap();
        assert_eq!(mode(f.path()), 0o600);
        assert_eq!(f.path().parent().unwrap(), dir);
        let name = f.path().file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("backup-") && name.ends_with(".cred") && name.len() == 7 + 16 + 5, "{name}");
        assert_eq!(std::fs::read_to_string(f.path()).unwrap(), mysql_option_file(HOSTILE).unwrap());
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
        let dir = run_dir(Some(rt.path().to_path_buf()), data.path()).unwrap();
        assert_eq!(dir, rt.path().join("tablemax"));
        assert!(dir.is_dir());
        // A relative runtime folder is not trusted.
        let dir = run_dir(Some(PathBuf::from("relative")), data.path()).unwrap();
        assert_eq!(dir, data.path().join("run"));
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
        let mut s = LineSplitter::default();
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
}
