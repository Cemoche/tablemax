//! The backup job (Task 7): a PostgreSQL, MySQL or MariaDB database dumped by the native
//! tool over a direct connection, as a transfer job of kind `JobKind::Backup`.
//!
//! [`start`] checks the request for the engine, registers the job (`Transfers::begin`: the
//! window guard knows it, closing the workspace or quitting cancels it) and reserves the part
//! file next to the chosen one right away (`transfer::file::PartFile`: whether a file at the
//! target is replaced is decided there, right after the dialog), then checks the target, the
//! tool and the arguments with placeholders (a refused TLS combination fails before the
//! keyring is read), reads the password (`SessionManager::backup_password`, right before the
//! run), writes it to the job's password file (`child::SecretFile`) and wipes it, builds the
//! real arguments and spawns the job's task.
//!
//! The dump reaches the part file through the handle its exclusive create returned: on Unix
//! that handle is the tool's stdout (no `--file=` / `--result-file=`: a tool opening a path
//! would follow a link swapped in at the part's name and truncate its target); the gzip reads
//! and writes held handles; the commit syncs, makes owner-only and checks the name through
//! them. Windows keeps the output argument (a text-mode stdout would turn `\n` into
//! `\r\n`): there the part is created without delete sharing, so while the app holds it its
//! name can be neither deleted nor renamed, and no link (Developer Mode lets any user make
//! one) can take its place before the tool opens it.
//! At app exit `Transfers::shutdown` kills the tool synchronously (`child::TreeKiller`), as
//! macOS would otherwise leave it running. A crash of the app (not a quit) leaves the hidden,
//! owner-only `.<name>.<tag>.tablemax-part` next to the target, until the next start sweeps
//! it (`transfer::ledger`, #984).
//!
//! The task starts the tool (`child::Running::spawn`, from the async task: never from
//! `spawn_blocking`, whose short-lived threads would fire Linux's per-thread
//! `PR_SET_PDEATHSIG`), registers its killer as the job's canceller, reports
//! `Progress { bytes, step }` at most every `PROGRESS_EVERY` (the part file's size, the
//! tool's last stderr line as the step), and once the tool exited removes the password file.
//! Success: optional gzip into a second part file (`Compressing`, `total_bytes` known), then
//! the commit (sync, owner-only, move) and `Finished { notes: warnings, log }`. A non-zero
//! exit: `Failed { error, log }` with the cause read from the log ([`classify`]). Cancel:
//! the tool and its process group are killed, `Cancelled`. Every path, a panic included,
//! drops the password file, the uncommitted part files and the process, and sends exactly
//! one final event ([`FinalEvent`]).
//!
//! Where the password lives (see also `child`'s module docs): the `String` returned by
//! `backup_password` lives in `start` until the blocking `SecretFile::write` returns (a few
//! milliseconds, never across the run); a copy stays in the job's `Scrubber` (memory only)
//! until the job ends, to blank it out of the tool's stderr; the file
//! `<run dir>/backup-<16 hex>.cred` (0600 in a 0700 folder) exists from before the tool starts
//! until the tool exited (or the job failed, was cancelled or panicked).
//!
//! Through SSH (Task 8, #316): the tool cannot be given the app's SSH channel, so it dials a
//! loopback relay opened for this one job (`relay::ToolRelay`), right before the tool starts
//! and once the password and the tunnel were obtained. The relay accepts nothing until the
//! tool's pid is known, then forwards only connections whose other end the TOOL's process
//! holds (`peer::is_process`), to the workspace's server through its tunnel (revived if it
//! died, `SessionManager::backup_route`), and is dropped as soon as the tool has exited:
//! its listener and connections end then. TLS stays end to end (the tool's own); the TLS
//! refusals through the relay are `args`' (checked first, with a placeholder relay). When
//! the tool fails, what the relay knows comes first in the error (server unreachable from
//! the SSH server, the tool's sockets unreadable, only other processes' connections).
//!
//! What a local process can do while such a job runs (the port is open for the whole dump,
//! where a MySQL `OneShot` is open for at most `relay::CONNECT_TIMEOUT`): connect to the
//! port, which costs the relay a look at the tool's descriptors and gets the connection
//! dropped unread (another user's process, or this app's own, never passes); keep the
//! accept queue full to slow the tool down. A process of the SAME user can debug the tool
//! (or read its password file): it is not kept out, as it is not of any other part of the
//! app. The tool is reaped by `Running::wait` (its pid released) before the relay is
//! dropped, stderr being drained up to 2 s in between: a connection is forwarded only when
//! the tool was not reaped after its socket was found, so a process that gets the pid then
//! is refused.
//!
//! SQLite (Task 9) is refused here until that task lands.

use std::ffi::OsString;
use std::net::SocketAddr;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

use super::args::{self, ArgsInput, Endpoint, OUTPUT_FILE_PLACEHOLDER, PASSWORD_FILE_PLACEHOLDER, PinnedTls};
use super::child::{self, ChildSpec, Running, Scrubber, SecretFile, SecretFormat};
use super::tools::{self, Choice, TOOL_NOT_USABLE};
use super::preview::{self, Runnable};
use super::{BackupRequest, BackupState, DumpTool, MissingTool, Platform, ToolKind};
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{BackupTarget, SessionManager};
use crate::relay::ToolRelay;
use crate::transfer::file::PartFile;
use crate::transfer::jobs::{Job, JobGuard, JobKind};
use crate::transfer::{EventSink, PROGRESS_EVERY, TransferEvent, TransferStart};

/// The failure a job reports when its task ended without a final event (a panic).
pub const STOPPED_UNEXPECTEDLY: &str = "the backup stopped unexpectedly";
/// SQLite backups come with Task 9.
pub const SQLITE_NOT_YET: &str = "backing up a SQLite database is not available yet";
/// The step before the tool printed anything.
pub const STEP_STARTING: &str = "Starting";
/// The step of the gzip phase.
pub const STEP_COMPRESSING: &str = "Compressing";
/// The tool the preview showed is no longer the one the job would run.
pub const TOOL_CHANGED: &str =
    "the backup tool changed since the backup window showed it: check the window and start again";
/// Characters of a tool line kept as the step.
const MAX_STEP_CHARS: usize = 160;
/// Characters of a tool line kept in an error message.
const MAX_CAUSE_CHARS: usize = 300;
/// Bytes read at once by the compressor.
const GZIP_CHUNK: usize = 64 * 1024;

fn invalid(message: impl Into<String>) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "backup cancelled")
}

fn tool_name(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::PgDump => "pg_dump",
        ToolKind::MysqlDump => "mysqldump",
        ToolKind::MariadbDump => "mariadb-dump",
    }
}

/// No usable tool: `NotFound`, naming the tool and the version needed.
pub fn missing_error(m: &MissingTool) -> AppError {
    let name = tool_name(m.kind);
    AppError::new(
        ErrorKind::NotFound,
        format!(
            "no usable {name} for this server ({}): {name} {} or later is needed (Settings, Backup tools)",
            m.server_version, m.min_version
        ),
    )
}

/// Where the tool connects: the saved host and port, or through SSH the relay at `relay`
/// (the checks before the relay is opened pass `preview::PREVIEW_RELAY`, port 0).
fn endpoint(target: &BackupTarget, relay: SocketAddr) -> Endpoint {
    Endpoint {
        host: target.endpoint_host.clone(),
        port: target.endpoint_port,
        relay: target.through_ssh.then_some(relay),
    }
}

fn build_args(i: &ArgsInput) -> AppResult<Vec<OsString>> {
    match i.tool {
        ToolKind::PgDump => args::pg_dump_args(i),
        ToolKind::MysqlDump | ToolKind::MariadbDump => args::mysqldump_args(i),
    }
}

/// Starts a backup of `workspace_id` into `target` (the path the save dialog returned).
/// Safe mode is the caller's (`SessionManager::backup_guard`, before the dialog). Errors
/// before the job's task starts are returned (no event); after, they are its final event.
pub async fn start(
    mgr: &SessionManager,
    backup: &BackupState,
    workspace_id: &str,
    req: BackupRequest,
    shown_tool: &str,
    target: PathBuf,
    sink: EventSink,
) -> AppResult<TransferStart> {
    let kind = mgr.workspace_kind(workspace_id)?;
    args::check_request(kind, &req)?;
    let run_dir = backup.run_dir()?.to_path_buf();
    let job = mgr.transfers().begin(workspace_id, JobKind::Backup)?;
    // Right after the dialog, before anything that waits on the server or the tools: a file
    // that exists now is the one the dialog confirmed replacing; one that appears later is
    // kept.
    let part = {
        let (target, job) = (target.clone(), Arc::clone(&*job));
        tokio::task::spawn_blocking(move || PartFile::reserve(&target, &job)).await??
    };
    let reached = mgr
        .backup_target(workspace_id, req.database.as_deref())
        .await?;
    let Some(server) = reached.server.clone() else {
        return Err(invalid(SQLITE_NOT_YET));
    };
    let planned = endpoint(&reached, preview::PREVIEW_RELAY);
    let found = backup.tools_or_scan().await?;
    let picked = match tools::choose(&server, &found, req.tool_id.as_deref())? {
        Choice::Missing(m) => return Err(missing_error(&m)),
        picked => picked,
    };
    let database = reached.config.database.clone().unwrap_or_default();
    let args_for = |tool: &DumpTool, endpoint: &Endpoint, secret_file: &Path, output: &Path| -> AppResult<Vec<OsString>> {
        let tool_version = tools::tool_version(tool).ok_or_else(|| invalid(TOOL_NOT_USABLE))?;
        build_args(&ArgsInput {
            tool: tool.kind,
            tool_flavor: tool.flavor,
            tool_version,
            server: &server,
            endpoint,
            user: &reached.config.user,
            database: &database,
            ssl: PinnedTls::new(&reached.config.ssl, reached.tls),
            request: &req,
            secret_file,
            output,
        })
    };
    // Exactly the tool the preview showed (`preview::runnable`: a picked tool the
    // connection's settings refuse falls back to one of its family, with a warning), and
    // every refusal of the arguments (TLS, options) before the keyring is read.
    let Runnable { tool, warnings, .. } = preview::runnable(
        &server,
        &found,
        picked,
        req.tool_id.is_some(),
        |t: &DumpTool| args_for(t, &planned, Path::new(PASSWORD_FILE_PLACEHOLDER), Path::new(OUTPUT_FILE_PLACEHOLDER)),
    )?;
    // Exactly the tool the preview before the dialog showed: one that vanished or changed
    // since (a rescan, a folder removed) is refused rather than replaced.
    if tool.id != shown_tool {
        return Err(invalid(TOOL_CHANGED));
    }

    // The keyring is read here, right before the run; the string is wiped once written.
    let password = mgr.backup_password(workspace_id).await?.map(Zeroizing::new);
    let scrub = Scrubber::new(password.as_deref().map(String::as_str));
    let format = match tool.kind {
        ToolKind::PgDump => SecretFormat::PgPass,
        ToolKind::MysqlDump | ToolKind::MariadbDump => SecretFormat::MySqlOptions,
    };
    let secret = {
        let dir = run_dir.clone();
        tokio::task::spawn_blocking(move || {
            let written = SecretFile::write(&dir, format, password.as_deref().map_or("", String::as_str));
            drop(password);
            written
        })
        .await??
    };
    // Through SSH: the tunnel (revived with the held secret or the keyring when it died),
    // then the job's relay, bound now and serving once the tool is started.
    let relay = if reached.through_ssh {
        let route = mgr.backup_route(workspace_id).await?;
        Some(ToolRelay::open(&route).await?)
    } else {
        None
    };
    let endpoint = endpoint(&reached, relay.as_ref().map_or(preview::PREVIEW_RELAY, ToolRelay::local_addr));
    let argv = output_by_handle(args_for(&tool, &endpoint, secret.path(), part.path())?, tool.kind, part.path())?;
    let program = PathBuf::from(&tool.path);
    let tool_dir = program.parent().map(Path::to_path_buf).unwrap_or_default();
    let spec = ChildSpec {
        env: child::child_env(Platform::current(), &tool_dir, &run_dir, &|k| std::env::var_os(k)),
        program,
        args: argv,
        cwd: run_dir,
    };
    let started = TransferStart {
        job_id: job.id.clone(),
        file_name: target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: target.to_string_lossy().into_owned(),
    };
    let run = Run {
        spec,
        secret,
        part,
        scrub,
        tool: tool.kind,
        gzip: req.gzip,
        relay,
    };
    tokio::spawn(run_job(job, run, warnings, sink));
    Ok(started)
}

/// On Unix the tool writes the dump to its standard output, which is the part file's
/// handle the app holds: its `--file=` / `--result-file=` argument goes, so the tool never
/// opens a path (one swapped for a link would be followed and truncated). Windows keeps it
/// (a text-mode stdout would turn `\n` into `\r\n`; the part's name is locked against
/// delete and rename while the app holds it, `private_fs::create_new_private_rw`).
pub(super) fn output_by_handle(argv: Vec<OsString>, tool: ToolKind, part: &Path) -> AppResult<Vec<OsString>> {
    if cfg!(windows) {
        return Ok(argv);
    }
    let mut option = OsString::from(match tool {
        ToolKind::PgDump => "--file=",
        ToolKind::MysqlDump | ToolKind::MariadbDump => "--result-file=",
    });
    option.push(part.as_os_str());
    let before = argv.len();
    let argv: Vec<OsString> = argv.into_iter().filter(|a| *a != option).collect();
    if argv.len() + 1 != before {
        return Err(AppError::new(ErrorKind::Io, "the dump tool's output argument was not found"));
    }
    Ok(argv)
}

/// What the job's task works with.
struct Run {
    spec: ChildSpec,
    secret: SecretFile,
    part: PartFile,
    scrub: Scrubber,
    tool: ToolKind,
    gzip: bool,
    /// Through SSH: the job's relay, dropped once the tool has exited.
    relay: Option<ToolRelay>,
}

/// Holds the job's guard and sends its one final event: [`Self::send`], or `failed`
/// ([`STOPPED_UNEXPECTEDLY`]) when dropped without it (a panic). The job leaves the registry
/// first either way.
struct FinalEvent {
    job: Option<JobGuard>,
    sink: Option<EventSink>,
}

impl FinalEvent {
    fn job(&self) -> Arc<Job> {
        Arc::clone(self.job.as_ref().expect("held until sent"))
    }

    fn send(mut self, event: TransferEvent) {
        self.job.take();
        if let Some(sink) = self.sink.take() {
            sink(event);
        }
    }
}

impl Drop for FinalEvent {
    fn drop(&mut self) {
        self.job.take();
        if let Some(sink) = self.sink.take() {
            sink(TransferEvent::Failed {
                rows: 0,
                line: None,
                error: AppError::new(ErrorKind::Io, STOPPED_UNEXPECTEDLY),
                log: Vec::new(),
            });
        }
    }
}

/// How a run ended, with the tool's log.
type Outcome = Result<u64, AppError>;

async fn run_job(job: JobGuard, run: Run, warnings: Vec<String>, sink: EventSink) {
    let last = FinalEvent {
        job: Some(job),
        sink: Some(sink.clone()),
    };
    let job = last.job();
    let mut log = Vec::new();
    let outcome = dump(&job, run, &sink, &mut log).await;
    let event = match outcome {
        Ok(bytes) => TransferEvent::Finished {
            rows: 0,
            bytes,
            notes: warnings,
            log,
        },
        Err(e) if e.kind == ErrorKind::Cancelled || job.is_cancelled() => {
            TransferEvent::Cancelled { rows: 0 }
        }
        Err(error) => TransferEvent::Failed {
            rows: 0,
            line: None,
            error,
            log,
        },
    };
    drop(job);
    last.send(event);
}

fn progress(bytes: u64, total_bytes: Option<u64>, step: &str) -> TransferEvent {
    TransferEvent::Progress {
        rows: 0,
        bytes,
        total_bytes,
        step: Some(step.to_string()),
    }
}

/// `s` cut to `max` characters.
fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_string(),
    }
}

fn ticker() -> tokio::time::Interval {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + PROGRESS_EVERY, PROGRESS_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick
}

/// The tool's run, then the gzip and the commit. Owns the password file and the part
/// files: they are gone when it returns (or unwinds), unless committed.
async fn dump(job: &Arc<Job>, run: Run, sink: &EventSink, log: &mut Vec<String>) -> Outcome {
    let Run {
        spec,
        secret,
        part,
        scrub,
        tool,
        gzip,
        mut relay,
    } = run;
    if job.is_cancelled() {
        return Err(cancelled());
    }
    // From the job's own task (see the module docs): never `spawn_blocking`.
    let running = if cfg!(windows) {
        Running::spawn(&spec)?
    } else {
        let stdout = part
            .file()
            .try_clone()
            .map_err(|e| AppError::new(ErrorKind::Io, format!("could not write the file: {e}")))?;
        Running::spawn_to(&spec, std::process::Stdio::from(stdout))?
    };
    if let Some(relay) = relay.as_mut() {
        // Its pid names it only until `wait` below reaps it (on its first poll after the
        // exit, before stderr is drained and the relay dropped): the relay checks `reaped`
        // after each positive peer check (`relay::ToolProcess`).
        let probe = running
            .probe()
            .ok_or_else(|| AppError::new(ErrorKind::Io, "the backup tool has no process id"))?;
        relay.serve(Arc::new(probe));
    }
    let killer = running.killer();
    job.set_canceller(killer.clone());
    // App exit kills it synchronously (no runtime is left to run the canceller then).
    let tree = running.tree_killer();
    let hard = tree.clone();
    job.set_hard_kill(Arc::new(move || hard.kill_now()));
    // A cancel (or exit) raised before the two lines above only set the flag: kill now,
    // synchronously (at exit the async cancel below may never run).
    if job.is_cancelled() {
        tree.kill_now();
        let _ = killer.cancel().await;
    }
    let step = Mutex::new(STEP_STARTING.to_string());
    let mut on_line = |line: &str| {
        let line = line.trim();
        if !line.is_empty() {
            *step.lock().unwrap_or_else(|e| e.into_inner()) = cut(line, MAX_STEP_CHARS);
        }
    };
    let exit = {
        let wait = running.wait(&scrub, &mut on_line);
        tokio::pin!(wait);
        let mut tick = ticker();
        loop {
            tokio::select! {
                exit = &mut wait => break exit,
                _ = tick.tick() => {
                    let now = step.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    sink(progress(part.size(), None, &now));
                }
            }
        }
    };
    // The tool is gone: so are its password file and its relay.
    drop(secret);
    let relay_failure = relay.as_ref().and_then(ToolRelay::failure);
    drop(relay);
    let exit = exit?;
    *log = exit.log;
    if job.is_cancelled() || exit.killed {
        return Err(cancelled());
    }
    if !exit.success {
        return Err(relay_failure.unwrap_or_else(|| classify(tool, log)));
    }
    let done = if gzip {
        compress(job, part, sink).await?
    } else {
        part
    };
    if job.is_cancelled() {
        return Err(cancelled());
    }
    done.commit().await
}

/// Gzips the complete `plain` part into a second part file of the same target (the first
/// is removed), reporting `Compressing` with the total; stops at a cancel.
async fn compress(job: &Arc<Job>, plain: PartFile, sink: &EventSink) -> AppResult<PartFile> {
    let total = plain.size();
    // The first part's rule: a file created at the target during the dump is kept.
    let (plain, gz) = {
        let job = Arc::clone(job);
        tokio::task::spawn_blocking(move || {
            let gz = plain.sibling(&job);
            (plain, gz)
        })
        .await?
    };
    let gz = gz?;
    let read = Arc::new(AtomicU64::new(0));
    sink(progress(0, Some(total), STEP_COMPRESSING));
    let work = {
        let (job, read) = (Arc::clone(job), read.clone());
        tokio::task::spawn_blocking(move || gzip_into(&plain, gz, &job, &read))
    };
    tokio::pin!(work);
    let mut tick = ticker();
    loop {
        tokio::select! {
            done = &mut work => return done?,
            _ = tick.tick() => sink(progress(read.load(SeqCst), Some(total), STEP_COMPRESSING)),
        }
    }
}

fn gzip_into(plain: &PartFile, gz: PartFile, job: &Job, read: &AtomicU64) -> AppResult<PartFile> {
    let io = |e: std::io::Error| AppError::new(ErrorKind::Io, format!("could not compress the backup: {e}"));
    // Both through the handles held since the exclusive create, never by name.
    let mut input = plain.file();
    input.seek(std::io::SeekFrom::Start(0)).map_err(io)?;
    let output = gz.file();
    let mut encoder = flate2::write::GzEncoder::new(
        std::io::BufWriter::with_capacity(GZIP_CHUNK, output),
        flate2::Compression::default(),
    );
    let mut buf = vec![0u8; GZIP_CHUNK];
    loop {
        if job.is_cancelled() {
            return Err(cancelled());
        }
        let n = input.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        encoder.write_all(&buf[..n]).map_err(io)?;
        read.fetch_add(n as u64, SeqCst);
    }
    encoder
        .finish()
        .and_then(|mut w| w.flush())
        .map_err(io)?;
    Ok(gz)
}

/// The cause of a failed dump, read from the tool's (scrubbed) log, last lines first:
/// `Auth` (password refused), `Connection` (server unreachable), `Invalid` (server version
/// refused by the tool), `Query` (lock not obtained in time, missing privilege, or else the
/// last lines).
pub fn classify(tool: ToolKind, log: &[String]) -> AppError {
    let name = tool_name(tool);
    let lines: Vec<&str> = log.iter().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    let find = |needles: &[&str]| {
        lines.iter().rev().find(|l| {
            let lower = l.to_lowercase();
            needles.iter().any(|n| lower.contains(n))
        })
    };
    let with = |kind: ErrorKind, what: &str, line: &str| {
        AppError::new(kind, format!("{what}: {}", cut(line, MAX_CAUSE_CHARS)))
    };
    if let Some(l) = find(&[
        "password authentication failed",
        "(using password:",
        "error: 1045",
        "authentication failed",
        "no password supplied",
        "password is required",
    ]) {
        return with(ErrorKind::Auth, "the server refused the password", l);
    }
    if let Some(l) = find(&[
        "could not connect",
        "connection refused",
        "can't connect to",
        "could not translate host name",
        "unknown mysql server host",
        "unknown server host",
        "no route to host",
        "timeout expired",
        "connection timed out",
        "lost connection to",
        "server closed the connection",
    ]) {
        return with(ErrorKind::Connection, "the server could not be reached", l);
    }
    if let Some(l) = find(&["server version mismatch", "unsupported server version"]) {
        return with(ErrorKind::Invalid, &format!("{name} refused the server's version"), l);
    }
    if let Some(l) = find(&["lock timeout", "could not obtain lock", "lock wait timeout"]) {
        return with(ErrorKind::Query, "a table lock was not obtained in time", l);
    }
    if let Some(l) = find(&["permission denied", "access denied", "privilege"]) {
        return with(ErrorKind::Query, "the account lacks a privilege the backup needs", l);
    }
    let tail: Vec<String> = lines.iter().rev().take(3).rev().map(|l| cut(l, MAX_CAUSE_CHARS)).collect();
    if tail.is_empty() {
        return AppError::new(ErrorKind::Query, format!("{name} failed without a message"));
    }
    AppError::new(ErrorKind::Query, format!("{name} failed: {}", tail.join(" / ")))
}

#[cfg(all(test, unix))]
mod tests {
    //! The job with fake tools (shell scripts registered like real ones: a `--version` line
    //! for the scan, then a behaviour read from a `mode` file next to them) on fake
    //! workspaces (`preview`'s fixture).
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use tokio::sync::mpsc;

    use super::*;
    use crate::backup::preview::tests::{Fx, STAMP, cfg, fixture, insert, request};
    use crate::backup::{BackupFormat, DumpTool};
    use crate::driver::DriverKind;
    use crate::driver::tls::TlsState;
    use crate::secrets::{SecretKey, SecretKind, SecretStore};
    use crate::store::{EnvTag, PasswordMode};

    /// The documented, deliberately hostile fake password of the backup tests.
    const PASSWORD: &str = "p:a\\ss\"w'o#rd ;$x";

    /// The dump goes to stdout (the part file's handle); an output argument is an error.
    const SCRIPT: &str = r#"#!/bin/sh
case "$1" in --version) echo '@VERSION@'; exit 0;; esac
here=$(dirname "$0")
mode=$(cat "$here/mode" 2>/dev/null)
cred=""
for a in "$@"; do
  case "$a" in
    --file=*|--result-file=*) echo "output argument: $a" >&2; exit 8;;
    --defaults-file=*) cred="${a#--defaults-file=}";;
  esac
done
echo "$$" > "$here/pid"
if [ -f "$here/target" ]; then echo theirs > "$(cat "$here/target")"; fi
case "$mode" in
  ok) echo "dumping contents of table public.orders" >&2; printf 'CREATE TABLE orders ();\n'; exit 0;;
  big) i=0; while [ $i -lt 3000 ]; do echo "INSERT INTO t VALUES ($i, 'abcdefghij');"; i=$((i+1)); done; exit 0;;
  fail) printf 'half'; echo "mysqldump: Got error: 1045: Access denied for user 'app'@'10.0.0.1' (using password: YES)" >&2; exit 2;;
  refused) echo 'pg_dump: error: connection to server at "db" (10.0.0.1), port 5432 failed: Connection refused' >&2; exit 1;;
  leak) cat "$cred" >&2; printf 'half'; exit 3;;
  hang) printf 'partial'; echo 'dumping' >&2; exec sleep 60;;
  slow) printf 'partial'; echo 'dumping table one' >&2; sleep 1; printf 'more'; exit 0;;
esac
exit 9
"#;

    /// A fake tool in its own folder, added to the registry; returns it.
    async fn tool(fx: &Fx, folder: &str, file: &str, version: &str) -> DumpTool {
        let dir = fx.dir.path().join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file);
        std::fs::write(&path, SCRIPT.replace("@VERSION@", version)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        fx.state.add_folder(dir).await.unwrap();
        let canonical = std::fs::canonicalize(&path).unwrap();
        fx.state
            .tools
            .last_scan()
            .unwrap()
            .into_iter()
            .find(|t| std::fs::canonicalize(&t.path).ok().as_deref() == Some(canonical.as_path()))
            .expect("the fake tool is found")
    }

    fn mode(t: &DumpTool, mode: &str) {
        let dir = Path::new(&t.path).parent().unwrap();
        std::fs::write(dir.join("mode"), mode).unwrap();
    }

    fn tool_pid(t: &DumpTool) -> Option<i32> {
        let dir = Path::new(&t.path).parent().unwrap();
        std::fs::read_to_string(dir.join("pid")).ok()?.trim().parse().ok()
    }

    async fn pg_tool(fx: &Fx) -> DumpTool {
        tool(fx, "fakepg", "pg_dump", "pg_dump (PostgreSQL) 16.9").await
    }

    async fn my_tool(fx: &Fx) -> DumpTool {
        tool(
            fx,
            "fakemy",
            "mysqldump",
            "mysqldump  Ver 8.0.40 for Linux on x86_64 (MySQL Community Server - GPL)",
        )
        .await
    }

    struct Events {
        rx: mpsc::UnboundedReceiver<TransferEvent>,
        seen: Vec<TransferEvent>,
    }

    fn sink() -> (EventSink, Events) {
        let (tx, rx) = mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |e| {
            let _ = tx.send(e);
        });
        (sink, Events { rx, seen: Vec::new() })
    }

    fn is_final(e: &TransferEvent) -> bool {
        !matches!(e, TransferEvent::Progress { .. })
    }

    impl Events {
        /// Waits for the final event, then checks no second one follows.
        async fn last(&mut self) -> TransferEvent {
            let end = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let e = self.rx.recv().await.expect("a final event");
                    self.seen.push(e.clone());
                    if is_final(&e) {
                        return e;
                    }
                }
            })
            .await
            .expect("the job ends");
            tokio::time::sleep(Duration::from_millis(100)).await;
            while let Ok(e) = self.rx.try_recv() {
                self.seen.push(e);
            }
            assert_eq!(self.seen.iter().filter(|e| is_final(e)).count(), 1, "{:?}", self.seen);
            assert!(is_final(self.seen.last().unwrap()), "nothing after the final event");
            end
        }
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn no_cred_left(fx: &Fx) {
        let run = fx.state.run_dir().unwrap();
        let creds: Vec<String> = files(run).into_iter().filter(|n| n.ends_with(".cred")).collect();
        assert!(creds.is_empty(), "{creds:?}");
    }

    fn out_dir(fx: &Fx) -> PathBuf {
        let dir = fx.dir.path().join("out");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn with_tool(format: BackupFormat, t: &DumpTool) -> BackupRequest {
        let mut r = request(format);
        r.tool_id = Some(t.id.clone());
        r
    }

    fn pg_cfg() -> crate::store::ConnectionConfig {
        let mut c = cfg(DriverKind::Postgres);
        c.password_mode = PasswordMode::None;
        c
    }

    fn my_cfg() -> crate::store::ConnectionConfig {
        let mut c = cfg(DriverKind::MySql);
        c.port = 3306;
        c.password_mode = PasswordMode::None;
        c
    }

    async fn go(fx: &Fx, ws: &str, req: BackupRequest, target: &Path) -> (TransferStart, Events) {
        let (sink, events) = sink();
        let shown = crate::backup::preview::preview(&fx.mgr, &fx.state, ws, &req)
            .await
            .unwrap()
            .tool
            .map(|t| t.id)
            .unwrap_or_default();
        let started = start(&fx.mgr, &fx.state, ws, req, &shown, target.to_path_buf(), sink)
            .await
            .unwrap();
        (started, events)
    }

    #[tokio::test]
    async fn success_commits_the_file_with_warnings_and_log() {
        let fx = fixture();
        let t = my_tool(&fx).await;
        mode(&t, "ok");
        insert(&fx, "w", my_cfg(), "8.4.3", TlsState::Off);
        let target = out_dir(&fx).join(format!("shop-{STAMP}.sql"));
        let (started, mut events) = go(&fx, "w", with_tool(BackupFormat::Plain, &t), &target).await;
        assert_eq!(started.file_name, format!("shop-{STAMP}.sql"));
        let TransferEvent::Finished { bytes, notes, log, .. } = events.last().await else {
            panic!("{:?}", events.seen);
        };
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "CREATE TABLE orders ();\n");
        assert_eq!(bytes, 24);
        assert!(notes.iter().any(|n| n.contains("older than the server")), "{notes:?}");
        assert_eq!(log, ["dumping contents of table public.orders"]);
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "final_file_is_owner_only");
        assert_eq!(files(target.parent().unwrap()), [format!("shop-{STAMP}.sql")]);
        no_cred_left(&fx);
        assert_eq!(fx.mgr.transfers().running("w"), 0);
    }

    #[tokio::test]
    async fn progress_reports_bytes_and_step() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "slow");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.dump");
        let (_, mut events) = go(&fx, "w", with_tool(BackupFormat::Custom, &t), &target).await;
        assert!(matches!(events.last().await, TransferEvent::Finished { bytes: 11, .. }));
        let steps: Vec<(u64, String)> = events
            .seen
            .iter()
            .filter_map(|e| match e {
                TransferEvent::Progress { rows: 0, bytes, total_bytes: None, step: Some(s) } => {
                    Some((*bytes, s.clone()))
                }
                TransferEvent::Progress { .. } => panic!("{e:?}"),
                _ => None,
            })
            .collect();
        assert!(steps.len() >= 2, "{steps:?}");
        assert!(steps.iter().any(|(b, s)| *b == 7 && s == "dumping table one"), "{steps:?}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "partialmore");
    }

    #[tokio::test]
    async fn gzip_compresses_into_a_second_part() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "big");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.sql.gz");
        let mut req = with_tool(BackupFormat::Plain, &t);
        req.gzip = true;
        let (_, mut events) = go(&fx, "w", req, &target).await;
        let TransferEvent::Finished { bytes, .. } = events.last().await else {
            panic!("{:?}", events.seen);
        };
        let gz = std::fs::read(&target).unwrap();
        assert_eq!(bytes, gz.len() as u64);
        let mut plain = String::new();
        flate2::read::GzDecoder::new(&gz[..]).read_to_string(&mut plain).unwrap();
        assert_eq!(plain.lines().count(), 3000);
        assert!(plain.starts_with("INSERT INTO t VALUES (0, 'abcdefghij');\n"));
        let total = plain.len() as u64;
        assert!(
            events.seen.iter().any(|e| matches!(e,
                TransferEvent::Progress { total_bytes: Some(t), step: Some(s), .. }
                    if *t == total && s == STEP_COMPRESSING)),
            "{:?}",
            events.seen
        );
        assert_eq!(files(target.parent().unwrap()), ["shop.sql.gz"]);
    }

    #[tokio::test]
    async fn failure_is_classified_and_leaves_the_old_file() {
        let fx = fixture();
        let t = my_tool(&fx).await;
        mode(&t, "fail");
        insert(&fx, "w", my_cfg(), "8.0.36", TlsState::Off);
        let target = out_dir(&fx).join("shop.sql");
        std::fs::write(&target, "old").unwrap();
        let (_, mut events) = go(&fx, "w", with_tool(BackupFormat::Plain, &t), &target).await;
        let TransferEvent::Failed { error, log, .. } = events.last().await else {
            panic!("{:?}", events.seen);
        };
        assert_eq!(error.kind, ErrorKind::Auth, "{}", error.message);
        assert!(error.message.starts_with("the server refused the password"), "{}", error.message);
        assert_eq!(log.len(), 1);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(files(target.parent().unwrap()), ["shop.sql"]);
        no_cred_left(&fx);

        mode(&t, "refused");
        let (_, mut events) = go(&fx, "w", with_tool(BackupFormat::Plain, &t), &target).await;
        let TransferEvent::Failed { error, .. } = events.last().await else { panic!() };
        assert_eq!(error.kind, ErrorKind::Connection, "{}", error.message);
        assert_eq!(files(target.parent().unwrap()), ["shop.sql"]);
    }

    /// The tool prints its password file: the log and the error carry `<redacted>`, never
    /// the password; the password file is gone afterwards.
    #[tokio::test]
    async fn password_printed_by_the_tool_is_scrubbed() {
        let fx = fixture();
        let t = my_tool(&fx).await;
        mode(&t, "leak");
        let mut c = my_cfg();
        c.password_mode = PasswordMode::Keyring;
        c.id = String::new();
        let saved = fx.mgr.save_connection(c, Some(PASSWORD.into()), None).await.unwrap();
        insert(&fx, "w", saved, "8.0.36", TlsState::Off);
        fx.secrets.gets.store(0, Ordering::SeqCst);
        let target = out_dir(&fx).join("shop.sql");
        let (_, mut events) = go(&fx, "w", with_tool(BackupFormat::Plain, &t), &target).await;
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 1, "read once, right before the run");
        let last = events.last().await;
        let wire = serde_json::to_string(&events.seen).unwrap();
        assert!(!wire.contains("w'o#rd") && !wire.contains("p:a"), "{wire}");
        let TransferEvent::Failed { log, .. } = last else { panic!("{last:?}") };
        assert!(log.iter().any(|l| l == &format!("password=\"{}\"", child::REDACTED)), "{log:?}");
        no_cred_left(&fx);
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn cancel_kills_and_leaves_no_file() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "hang");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.dump");
        std::fs::write(&target, "old").unwrap();
        let (started, mut events) = go(&fx, "w", with_tool(BackupFormat::Custom, &t), &target).await;
        // Wait for the tool to have written its part.
        tokio::time::timeout(Duration::from_secs(10), async {
            while tool_pid(&t).is_none() || files(target.parent().unwrap()).len() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let pid = tool_pid(&t).unwrap();
        let at = Instant::now();
        fx.mgr.transfers().cancel(&started.job_id).await.unwrap();
        assert!(matches!(events.last().await, TransferEvent::Cancelled { rows: 0 }));
        assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
        // SAFETY: signal 0 only checks whether the process exists.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "the tool was killed");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(files(target.parent().unwrap()), ["shop.dump"]);
        no_cred_left(&fx);
    }

    /// A panic in the job's task (here: the sink, at the first progress) still kills the
    /// tool, removes the part and the password file, and sends one `failed`.
    #[tokio::test]
    async fn panic_sends_one_failure_and_cleans_up() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "hang");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.dump");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let sink: EventSink = Arc::new(move |e: TransferEvent| {
            if matches!(e, TransferEvent::Progress { .. }) && !fired.swap(true, Ordering::SeqCst) {
                panic!("sink failure");
            }
            let _ = tx.send(e);
        });
        start(&fx.mgr, &fx.state, "w", with_tool(BackupFormat::Custom, &t), &t.id, target.clone(), sink)
            .await
            .unwrap();
        let e = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap().unwrap();
        let TransferEvent::Failed { error, .. } = e else { panic!("{e:?}") };
        assert_eq!(error.message, STOPPED_UNEXPECTEDLY);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rx.try_recv().is_err(), "one final event");
        let pid = tool_pid(&t).unwrap();
        // SAFETY: signal 0 only checks whether the process exists.
        assert!(unsafe { libc::kill(pid, 0) } != 0, "the tool was killed");
        assert!(files(target.parent().unwrap()).is_empty());
        no_cred_left(&fx);
        assert_eq!(fx.mgr.transfers().running("w"), 0);
    }

    #[tokio::test]
    async fn refusals_come_before_anything_is_created() {
        let fx = fixture();
        insert(&fx, "pg", pg_cfg(), "17.2", TlsState::Off);
        let dir = out_dir(&fx);
        let (sink, _events) = sink();
        let e = start(&fx.mgr, &fx.state, "pg", request(BackupFormat::Custom), "", dir.join("a.dump"), sink.clone())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
        assert!(e.message.contains("pg_dump 17 or later"), "{}", e.message);
        // A custom archive of MySQL, SQLite, SSH: refused.
        insert(&fx, "my", my_cfg(), "8.0.36", TlsState::Off);
        let e = start(&fx.mgr, &fx.state, "my", request(BackupFormat::Custom), "", dir.join("a.sql"), sink.clone())
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let mut lite = cfg(DriverKind::Sqlite);
        lite.sqlite_path = Some("/data/app.db".into());
        insert(&fx, "lite", lite, "3.45.1", TlsState::NotApplicable);
        let e = start(&fx.mgr, &fx.state, "lite", request(BackupFormat::SqliteFile), "", dir.join("a.sqlite"), sink.clone())
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, SQLITE_NOT_YET));
        // Through SSH, a check the tool cannot make through the relay (MySQL `VerifyFull`):
        // refused before the keyring, the tunnel, the relay or any process.
        my_tool(&fx).await;
        let mut ssh = my_cfg();
        ssh.ssl = crate::driver::tls::SslConfig {
            mode: crate::driver::tls::SslMode::VerifyFull,
            ca_file: Some("/data/ca.pem".into()),
            ..Default::default()
        };
        ssh.password_mode = PasswordMode::Keyring;
        ssh.ssh = Some(crate::store::SshSettings {
            host: "bastion.example.test".into(),
            port: None,
            user: None,
            auth: crate::store::SshAuth::Agent,
            key_file: None,
            secret_mode: PasswordMode::None,
        });
        insert(&fx, "ssh", ssh, "8.0.36", TlsState::Verified);
        let e = start(&fx.mgr, &fx.state, "ssh", request(BackupFormat::Plain), "", dir.join("a.sql"), sink)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        assert!(e.message.contains("through the SSH tunnel"), "{}", e.message);
        assert!(files(&dir).is_empty());
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 0);
    }

    /// Safe mode: a protected (`prod`) connection is refused before anything without
    /// `confirmed` (the command calls this first: no dialog, keyring read or process).
    #[tokio::test]
    async fn prod_needs_confirmation() {
        let fx = fixture();
        let mut prod = pg_cfg();
        prod.env_tag = EnvTag::Prod;
        prod.password_mode = PasswordMode::Keyring;
        prod.id = String::new();
        let saved = fx.mgr.save_connection(prod, Some(PASSWORD.into()), None).await.unwrap();
        insert(&fx, "prod", saved, "16.4", TlsState::Off);
        fx.secrets.gets.store(0, Ordering::SeqCst);
        let e = fx.mgr.backup_guard("prod", false).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::ConfirmationRequired, "0"));
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 0);
        fx.mgr.backup_guard("prod", true).await.unwrap();
        insert(&fx, "local", pg_cfg(), "16.4", TlsState::Off);
        fx.mgr.backup_guard("local", false).await.unwrap();
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn backup_password_reads_the_keyring_by_the_connect_rules() {
        let fx = fixture();
        let mut c = pg_cfg();
        c.password_mode = PasswordMode::Keyring;
        c.id = String::new();
        let saved = fx.mgr.save_connection(c, Some(PASSWORD.into()), None).await.unwrap();
        insert(&fx, "w", saved, "16.4", TlsState::Off);
        fx.secrets.gets.store(0, Ordering::SeqCst);
        assert_eq!(fx.mgr.backup_password("w").await.unwrap().as_deref(), Some(PASSWORD));
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 1);
        // No password mode: nothing read.
        insert(&fx, "none", pg_cfg(), "16.4", TlsState::Off);
        assert_eq!(fx.mgr.backup_password("none").await.unwrap(), None);
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 1);
        // An unsaved Keyring workspace (no stored row) never reads the keyring.
        fx.secrets
            .inner
            .set(&SecretKey::new("c1", SecretKind::DbPassword), PASSWORD)
            .unwrap();
        let mut unsaved = pg_cfg();
        unsaved.password_mode = PasswordMode::Keyring;
        insert(&fx, "unsaved", unsaved, "16.4", TlsState::Off);
        assert_eq!(fx.mgr.backup_password("unsaved").await.unwrap_err().kind, ErrorKind::Auth);
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 1);
    }

    /// The gzip part keeps the first part's rule: a file created at a target that did not
    /// exist when the dialog closed is kept, and the backup fails saying so.
    #[tokio::test]
    async fn file_created_during_the_dump_is_kept() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "big");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.sql.gz");
        std::fs::write(Path::new(&t.path).parent().unwrap().join("target"), target.as_os_str().as_encoded_bytes()).unwrap();
        let mut req = with_tool(BackupFormat::Plain, &t);
        req.gzip = true;
        let (_, mut events) = go(&fx, "w", req, &target).await;
        let TransferEvent::Failed { error, .. } = events.last().await else {
            panic!("{:?}", events.seen);
        };
        assert!(error.message.contains("was created meanwhile"), "{}", error.message);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "theirs\n");
        assert_eq!(files(target.parent().unwrap()), ["shop.sql.gz"]);
    }

    /// The job runs the tool the preview showed: when the tool `choose` picks is refused by
    /// the arguments (a mysqldump before 5.7.11 cannot set its TLS mode), the preview falls
    /// back to the next tool of the family, and so does the job, instead of failing
    /// `Invalid` after the save dialog.
    #[tokio::test]
    async fn job_runs_the_tool_the_preview_showed() {
        let fx = fixture();
        let old = tool(&fx, "my57", "mysqldump", "mysqldump  Ver 5.7.5 Distrib 5.7.5, for Linux (x86_64)").await;
        mode(&old, "ok");
        insert(&fx, "w", my_cfg(), "5.7.30-log", TlsState::Off);
        let req = request(BackupFormat::Plain);
        let shown = crate::backup::preview::preview(&fx.mgr, &fx.state, "w", &req).await.unwrap();
        let shown_tool = shown.tool.clone().unwrap();
        assert_eq!(shown_tool.version, "8.0.36", "{shown:?}");
        let target = out_dir(&fx).join("shop.sql");
        let (_, mut events) = go(&fx, "w", req, &target).await;
        let TransferEvent::Finished { notes, .. } = events.last().await else {
            panic!("{:?}", events.seen);
        };
        // The fixture's 8.0.36 script prints its version line: that is what ran.
        let written = std::fs::read_to_string(&target).unwrap();
        assert!(written.contains("Ver 8.0.36"), "{written}");
        assert!(notes.iter().any(|n| n.contains("is used instead")), "{notes:?}");
        assert_eq!(notes, shown.warnings);
    }

    /// The tool the preview showed vanished or changed before the job: refused, nothing
    /// left behind, the keyring not read.
    #[tokio::test]
    async fn job_refuses_a_tool_other_than_the_one_shown() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "ok");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let dir = out_dir(&fx);
        let (sink, _events) = sink();
        let e = start(&fx.mgr, &fx.state, "w", with_tool(BackupFormat::Plain, &t), "0123456789abcdef", dir.join("a.sql"), sink)
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TOOL_CHANGED));
        assert!(files(&dir).is_empty());
        assert!(tool_pid(&t).is_none(), "nothing ran");
        assert_eq!(fx.mgr.transfers().running("w"), 0);
    }

    /// App exit (`Transfers::shutdown`, no runtime needed) kills a running tool at once and
    /// removes its part.
    #[tokio::test]
    async fn shutdown_kills_a_running_tool() {
        let fx = fixture();
        let t = pg_tool(&fx).await;
        mode(&t, "hang");
        insert(&fx, "w", pg_cfg(), "16.4", TlsState::Off);
        let target = out_dir(&fx).join("shop.dump");
        let (_, mut events) = go(&fx, "w", with_tool(BackupFormat::Custom, &t), &target).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while tool_pid(&t).is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        // The tool is started and its hard kill registered right after the pid is written.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let pid = tool_pid(&t).unwrap();
        let tools = fx.mgr.transfers();
        std::thread::spawn(move || tools.shutdown()).join().unwrap();
        assert!(files(target.parent().unwrap()).is_empty(), "the part is gone at once");
        let dead = |pid: i32| {
            // A zombie (killed, not reaped yet) counts as dead.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            // SAFETY: signal 0 only checks whether the process exists.
            stat.split(") ").nth(1).is_some_and(|r| r.starts_with('Z')) || unsafe { libc::kill(pid, 0) } != 0
        };
        let at = Instant::now();
        // Async sleeps: the job's task reaps the killed tool meanwhile (macOS has no /proc
        // to tell a zombie, and `kill(pid, 0)` succeeds on one).
        while !dead(pid) && at.elapsed() < Duration::from_secs(2) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(dead(pid), "shutdown killed the tool");
        assert!(matches!(events.last().await, TransferEvent::Cancelled { .. }));
        no_cred_left(&fx);
    }

    #[test]
    fn classify_reads_the_cause() {
        let c = |tool, lines: &[&str]| {
            classify(tool, &lines.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        let e = c(ToolKind::PgDump, &["pg_dump: error: connection to server at \"db\" (10.0.0.1), port 5432 failed: FATAL:  password authentication failed for user \"app\""]);
        assert_eq!(e.kind, ErrorKind::Auth);
        let e = c(ToolKind::MysqlDump, &["mysqldump: Got error: 2003: Can't connect to MySQL server on 'db:3306' (111) when trying to connect"]);
        assert_eq!(e.kind, ErrorKind::Connection);
        // 1044: the account lacks a right on the database, not a wrong password.
        let e = c(ToolKind::MysqlDump, &["mysqldump: Got error: 1044: Access denied for user 'app'@'%' to database 'shop' when selecting the database"]);
        assert_eq!((e.kind, e.message.starts_with("the account lacks")), (ErrorKind::Query, true));
        let e = c(ToolKind::MariadbDump, &["mariadb-dump: Got error: 1045: Access denied for user 'app'@'10.0.0.1' (using password: YES) when trying to connect"]);
        assert_eq!(e.kind, ErrorKind::Auth);
        let e = c(ToolKind::PgDump, &["pg_dump: error: aborting because of server version mismatch"]);
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = c(ToolKind::PgDump, &["pg_dump: error: query failed: ERROR:  canceling statement due to lock timeout"]);
        assert_eq!((e.kind, e.message.starts_with("a table lock")), (ErrorKind::Query, true));
        let e = c(ToolKind::PgDump, &["pg_dump: error: query failed: ERROR:  permission denied for table secrets"]);
        assert_eq!((e.kind, e.message.starts_with("the account lacks")), (ErrorKind::Query, true));
        let e = c(ToolKind::MariadbDump, &["one", "two", "three", "four"]);
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Query, "mariadb-dump failed: two / three / four"));
        let e = c(ToolKind::MariadbDump, &[]);
        assert_eq!(e.message, "mariadb-dump failed without a message");
        let long = "x".repeat(1000);
        assert!(c(ToolKind::PgDump, &[&long]).message.chars().count() < 400);
    }
}
