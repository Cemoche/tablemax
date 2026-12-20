//! Transfer jobs: the registry of running exports and imports, their cancellation, the
//! pace of their progress events, and the files picked for an import (kept here behind
//! an opaque id: the webview never holds a path it could send back).

use std::collections::HashMap;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;
use tokio::time::Instant;

use super::ledger::PartLedger;
use super::{MAX_JOBS_PER_WORKSPACE, PROGRESS_EVERY};
use crate::driver::Canceller;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{CANCEL_RESEND_INTERVAL, CANCEL_TIMEOUT, record_cancel_answer};

/// How long a file picked for an import stays usable by its id.
pub const PICK_TTL: Duration = Duration::from_secs(10 * 60);
/// `begin` while [`MAX_JOBS_PER_WORKSPACE`] jobs of the workspace are running.
pub const TOO_MANY_JOBS: &str = "too many transfers running in this workspace";
/// `pick` with an unknown, expired or forgotten id.
pub const PICK_EXPIRED: &str = "the picked file expired, pick it again";
/// `claim_pick` while another import of the same pick runs (a double click, a retry).
pub const IMPORT_RUNNING: &str = "an import of this file is running";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JobKind {
    Export,
    Import,
    /// A database backup (`backup::job`, backup plan Task 7): a dump tool's process or a
    /// SQLite `VACUUM INTO`, cancelled through the job's canceller.
    Backup,
}

/// One running transfer. Shared by its task (through the [`JobGuard`]) and the registry
/// (cancel, workspace close, app exit).
pub struct Job {
    pub id: String,
    pub workspace_id: String,
    pub kind: JobKind,
    /// Cancel was requested: the job stops at its next check.
    cancelled: AtomicBool,
    /// A cancel loop is re-sending the driver cancel (dedupes the loop only).
    cancelling: AtomicBool,
    /// Set once by the guard's drop.
    finished: watch::Sender<bool>,
    /// The connection the job runs on, once it has one.
    canceller: Mutex<Option<Arc<dyn Canceller>>>,
    /// The part files being written, removed at app exit.
    parts: PartPaths,
    /// Kills the job's external process synchronously (a backup's dump tool), at app exit.
    hard_kill: Mutex<Option<HardKill>>,
}

/// A synchronous kill of a job's process, safe to call at any time (a no-op once the
/// process was reaped).
pub type HardKill = Arc<dyn Fn() + Send + Sync>;

impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Job")
            .field("id", &self.id)
            .field("workspace_id", &self.workspace_id)
            .field("kind", &self.kind)
            .field("cancelled", &self.is_cancelled())
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // Updates never panic half-way, so a poisoned lock still holds consistent data.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Job {
    fn new(workspace_id: &str, kind: JobKind, ledger: Option<Arc<PartLedger>>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            workspace_id: workspace_id.to_string(),
            kind,
            cancelled: AtomicBool::new(false),
            cancelling: AtomicBool::new(false),
            finished: watch::Sender::new(false),
            canceller: Mutex::new(None),
            parts: PartPaths::with_ledger(ledger),
            hard_kill: Mutex::new(None),
        }
    }

    /// Cancel was requested (`transfer_cancel`, workspace close or app exit): the job
    /// must stop, remove its part file or roll back, and report `cancelled`.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(SeqCst)
    }

    /// The job's guard was dropped: it no longer runs.
    pub fn is_finished(&self) -> bool {
        *self.finished.borrow()
    }

    /// The canceller of the connection the job runs on: a cancel re-sends it until the
    /// job ends. A cancel requested before it was set only raised the flag, so check
    /// [`Self::is_cancelled`] after setting it.
    pub fn set_canceller(&self, canceller: Arc<dyn Canceller>) {
        *lock(&self.canceller) = Some(canceller);
    }

    /// What kills the job's process at app exit ([`Transfers::shutdown`]), where no runtime
    /// is left to run the canceller and no system kills it for us (macOS has neither
    /// `PR_SET_PDEATHSIG` nor job objects).
    pub fn set_hard_kill(&self, kill: HardKill) {
        *lock(&self.hard_kill) = Some(kill);
    }

    /// The part files the job writes (removed by [`Transfers::shutdown`]): a writer adds
    /// its part before creating it and removes it once renamed or deleted.
    pub fn part_paths(&self) -> PartPaths {
        self.parts.clone()
    }

    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        lock(&self.canceller).clone()
    }
}

/// A part file and its ledger record, once written.
type PartEntry = (PathBuf, Option<PathBuf>);

/// The part files of one job (a job may write several, e.g. a dump then its gzip). A
/// shared handle: a writer thread keeps it to remove its part once done. With the app's
/// [`PartLedger`], each part that exists is also recorded on disk until it is moved or
/// removed, so the next start removes it after a crash (#984).
#[derive(Clone, Default)]
pub struct PartPaths {
    /// Each part, with its ledger record once written.
    parts: Arc<Mutex<Vec<PartEntry>>>,
    ledger: Option<Arc<PartLedger>>,
}

impl PartPaths {
    fn with_ledger(ledger: Option<Arc<PartLedger>>) -> Self {
        PartPaths {
            parts: Arc::default(),
            ledger,
        }
    }

    /// Registers `path` before it is created (an exit meanwhile still removes it).
    pub fn add(&self, path: PathBuf) {
        lock(&self.parts).push((path, None));
    }

    /// The part at `path` now exists, held as `file`: recorded in the ledger (best effort).
    /// Blocking.
    pub fn created(&self, path: &Path, file: &std::fs::File) {
        let Some(ledger) = &self.ledger else { return };
        let Some(record) = ledger.record(path, file) else { return };
        let mut parts = lock(&self.parts);
        match parts.iter_mut().find(|(p, r)| p == path && r.is_none()) {
            Some(entry) => entry.1 = Some(record),
            // Removed meanwhile (an exit): the record goes too.
            None => PartLedger::forget(&record),
        }
    }

    /// The part at `path` was moved or removed: no longer registered, its record goes.
    /// Blocking (a small file removal).
    pub fn remove(&self, path: &Path) {
        let gone: Vec<Option<PathBuf>> = {
            let mut parts = lock(&self.parts);
            let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut *parts).into_iter().partition(|(p, _)| p == path);
            *parts = kept;
            gone.into_iter().map(|(_, r)| r).collect()
        };
        for record in gone.into_iter().flatten() {
            PartLedger::forget(&record);
        }
    }

    /// The registered paths (tests, diagnostics).
    pub fn list(&self) -> Vec<PathBuf> {
        lock(&self.parts).iter().map(|(p, _)| p.clone()).collect()
    }

    /// At exit: every part file is removed, then its record. A part that cannot be removed
    /// now (Windows: still held open without delete sharing) keeps its record, so the next
    /// start removes it if it is still there.
    fn remove_all(&self) {
        let all = std::mem::take(&mut *lock(&self.parts));
        for (part, record) in all {
            let gone = std::fs::remove_file(&part).is_ok() || std::fs::symlink_metadata(&part).is_err();
            if let Some(record) = record.filter(|_| gone) {
                PartLedger::forget(&record);
            }
        }
    }
}

type JobMap = Arc<Mutex<HashMap<String, Arc<Job>>>>;

/// A registered job, held by the task that runs it. Dropping it (end of the job, error,
/// panic or abort of the task) marks the job finished and removes it from the registry.
pub struct JobGuard {
    job: Arc<Job>,
    jobs: JobMap,
}

impl Deref for JobGuard {
    type Target = Arc<Job>;

    fn deref(&self) -> &Arc<Job> {
        &self.job
    }
}

impl std::fmt::Debug for JobGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.job.fmt(f)
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        lock(&self.jobs).remove(&self.job.id);
        self.job.finished.send_replace(true);
    }
}

/// Sends the job's driver cancel until it ends (see [`Transfers::cancel`]).
async fn cancel_job(job: &Job) -> AppResult<()> {
    job.cancelled.store(true, SeqCst);
    if job.cancelling.swap(true, SeqCst) {
        // Another loop is already re-sending for this job.
        return Ok(());
    }
    struct EndLoop<'a>(&'a Job);
    impl Drop for EndLoop<'_> {
        fn drop(&mut self) {
            self.0.cancelling.store(false, SeqCst);
        }
    }
    let _end = EndLoop(job);
    let mut finished = job.finished.subscribe();
    let deadline = Instant::now() + CANCEL_TIMEOUT;
    // The driver's last answer; `None` until it answered once.
    let mut last: Option<AppResult<()>> = None;
    while !*finished.borrow() {
        let now = Instant::now();
        if now >= deadline {
            return last.unwrap_or(Ok(()));
        }
        if let Some(canceller) = job.canceller() {
            // A re-send in flight at the deadline is no answer, and must not turn a
            // delivered cancel into an error (#642).
            record_cancel_answer(
                &mut last,
                tokio::time::timeout(deadline - now, canceller.cancel()).await,
            );
        }
        let next = (now + CANCEL_RESEND_INTERVAL).min(deadline);
        let _ = tokio::time::timeout_at(next, finished.wait_for(|done| *done)).await;
    }
    Ok(())
}

/// A file picked for an import, usable by its id for [`PICK_TTL`] after its last use, from
/// the workspace it was picked for only.
struct Pick {
    path: PathBuf,
    workspace_id: String,
    database: Option<String>,
    at: Instant,
    /// An import of it runs ([`Transfers::claim_pick`]): it does not expire meanwhile.
    busy: bool,
}

/// What a pick gives: the file, and the database the workspace was on when it was picked
/// (`SessionManager::workspace_database`): the preview, the confirmation and the import
/// are all about that database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub path: PathBuf,
    pub database: Option<String>,
}

/// The running transfers of every workspace, and the files picked for an import.
#[derive(Default)]
pub struct Transfers {
    jobs: JobMap,
    picks: Mutex<HashMap<String, Pick>>,
    /// Where the part files of jobs are recorded (#984), set once at app start.
    ledger: OnceLock<Arc<PartLedger>>,
}

impl Transfers {
    pub fn new() -> Self {
        Self::default()
    }

    /// At app start, before any job: the part files of later jobs are recorded in `ledger`.
    /// A second call is ignored.
    pub fn set_ledger(&self, ledger: PartLedger) {
        let _ = self.ledger.set(Arc::new(ledger));
    }

    /// Registers a job of `workspace_id`; `Invalid` ([`TOO_MANY_JOBS`]) when
    /// [`MAX_JOBS_PER_WORKSPACE`] of its jobs are running.
    pub fn begin(&self, workspace_id: &str, kind: JobKind) -> AppResult<JobGuard> {
        let mut jobs = lock(&self.jobs);
        let running = jobs
            .values()
            .filter(|j| j.workspace_id == workspace_id)
            .count();
        if running >= MAX_JOBS_PER_WORKSPACE {
            return Err(AppError::new(ErrorKind::Invalid, TOO_MANY_JOBS));
        }
        let job = Arc::new(Job::new(workspace_id, kind, self.ledger.get().cloned()));
        jobs.insert(job.id.clone(), job.clone());
        Ok(JobGuard {
            job,
            jobs: self.jobs.clone(),
        })
    }

    /// The jobs of `workspace_id` running now: a start can be refused before its file is
    /// chosen when [`MAX_JOBS_PER_WORKSPACE`] are ([`Self::begin`] still decides).
    pub fn running(&self, workspace_id: &str) -> usize {
        lock(&self.jobs)
            .values()
            .filter(|j| j.workspace_id == workspace_id)
            .count()
    }

    /// Cancels the job: raises its flag, then sends its driver cancel and re-sends it every
    /// [`CANCEL_RESEND_INTERVAL`] until the job ends, for at most [`CANCEL_TIMEOUT`]
    /// (like `changes_cancel`). An unknown or finished job is `Ok`. At the deadline the
    /// flag stays raised (an export then ends `cancelled`, its file abandoned) and the
    /// driver's last answer is returned: its error, or `Ok` when it accepted the cancel.
    /// A re-send cut by the deadline is not an answer; a first send that never answered
    /// is "cancel request timed out".
    pub async fn cancel(&self, job_id: &str) -> AppResult<()> {
        let job = lock(&self.jobs).get(job_id).cloned();
        match job {
            Some(job) => cancel_job(&job).await,
            None => Ok(()),
        }
    }

    /// Every running job with its workspace, as `(job id, workspace id)`. A job follows its
    /// workspace: only the window that owns the workspace may act on it.
    pub fn job_workspaces(&self) -> Vec<(String, String)> {
        lock(&self.jobs)
            .values()
            .map(|j| (j.id.clone(), j.workspace_id.clone()))
            .collect()
    }

    /// Cancels every job of the workspace and waits for them to end, for at most
    /// [`CANCEL_TIMEOUT`].
    pub async fn cancel_workspace(&self, workspace_id: &str) {
        let jobs: Vec<Arc<Job>> = lock(&self.jobs)
            .values()
            .filter(|j| j.workspace_id == workspace_id)
            .cloned()
            .collect();
        if jobs.is_empty() {
            return;
        }
        let mut loops = tokio::task::JoinSet::new();
        for job in jobs {
            job.cancelled.store(true, SeqCst);
            loops.spawn(async move {
                let _ = cancel_job(&job).await;
            });
        }
        let _ = tokio::time::timeout(CANCEL_TIMEOUT, async {
            while loops.join_next().await.is_some() {}
        })
        .await;
    }

    /// At app exit (synchronous, no runtime needed): raises every job's flag, kills its
    /// process (a dump tool that would otherwise go on writing, or recreate a part's name),
    /// and removes their part files, so no partial file outlives the app.
    pub fn shutdown(&self) {
        let jobs: Vec<Arc<Job>> = lock(&self.jobs).values().cloned().collect();
        for job in jobs {
            // Flag first: a writer creating its part checks it after the file exists.
            job.cancelled.store(true, SeqCst);
            let kill = lock(&job.hard_kill).clone();
            if let Some(kill) = kill {
                kill();
            }
            job.parts.remove_all();
        }
    }

    /// Keeps a file picked in the open dialog for `workspace_id`, then on `database`, and
    /// returns its opaque id. The id is bound to that workspace: the window guard lets only
    /// the window that owns the workspace name it, so no other window can use the file even
    /// with the id.
    pub fn remember_pick(&self, workspace_id: &str, database: Option<String>, path: PathBuf) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        self.live_picks().insert(
            id.clone(),
            Pick {
                path,
                workspace_id: workspace_id.to_string(),
                database,
                at: Instant::now(),
                busy: false,
            },
        );
        id
    }

    /// The file picked under `id` for `workspace_id`, its time started again; `NotFound`
    /// ([`PICK_EXPIRED`]) when unknown, forgotten, unused for [`PICK_TTL`] or picked for
    /// another workspace.
    pub fn pick(&self, workspace_id: &str, id: &str) -> AppResult<Picked> {
        let mut picks = self.live_picks();
        let pick = picks
            .get_mut(id)
            .filter(|p| p.workspace_id == workspace_id)
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, PICK_EXPIRED))?;
        pick.at = Instant::now();
        Ok(Picked {
            path: pick.path.clone(),
            database: pick.database.clone(),
        })
    }

    /// [`Self::pick`] for an import that starts: marks the pick in use, so a second start
    /// of it is refused (`Invalid`, [`IMPORT_RUNNING`]) until [`Self::release_pick`] (the
    /// import failed or was cancelled) or [`Self::forget_pick`] (it succeeded).
    pub fn claim_pick(&self, workspace_id: &str, id: &str) -> AppResult<Picked> {
        let mut picks = self.live_picks();
        let pick = picks
            .get_mut(id)
            .filter(|p| p.workspace_id == workspace_id)
            .ok_or_else(|| AppError::new(ErrorKind::NotFound, PICK_EXPIRED))?;
        if pick.busy {
            return Err(AppError::new(ErrorKind::Invalid, IMPORT_RUNNING));
        }
        pick.busy = true;
        pick.at = Instant::now();
        Ok(Picked {
            path: pick.path.clone(),
            database: pick.database.clone(),
        })
    }

    /// Ends a [`Self::claim_pick`]: the pick can be imported again, for [`PICK_TTL`].
    pub fn release_pick(&self, workspace_id: &str, id: &str) {
        let mut picks = self.live_picks();
        if let Some(pick) = picks.get_mut(id).filter(|p| p.workspace_id == workspace_id) {
            pick.busy = false;
            pick.at = Instant::now();
        }
    }

    /// Forgets the file picked under `id` for `workspace_id` (another workspace's pick is
    /// left alone).
    pub fn forget_pick(&self, workspace_id: &str, id: &str) {
        let mut picks = self.live_picks();
        if picks.get(id).is_some_and(|p| p.workspace_id == workspace_id) {
            picks.remove(id);
        }
    }

    /// The picks still usable (expired ones are dropped first).
    fn live_picks(&self) -> MutexGuard<'_, HashMap<String, Pick>> {
        let mut picks = lock(&self.picks);
        picks.retain(|_, p| p.busy || p.at.elapsed() < PICK_TTL);
        picks
    }
}

/// Paces progress events: [`Self::due`] is true at most once per [`PROGRESS_EVERY`],
/// starting one interval after creation.
pub struct Throttle {
    last: Instant,
}

impl Default for Throttle {
    fn default() -> Self {
        Self {
            last: Instant::now(),
        }
    }
}

impl Throttle {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when [`PROGRESS_EVERY`] has passed since creation or the last `true`.
    pub fn due(&mut self) -> bool {
        let now = Instant::now();
        if now.duration_since(self.last) >= PROGRESS_EVERY {
            self.last = now;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;

    /// Counts cancels; the `finish_at`-th one ends the job (drops its guard), like a
    /// driver cancel that eventually interrupts the job's statement.
    struct FinishingCanceller {
        calls: Arc<AtomicUsize>,
        finish_at: usize,
        guard: Mutex<Option<JobGuard>>,
    }

    #[async_trait]
    impl Canceller for FinishingCanceller {
        async fn cancel(&self) -> AppResult<()> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= self.finish_at {
                lock(&self.guard).take();
            }
            Ok(())
        }
    }

    /// Installs a [`FinishingCanceller`] owning `guard`; returns its call count.
    fn finish_on_cancel(guard: JobGuard, finish_at: usize) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        let job = Arc::clone(&guard);
        job.set_canceller(Arc::new(FinishingCanceller {
            calls: calls.clone(),
            finish_at,
            guard: Mutex::new(Some(guard)),
        }));
        calls
    }

    fn running(t: &Transfers) -> usize {
        lock(&t.jobs).len()
    }

    #[test]
    fn jobs_limit_per_workspace() {
        let t = Transfers::new();
        let mut held: Vec<JobGuard> = (0..MAX_JOBS_PER_WORKSPACE)
            .map(|_| t.begin("w1", JobKind::Export).unwrap())
            .collect();
        let err = t.begin("w1", JobKind::Import).unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, TOO_MANY_JOBS)
        );
        let other = t.begin("w2", JobKind::Import).unwrap();
        assert_eq!((other.workspace_id.as_str(), other.kind), ("w2", JobKind::Import));
        assert_eq!(t.running("w1"), MAX_JOBS_PER_WORKSPACE);
        assert_eq!(t.running("w2"), 1);
        assert_eq!(t.running("w3"), 0);
        // A job that ends frees its place.
        let ended = held.pop().unwrap();
        let ended_job = Arc::clone(&ended);
        drop(ended);
        assert!(ended_job.is_finished());
        assert!(!held[0].is_finished());
        held.push(t.begin("w1", JobKind::Export).unwrap());
        assert_eq!(running(&t), MAX_JOBS_PER_WORKSPACE + 1);
        drop(held);
        drop(other);
        assert_eq!(running(&t), 0);
    }

    #[test]
    fn job_kind_serde() {
        assert_eq!(serde_json::to_value(JobKind::Export).unwrap(), "export");
        assert_eq!(serde_json::to_value(JobKind::Import).unwrap(), "import");
    }

    /// A backup is a job like the others: same registry, same cancel, same window guard.
    #[test]
    fn job_kind_backup_wire() {
        assert_eq!(serde_json::to_value(JobKind::Backup).unwrap(), "backup");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Backup).unwrap();
        assert_eq!(job.kind, JobKind::Backup);
        assert!(t.job_workspaces().iter().any(|(id, w)| *id == job.id && w == "w"));
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_resends_until_finished() {
        let t = Transfers::new();
        let guard = t.begin("w", JobKind::Export).unwrap();
        let job = Arc::clone(&guard);
        let calls = finish_on_cancel(guard, 3);
        let started = Instant::now();
        t.cancel(&job.id).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert!(job.is_cancelled() && job.is_finished());
        assert_eq!(running(&t), 0);
        // Two re-send intervals between the three sends, nowhere near the timeout.
        let took = started.elapsed();
        assert!(took >= 2 * CANCEL_RESEND_INTERVAL && took < CANCEL_TIMEOUT, "{took:?}");
        // Unknown or finished jobs: nothing to do.
        t.cancel(&job.id).await.unwrap();
        t.cancel("unknown").await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    /// A driver cancel that answers after `takes` with `answer`, `calls` counting the sends.
    struct SlowCanceller {
        takes: Duration,
        answer: fn() -> AppResult<()>,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Canceller for SlowCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.takes).await;
            (self.answer)()
        }
    }

    /// Installs a [`SlowCanceller`] on a job that never ends by itself (its statement goes
    /// on after the cancel, as a MySQL read does while the client reads what the server
    /// already sent); returns the job's guard and the call count.
    fn slow_cancel(
        t: &Transfers,
        takes: Duration,
        answer: fn() -> AppResult<()>,
    ) -> (JobGuard, Arc<AtomicUsize>) {
        let guard = t.begin("w", JobKind::Export).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        guard.set_canceller(Arc::new(SlowCanceller {
            takes,
            answer,
            calls: calls.clone(),
        }));
        (guard, calls)
    }

    /// The cancel was delivered, but the job is still ending at the deadline, and the
    /// re-send in flight then is cut by the deadline itself: that cut is not an answer of
    /// the driver, so the cancel is not reported as failed (#642: the job ends `cancelled`
    /// on its own; an error would show "cancel request timed out" for a cancel that worked).
    #[tokio::test(start_paused = true)]
    async fn a_resend_cut_by_the_deadline_is_not_a_failure() {
        let t = Transfers::new();
        // 150 ms per send: one of them is in flight at the 5 s deadline.
        let (guard, calls) = slow_cancel(&t, Duration::from_millis(150), || Ok(()));
        assert!(!CANCEL_TIMEOUT.as_millis().is_multiple_of(150));
        let started = Instant::now();
        t.cancel(&guard.id).await.unwrap();
        assert_eq!(started.elapsed(), CANCEL_TIMEOUT);
        assert!(calls.load(Ordering::SeqCst) > 1);
        assert!(guard.is_cancelled() && !guard.is_finished());
    }

    /// A driver that never answered, or whose last answer was a failure, is reported.
    #[tokio::test(start_paused = true)]
    async fn an_undelivered_cancel_is_reported() {
        let t = Transfers::new();
        // The first send never answers before the deadline.
        let (guard, calls) = slow_cancel(&t, 2 * CANCEL_TIMEOUT, || Ok(()));
        let err = t.cancel(&guard.id).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Connection, "cancel request timed out")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(guard.is_cancelled() && !guard.is_finished());
        // Every send refused, the last one cut by the deadline: the refusal is reported.
        let (guard, _) = slow_cancel(&t, Duration::from_millis(150), || {
            Err(AppError::new(ErrorKind::Connection, "refused"))
        });
        let err = t.cancel(&guard.id).await.unwrap_err();
        assert_eq!(err.message, "refused");
        assert!(guard.is_cancelled() && !guard.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_is_bounded_and_flag_stays() {
        let t = Transfers::new();
        let guard = t.begin("w", JobKind::Import).unwrap();
        // No canceller yet (still connecting) and the job never ends by itself.
        let started = Instant::now();
        t.cancel(&guard.id).await.unwrap();
        assert!(started.elapsed() >= CANCEL_TIMEOUT);
        assert!(guard.is_cancelled() && !guard.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_workspace_cancels_only_its_jobs() {
        let t = Transfers::new();
        let a = t.begin("w1", JobKind::Export).unwrap();
        let b = t.begin("w1", JobKind::Import).unwrap();
        let c = t.begin("w2", JobKind::Export).unwrap();
        let (a_job, b_job) = (Arc::clone(&a), Arc::clone(&b));
        let a_calls = finish_on_cancel(a, 1);
        let b_calls = finish_on_cancel(b, 2);
        t.cancel_workspace("w1").await;
        assert!(a_job.is_cancelled() && a_job.is_finished());
        assert!(b_job.is_cancelled() && b_job.is_finished());
        assert_eq!(a_calls.load(Ordering::SeqCst), 1);
        assert_eq!(b_calls.load(Ordering::SeqCst), 2);
        assert!(!c.is_cancelled() && !c.is_finished());
        assert_eq!(running(&t), 1);
        // A job that never ends does not hold the close longer than CANCEL_TIMEOUT.
        let started = Instant::now();
        t.cancel_workspace("w2").await;
        assert!(c.is_cancelled());
        assert!(started.elapsed() <= CANCEL_TIMEOUT + CANCEL_RESEND_INTERVAL);
        // Nothing to cancel: returns at once.
        let started = Instant::now();
        t.cancel_workspace("w3").await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[test]
    fn shutdown_removes_part_files() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(".out.sql.0123abcd.tablemax-part");
        let gzip = dir.path().join(".out.sql.gz.4567cdef.tablemax-part");
        std::fs::write(&part, "half a file").unwrap();
        std::fs::write(&gzip, "half a gzip").unwrap();
        let kept = dir.path().join("out.csv");
        std::fs::write(&kept, "a finished export").unwrap();
        let t = Transfers::new();
        let writing = t.begin("w", JobKind::Export).unwrap();
        writing.part_paths().add(part.clone());
        writing.part_paths().add(gzip.clone());
        let done = dir.path().join(".done.csv.89abcdef.tablemax-part");
        writing.part_paths().add(done.clone());
        writing.part_paths().remove(&done);
        assert_eq!(writing.part_paths().list(), vec![part.clone(), gzip.clone()]);
        let idle = t.begin("w", JobKind::Import).unwrap();
        t.shutdown();
        assert!(!part.exists() && !gzip.exists());
        assert!(writing.part_paths().list().is_empty());
        assert!(kept.exists());
        assert!(writing.is_cancelled() && idle.is_cancelled());
        // A second call (or a part already gone) is harmless.
        t.shutdown();
    }

    #[tokio::test(start_paused = true)]
    async fn pick_ids_expire() {
        let t = Transfers::new();
        let path = PathBuf::from("/data/in.csv");
        let id = t.remember_pick("w", None, path.clone());
        assert_eq!(t.pick("w", &id).unwrap().path, path);
        tokio::time::advance(PICK_TTL - Duration::from_secs(1)).await;
        assert_eq!(t.pick("w", &id).unwrap().path, path);
        // That use started its time again: it expires PICK_TTL after it.
        tokio::time::advance(PICK_TTL - Duration::from_secs(1)).await;
        assert_eq!(t.pick("w", &id).unwrap().path, path);
        tokio::time::advance(PICK_TTL).await;
        let err = t.pick("w", &id).unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::NotFound, PICK_EXPIRED)
        );
        let other = t.remember_pick("w", None, PathBuf::from("/data/other.csv"));
        assert_ne!(other, id);
        t.forget_pick("w", &other);
        t.forget_pick("w", "unknown");
        assert_eq!(t.pick("w", &other).unwrap_err().kind, ErrorKind::NotFound);
        assert_eq!(t.pick("w", "unknown").unwrap_err().kind, ErrorKind::NotFound);
    }

    /// Each use of a pick starts its time again: a user working in the import window does
    /// not lose the file.
    #[tokio::test(start_paused = true)]
    async fn using_a_pick_refreshes_it() {
        let t = Transfers::new();
        let id = t.remember_pick("w", None, PathBuf::from("/data/in.csv"));
        for _ in 0..3 {
            tokio::time::advance(PICK_TTL - Duration::from_secs(1)).await;
            t.pick("w", &id).unwrap();
        }
    }

    /// A claimed pick refuses a second claim until released; it does not expire while
    /// claimed; another workspace cannot claim or release it.
    #[tokio::test(start_paused = true)]
    async fn a_claimed_pick_is_imported_once() {
        let t = Transfers::new();
        let id = t.remember_pick("w", None, PathBuf::from("/data/in.csv"));
        assert_eq!(t.claim_pick("w2", &id).unwrap_err().kind, ErrorKind::NotFound);
        t.claim_pick("w", &id).unwrap();
        let err = t.claim_pick("w", &id).unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Invalid, IMPORT_RUNNING));
        t.release_pick("w2", &id);
        assert_eq!(t.claim_pick("w", &id).unwrap_err().message, IMPORT_RUNNING);
        tokio::time::advance(PICK_TTL * 3).await;
        t.release_pick("w", &id);
        t.claim_pick("w", &id).unwrap();
        t.forget_pick("w", &id);
        assert_eq!(t.claim_pick("w", &id).unwrap_err().kind, ErrorKind::NotFound);
    }

    /// A pick belongs to the workspace it was made for: another workspace (so another
    /// window's) neither reads nor forgets it, and gets the same answer as for an unknown
    /// id.
    #[tokio::test(start_paused = true)]
    async fn picks_belong_to_their_workspace() {
        let t = Transfers::new();
        let path = PathBuf::from("/data/in.csv");
        let id = t.remember_pick("w1", Some("db1".into()), path.clone());
        let err = t.pick("w2", &id).unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::NotFound, PICK_EXPIRED)
        );
        t.forget_pick("w2", &id);
        assert_eq!(t.pick("w1", &id).unwrap(), Picked { path, database: Some("db1".into()) });
        t.forget_pick("w1", &id);
        assert_eq!(t.pick("w1", &id).unwrap_err().kind, ErrorKind::NotFound);
    }

    #[tokio::test(start_paused = true)]
    async fn throttle_limits_progress() {
        let mut throttle = Throttle::new();
        assert!(!throttle.due(), "not right at the start");
        tokio::time::advance(PROGRESS_EVERY - Duration::from_millis(1)).await;
        assert!(!throttle.due());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(throttle.due());
        assert!(!throttle.due(), "at most once per interval");
        tokio::time::advance(PROGRESS_EVERY / 2).await;
        assert!(!throttle.due());
        tokio::time::advance(PROGRESS_EVERY).await;
        assert!(throttle.due());
        // Over many calls in 1 s of steady work: at most 5 progress events.
        let mut fired = 0;
        for _ in 0..100 {
            tokio::time::advance(Duration::from_millis(10)).await;
            fired += usize::from(throttle.due());
        }
        assert!(fired <= 5, "{fired}");
    }
}
