//! Session manager: owns the open workspaces (one browse connection each) and the
//! dedicated SQL sessions, runs statement batches and cancels them.
//!
//! Locking: the state map sits behind a std mutex that is only held for map
//! lookups/updates, never across an `.await` on database I/O. Each SQL session keeps
//! its `Arc<dyn Session>` and `Arc<dyn Canceller>` so a batch and a cancel can run
//! concurrently without touching the map.
//!
//! Secrets (DB password, SSH password or key passphrase): resolved (argument, else OS
//! keyring) right before connecting; nothing is cached for keyring-only workspaces —
//! opening a SQL session re-reads the keyring. A secret typed by the user when the
//! workspace was opened (`Ask` mode, or an explicit override) cannot be re-read from
//! anywhere, so it is kept in memory in the workspace entry as a [`HeldSecret`]
//! (no `Debug` output, not serializable) until the workspace is closed.
//!
//! SSH: a workspace whose connection has `ssh` settings opens one tunnel; the browse
//! connection, every SQL session and every cancel request go through it on a channel of
//! their own (`ConnectParams.tunnel`; nothing forwards a local port, see `ssh::tunnel`)
//! while `host` stays the DB host as seen from the SSH server (also the TLS name). A SQL
//! session opened after the tunnel died reopens it.
//!
//! Traffic (#112): the bytes of every network connection of a PostgreSQL / MySQL / MariaDB
//! workspace are counted into its [`Traffic`]: by the SSH tunnel they go through, or for
//! a direct connection by the driver (`ConnectParams.traffic`, see `relay`).
//! [`SessionManager::workspace_throughput`] turns the counts into a rate.
//!
//! Lost browse connection (any workspace): once the session reports it lost, a call on it
//! saw `ConnectionLost`, or its tunnel died, the next `browse()` rebuilds it (once per
//! loss, under the workspace's reconnect lock); reads (`on_browse`) retry once on the new
//! connection, writes never do. [`SessionManager::reconnect_workspace`] (the user's
//! Reconnect) closes everything of a live workspace and goes through the same rebuild.
//!
//! Windows: a workspace belongs to the window that opened it (its label, which the
//! commands take from Tauri, never from a page). A connection is open in one window at a
//! time ([`SessionManager::open_workspace_for`]), a window only reaches its own workspaces,
//! SQL sessions and transfers ([`SessionManager::ids_of_other_windows`], asked for every
//! command by `window_guard`), and a window that goes away has its workspaces closed
//! ([`SessionManager::close_owned_by`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::boards::{self, Board, BoardSaveOutcome, BoardSummary};
use crate::driver::catalog::{CATALOG_TTL, Catalog, CatalogCache, DbRoutine};
use crate::driver::ddl::{self, AlterOp, DdlContext, DdlPlan, StructureOutcome, StructurePreview};
use crate::driver::dml::{
    self, ApplyOutcome, RowChange, RowKey, STALE_ROW, TableGuard, build_cell_size, build_cell_value, build_change,
    build_probe, nothing_sent, render_preview, suggests_schema_change,
};
use crate::driver::cancel::StatementCancel;
use crate::driver::keyvalue::{DbKeyspace, KeyInfo, KeyScan, KeyScanPage, KeyValueSession};
use crate::driver::redis::key as redis_key;
use crate::driver::tls::TlsState;
use crate::driver::graph::SchemaGraph;
use crate::driver::processes::{
    self, KillAction, KillOutcome, KillOutcomeKind, KillStatement, KillTarget, ProcessList,
};
use crate::driver::meta::TableInfo;
use crate::driver::mongo::bson_value::DocFormat;
use crate::driver::mongo::explain::ExplainResult;
use crate::driver::mongo::info::{CollectionInfo, DbStats};
use crate::driver::mongo::query::{DocumentPage, DocumentQuery};
use crate::driver::query::{
    Filter, FilterCombine, Statement, TablePage, WherePreview, build_filtered_count, build_page,
    read_count, split_row_ids, where_preview,
};
use crate::driver::{
    self, AnySession, Canceller, Capabilities, ConnectParams, Dialect, DocumentSession, DriverKind,
    ExecFailure, ObjectRef, PageRequest, ResultSet, RowCount, Session, SessionBase,
    StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::flags;
use crate::history::{self, HistoryEntry, NewHistoryEntry};
use crate::keyring_sweep;
use crate::import::{self, IMPORT_TTL, ImportPreview, ImportResult, LastPick, PendingImports};
use crate::mongo_queries::{self, SavedMongoQuery};
use crate::safety::{self, SafeMode};
use crate::saved_queries::{self, SavedQuery};
use crate::secrets::{SecretKey, SecretKind, SecretStore};
use crate::session_state;
use crate::ssh::config::{SshConfigFile, user_config};
use crate::ssh::known_hosts::KnownHosts;
use crate::ssh::target::{home_dir, non_empty, resolve_ssh_target};
use crate::ssh::tunnel::{self, HostKeyPolicy, SshTunnel};
use crate::store::{
    self, ConnectionConfig, ConnectionStore, PasswordMode, SshSettings, secret_follows,
};
use crate::traffic::{RateWindow, Throughput, Totals, Traffic};
use crate::transfer::jobs::Transfers;
use crate::value::{CellValue, MAX_EDIT_BYTES, filtered_count_cap};

mod backup_target;
mod board_sessions;

pub use backup_target::{
    BACKUP_DATABASE_NOT_FOUND, BACKUP_NEEDS_DATABASE, BACKUP_NOT_SUPPORTED, BackupTarget,
};
pub use board_sessions::{BOARD_QUERY_RUNNING, BOARD_SESSION_CLOSED, MAX_BOARD_SESSIONS};

/// `changes_apply` while another commit of the same workspace is running.
pub const COMMIT_ALREADY_RUNNING: &str = "a commit is already running in this workspace";
/// `reconnect_workspace` while a grid commit of the workspace is running.
pub const RECONNECT_DURING_COMMIT: &str = "a commit is running in this workspace";
/// A grid commit, a second reconnect or a new SQL session while the workspace reconnects.
pub const RECONNECT_RUNNING: &str = "the workspace is reconnecting";
/// A commit (rows or structure), a second switch or a reconnect while the workspace
/// switches database ([`SessionManager::switch_database`]).
pub const SWITCH_RUNNING: &str = "the workspace is switching database";
/// `Cancelled`: a read on the browse connection started on one database and the workspace
/// switched to another before it answered. Its answer is dropped, and it is not run again
/// on the new database (#542).
pub const DATABASE_CHANGED_DURING_READ: &str =
    "the workspace switched to another database while this was read";
/// A table tab's commit or preview (`changes_*_on`, `structure_*_on`) that names another
/// database than the workspace's current one: the tab was opened before a switch, and its
/// changes were made for the table of that database (#725). Nothing is built or run.
pub const TAB_ON_OTHER_DATABASE: &str =
    "the workspace switched to another database since this tab was opened";
/// A table tab's commit or preview (`changes_*_on`, `structure_*_on`) whose target
/// (`WorkspaceInfo.target` when it was opened) is not the workspace's: the saved connection
/// was edited to reach another server, account or file since the tab was opened, and the
/// workspace was connected again (#768). Nothing is built or run.
pub const TAB_ON_OTHER_TARGET: &str =
    "the connection reaches another server since this tab was opened";
/// A row commit whose call names no table identity (`TableInfo::identity` as the tab read
/// it, #791) on an engine that has one: it cannot be checked, so nothing is built or run.
pub const TABLE_NOT_IDENTIFIED: &str =
    "this tab did not record which table it read: reload the table and make the changes again";
/// A transfer job asked for on one database while the workspace switched to another, and
/// the first one cannot be reconnected to by name (`SessionManager::open_job_session_on`).
pub const DATABASE_SWITCHED: &str =
    "the workspace switched to another database meanwhile: start the transfer again";

/// How often a pending cancel is re-sent while the statement is still running.
pub const CANCEL_RESEND_INTERVAL: Duration = Duration::from_millis(100);
/// Upper bound on how long `cancel` keeps re-sending.
pub const CANCEL_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a commit that sent nothing waits for a fresh browse connection to send its
/// statements once more (`changes_apply`); past it, the outcome says nothing was written.
pub const RETRY_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Upper bound on waiting for a connection to close: a driver's close may wait for the
/// statement in flight (MySQL takes the connection lock), which may ignore its cancel.
/// Closing a busy session first cancels (up to [`CANCEL_TIMEOUT`]), so it takes up to
/// 10 s in all.
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// `cancel` when the statement still runs at [`CANCEL_TIMEOUT`].
pub const CANCEL_TIMED_OUT: &str = "cancel timed out: the statement is still running";
/// A cancel loop whose first send got no answer from the driver before its deadline.
pub const CANCEL_REQUEST_TIMED_OUT: &str = "cancel request timed out";
const POLL: Duration = Duration::from_millis(10);
/// Upper bound on opening an SSH tunnel (config, connect, key exchange, auth), so a
/// stalled server cannot hold a workspace (and its close) forever.
pub const SSH_OPEN_TIMEOUT: Duration = Duration::from_secs(45);

/// `open_workspace_for` on a connection another window holds (open, or being opened).
pub const OPEN_IN_OTHER_WINDOW: &str = "This connection is open in another window.";
/// A command on a workspace, a SQL session or a transfer of another window. Fixed text: it
/// names neither that window nor its connection, and repeats no id.
pub const NOT_THIS_WINDOW: &str = "This workspace is open in another window.";
/// A call on a SQL session that a panicking command left in quarantine
/// ([`SessionManager::quarantine`]).
pub const SESSION_QUARANTINED: &str =
    "This SQL session was closed after an internal error; any open transaction was rolled back.";
/// A call on a SQL tab session whose connection an export of its result closed when it
/// stopped (MySQL / MariaDB close a stream they stop reading: `Session::stream_rows`).
pub const SESSION_CLOSED_BY_EXPORT: &str =
    "The export of this tab's result stopped and closed its connection: its temporary tables and session settings are gone too. Run again to reconnect.";
/// `open_workspace_for` whose window was closed, or its page reloaded, while it connected.
pub const WINDOW_CLOSED: &str = "the window was closed while the connection was opening";
/// `open_workspace_for` stopped by [`SessionManager::cancel_open`] (Cancel of a Connect, #608).
pub const OPEN_CANCELLED: &str = "the connection was cancelled";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    pub connection_id: String,
    /// `None` for a connection without SQL (documents).
    pub dialect: Option<Dialect>,
    /// What the interface may offer on this connection.
    pub capabilities: Capabilities,
    pub server_version: String,
    /// The database the browse connection is on: the connection's configured one (for
    /// PostgreSQL the one actually connected to), the new one after
    /// [`SessionManager::switch_database`]. `None` when the engine has no such notion
    /// or none is configured.
    pub database: Option<String>,
    /// What the browse connection really negotiated (#612), refreshed by every open,
    /// reconnect and database switch.
    pub security: SessionSecurity,
    /// The opaque name of the server account the workspace reaches (`store::target_id` of
    /// the config it was opened with; #768): a table tab records it and sends it back with
    /// its commits, refused once the workspace reaches another target.
    pub target: String,
}

/// Where a table tab was opened (#725, #768), sent back with its commits and previews
/// (`changes_*_on`, `structure_*_on`): the workspace's `WorkspaceInfo.database` and
/// `WorkspaceInfo.target` at that time. A commit for another place is refused
/// ([`TAB_ON_OTHER_DATABASE`], [`TAB_ON_OTHER_TARGET`]) before anything is built or run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TabPlace {
    /// `None`: no database was known; refused once the workspace knows its own, where the
    /// connection switches database.
    pub database: Option<String>,
    /// `None`: no target was known; always refused.
    pub target: Option<String>,
}

impl TabPlace {
    /// A place from borrowed parts (tests and callers that hold them apart).
    pub fn new(database: Option<&str>, target: Option<&str>) -> Self {
        Self {
            database: database.map(str::to_string),
            target: target.map(str::to_string),
        }
    }
}

/// The transport of a workspace's browse connection as it was opened (#612): what its
/// driver's handshake negotiated, and whether it went through the workspace's SSH tunnel
/// (database TLS off through a tunnel is clear text past the SSH server).
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SessionSecurity {
    pub tls: crate::driver::tls::TlsState,
    pub ssh_tunnel: bool,
}

impl SessionSecurity {
    fn of(browse: &AnySession, ssh_tunnel: bool) -> Self {
        SessionSecurity {
            tls: browse.base().tls_state(),
            ssh_tunnel,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(
    tag = "event",
    content = "data",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ExecEvent {
    StatementStarted {
        index: usize,
    },
    StatementFinished {
        index: usize,
        outcome: StatementOutcome,
    },
    StatementFailed {
        index: usize,
        error: AppError,
        /// The result sets the statement sent before its error (a MySQL / MariaDB
        /// procedure that fails after a SELECT, see `driver::ExecFailure`); absent when none.
        #[serde(skip_serializing_if = "Option::is_none")]
        received: Option<StatementOutcome>,
    },
    BatchFinished {
        cancelled: bool,
    },
}

/// A secret typed by the user, kept only for the lifetime of its workspace.
/// Deliberately not `Serialize`, and its `Debug` output never shows the value.
struct HeldSecret(String);

impl std::fmt::Debug for HeldSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("HeldSecret(<redacted>)")
    }
}

/// The workspace's SSH tunnel: `Some` from opening to closing for an SSH connection,
/// `None` without SSH or once closed. Async lock, held while a dead tunnel is
/// reopened and while a lost browse connection is rebuilt (on it, or directly without
/// SSH), so concurrent callers open a single new one: the per-workspace reconnect lock.
type TunnelSlot = Arc<tokio::sync::Mutex<Option<Arc<SshTunnel>>>>;

struct Workspace {
    config: ConnectionConfig,
    held_password: Option<HeldSecret>,
    held_ssh_secret: Option<HeldSecret>,
    tunnel: TunnelSlot,
    browse: AnySession,
    /// The tunnel `browse` was connected through; once it is dead, `browse` is rebuilt.
    browse_tunnel: Option<Arc<SshTunnel>>,
    /// A call on `browse` failed with `ConnectionLost`: rebuilt by the next `browse()`.
    browse_lost: bool,
    sql_sessions: Vec<String>,
    /// Table metadata read through `browse`, by (schema, name); dropped with the workspace.
    table_info: HashMap<(Option<String>, String), Arc<TableInfo>>,
    /// Bumped by every invalidation: a read that started before one is not cached.
    table_info_gen: u64,
    /// The commit (`changes_apply`) in flight on `browse`, if any.
    applying: Option<Arc<ApplyCtl>>,
    /// A user reconnect ([`SessionManager::reconnect_workspace`]) is in flight: checked with
    /// `applying` under the state lock, so a commit and a reconnect never overlap.
    reconnecting: bool,
    /// A database switch ([`SessionManager::switch_database`]) is in flight: checked with
    /// `applying` and `reconnecting` under the state lock, so a switch never overlaps a
    /// commit, a reconnect or another switch.
    switching: bool,
    /// Bumped each time the browse connection moves to another database (with `database`,
    /// in the same step as the swap): a read on the browse connection keeps the value it
    /// started with and is dropped once it changed (#542).
    database_epoch: u64,
    /// The counts started with an id ([`SessionManager::table_count_with_id`]).
    counts: Counts,
    /// The grid pages started with an id ([`SessionManager::table_page_with_id`]).
    pages: Counts,
    /// PostgreSQL database chosen by `switch_database`. Kept apart from `config`
    /// (the saved connection's identity, which guards the keyring on reconnect) and
    /// applied to the browse connection and to every SQL session opened afterwards.
    database: Option<String>,
    /// The database the workspace reported when it opened (`WorkspaceInfo.database`, read
    /// again by a reconnect): with `database`, what [`Workspace::current_database`] gives.
    opened_database: Option<String>,
    /// Bytes moved by every network connection of the workspace (tunnel or drivers).
    traffic: Arc<Traffic>,
    /// The workspace's traffic is counted (see [`counted`]).
    measured: bool,
    rate: RateWindow,
    /// The TLS state the frontend was last given (#641): the weakest of the connections
    /// opened since the workspace's open or its last Reconnect. Later connections are opened
    /// under [`driver::tls::SslMode::pinned`] and refused when weaker ([`admit_later`]), so it never
    /// promises more than a live connection of the workspace has.
    tls: TlsState,
}

/// Control flags of one `changes_apply`, installed in its workspace while it runs.
#[derive(Default)]
struct ApplyCtl {
    /// Cancel was requested: the transaction must not start, or is being interrupted.
    cancel_requested: AtomicBool,
    /// The same request, as a structure commit's driver sees it between two statements
    /// (`Session::apply_ddl_cancellable`): a cancel request that reaches the server while
    /// no statement runs does nothing there.
    statement: StatementCancel,
    /// The browse connection's canceller, once the commit knows its connection.
    canceller: Mutex<Option<Arc<dyn Canceller>>>,
    /// The commit returned (applied, failed, cancelled or errored).
    finished: AtomicBool,
    /// A cancel loop is re-sending cancels for this commit.
    cancelling: AtomicBool,
}

impl ApplyCtl {
    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        self.canceller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// Marks the commit finished and uninstalls its ctl (also on error, panic or drop).
struct EndApply<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
    ctl: Arc<ApplyCtl>,
}

impl Drop for EndApply<'_> {
    fn drop(&mut self) {
        self.ctl.finished.store(true, SeqCst);
        if let Some(ws) = self.mgr.state().workspaces.get_mut(self.workspace_id)
            && ws.applying.as_ref().is_some_and(|c| Arc::ptr_eq(c, &self.ctl))
        {
            ws.applying = None;
        }
    }
}

/// Clears the workspace's `reconnecting` flag when its reconnect ends (also on error, panic
/// or drop).
struct EndReconnect<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
}

impl Drop for EndReconnect<'_> {
    fn drop(&mut self) {
        if let Some(ws) = self.mgr.state().workspaces.get_mut(self.workspace_id) {
            ws.reconnecting = false;
        }
    }
}

impl Workspace {
    /// The database the browse connection is on, as `WorkspaceInfo.database` reports it:
    /// the one switched to, else the one the workspace opened on (`None`: never switched,
    /// and the name could not be read).
    fn current_database(&self) -> Option<&str> {
        self.database
            .as_deref()
            .or(self.opened_database.as_deref())
    }

    /// `Invalid` ([`TAB_ON_OTHER_DATABASE`]) when a table tab's commit or preview names
    /// another database than [`Self::current_database`] (#725). `database` is the one the
    /// tab was opened on; `None` only matches a workspace whose database has no name, so a
    /// caller that names none is refused once the workspace knows its database. Only where
    /// the connection switches database (`Capabilities::database_switch`): elsewhere the
    /// browse connection never leaves the database it opened on.
    ///
    /// Before that, on every engine: `Invalid` ([`TAB_ON_OTHER_TARGET`]) when `target` (the
    /// `WorkspaceInfo.target` the tab was opened on) is not the workspace's (#768): the saved
    /// connection was edited to reach another server and the workspace connected again, so
    /// the same database name may stand for another server's data. `None` is refused.
    fn check_tab_place(&self, tab: &TabPlace) -> AppResult<()> {
        let (database, target) = (tab.database.as_deref(), tab.target.as_deref());
        if target != Some(store::target_id(&self.config).as_str()) {
            return Err(AppError::new(ErrorKind::Invalid, TAB_ON_OTHER_TARGET));
        }
        if driver::capabilities(self.config.kind).database_switch
            && database != self.current_database()
        {
            return Err(AppError::new(ErrorKind::Invalid, TAB_ON_OTHER_DATABASE));
        }
        Ok(())
    }
}

/// Clears the workspace's `switching` flag when its database switch ends (also on error,
/// panic or drop).
struct EndSwitch<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
}

impl Drop for EndSwitch<'_> {
    fn drop(&mut self) {
        if let Some(ws) = self.mgr.state().workspaces.get_mut(self.workspace_id) {
            ws.switching = false;
        }
    }
}

/// How many ids [`Counts::cancelled_early`] keeps.
const EARLY_CANCELS_KEPT: usize = 32;

/// The running browse reads of one kind (filtered counts, or grid pages) of a workspace
/// that can be stopped, by id.
#[derive(Default)]
struct Counts {
    running: HashMap<String, Arc<CountCtl>>,
    /// Ids cancelled before their count was installed: the cancel and the count are two
    /// commands, and the cancel can overtake the count. Such a count stops at once. The
    /// oldest go first.
    cancelled_early: VecDeque<String>,
}

/// Control flags of one count or page started with an id, installed in its workspace while
/// it runs.
#[derive(Default)]
struct CountCtl {
    /// The read's statement: the driver arms it only while the statement holds the
    /// browse connection alone (`Session::query_cancellable`).
    cancel: StatementCancel,
    /// The read returned.
    finished: AtomicBool,
    /// A cancel loop is re-sending cancels for this read.
    cancelling: AtomicBool,
    /// The browse connection the statement runs on (pages): marked lost when a cancel is
    /// not confirmed in time, so the next call rebuilds it
    /// ([`SessionManager::table_page_cancel`]).
    on: Mutex<Option<Arc<dyn Session>>>,
}

impl CountCtl {
    fn set_on(&self, browse: &Arc<dyn Session>) {
        *self.on.lock().unwrap_or_else(|e| e.into_inner()) = Some(browse.clone());
    }

    fn on(&self) -> Option<Arc<dyn Session>> {
        self.on.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// The browse reads started with an id, each kind with ids of its own.
#[derive(Clone, Copy, PartialEq, Debug)]
enum IdRead {
    /// [`SessionManager::table_count_with_id`].
    Count,
    /// [`SessionManager::table_page_with_id`].
    Page,
}

impl IdRead {
    fn of(self, ws: &mut Workspace) -> &mut Counts {
        match self {
            IdRead::Count => &mut ws.counts,
            IdRead::Page => &mut ws.pages,
        }
    }

    fn cancelled(self) -> AppError {
        match self {
            IdRead::Count => count_cancelled(),
            IdRead::Page => page_cancelled(),
        }
    }

    fn already_running(self) -> &'static str {
        match self {
            IdRead::Count => "a count with this id is already running",
            IdRead::Page => "a page with this id is already running",
        }
    }
}

fn count_cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "count cancelled")
}

/// The message of a grid page stopped by [`SessionManager::table_page_cancel`] (#946).
pub const PAGE_CANCELLED: &str = "page cancelled";

fn page_cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, PAGE_CANCELLED)
}

/// Marks the count or page finished and uninstalls its ctl (also on error, panic or drop).
struct EndCount<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
    id: &'a str,
    ctl: Arc<CountCtl>,
    kind: IdRead,
}

impl Drop for EndCount<'_> {
    fn drop(&mut self) {
        self.ctl.finished.store(true, SeqCst);
        if let Some(ws) = self.mgr.state().workspaces.get_mut(self.workspace_id) {
            let reads = self.kind.of(ws);
            if reads
                .running
                .get(self.id)
                .is_some_and(|c| Arc::ptr_eq(c, &self.ctl))
            {
                reads.running.remove(self.id);
            }
        }
    }
}

/// The cancel loop of a count or page started with an id (see
/// [`SessionManager::table_count_cancel`]): requests the cancel, then re-sends it until the
/// read returns, for at most [`CANCEL_TIMEOUT`]. Never `Ok` while the read runs (#733): a
/// call made while another one re-sends waits for that loop's outcome.
async fn cancel_read(ctl: &CountCtl) -> AppResult<()> {
    ctl.cancel.request();
    if ctl.cancelling.swap(true, SeqCst) {
        while ctl.cancelling.load(SeqCst) && !ctl.finished.load(SeqCst) {
            tokio::time::sleep(POLL).await;
        }
        if !ctl.finished.load(SeqCst) {
            return Err(AppError::new(ErrorKind::Connection, CANCEL_TIMED_OUT));
        }
        return Ok(());
    }
    // Frees the loop slot when the loop ends, so a later press re-sends.
    let _end = EndCancelLoop(&ctl.cancelling);
    resend_cancel(&ctl.finished, move || async move {
        ctl.cancel.send().await.map(|_| ())
    })
    .await
}

/// Calls `send` (a cancel, when there is something to cancel) every
/// [`CANCEL_RESEND_INTERVAL`] until `finished`, for at most [`CANCEL_TIMEOUT`]. `Ok` once
/// finished; at the deadline the work still runs, so it is an error (see [`resend_until`]).
async fn resend_cancel<F, Fut>(finished: &AtomicBool, send: F) -> AppResult<()>
where
    F: Fn() -> Fut,
    Fut: Future<Output = AppResult<()>>,
{
    resend_until(|| finished.load(SeqCst), send).await
}

/// Records one send of a cancel loop, cut at the loop's deadline, in `last` (the driver's
/// last answer, `None` until it answered once). A send cut by the deadline is no answer:
/// it counts, as [`CANCEL_REQUEST_TIMED_OUT`], only when the driver never answered at
/// all; a re-send in flight at the deadline must not replace a real answer (#645, #646).
pub(crate) fn record_cancel_answer(
    last: &mut Option<AppResult<()>>,
    sent: Result<AppResult<()>, tokio::time::error::Elapsed>,
) {
    match sent {
        Ok(answer) => *last = Some(answer),
        Err(_) if last.is_none() => {
            *last = Some(Err(AppError::new(
                ErrorKind::Connection,
                CANCEL_REQUEST_TIMED_OUT,
            )));
        }
        Err(_) => {}
    }
}

/// The manager's cancel loop: calls `send` every [`CANCEL_RESEND_INTERVAL`] until
/// `done()`, for at most [`CANCEL_TIMEOUT`]. `Ok` once done; at the deadline the work still
/// runs, so it is an error: the driver's last refusal if its last answer was one,
/// [`CANCEL_REQUEST_TIMED_OUT`] if it never answered, else Connection
/// [`CANCEL_TIMED_OUT`] ([`record_cancel_answer`]).
async fn resend_until<D, F, Fut>(done: D, send: F) -> AppResult<()>
where
    D: Fn() -> bool,
    F: Fn() -> Fut,
    Fut: Future<Output = AppResult<()>>,
{
    let deadline = Instant::now() + CANCEL_TIMEOUT;
    let mut last = None;
    while !done() {
        let now = Instant::now();
        if now >= deadline {
            return Err(match last {
                Some(Err(e)) => e,
                _ => AppError::new(ErrorKind::Connection, CANCEL_TIMED_OUT),
            });
        }
        record_cancel_answer(
            &mut last,
            tokio::time::timeout(deadline - now, send()).await,
        );
        let next = (now + CANCEL_RESEND_INTERVAL).min(deadline);
        while !done() && Instant::now() < next {
            tokio::time::sleep(POLL).await;
        }
    }
    Ok(())
}

/// A workspace's reconnect parameters (held secrets are copies, dropped after use).
struct Reconnect {
    config: ConnectionConfig,
    password: Option<String>,
    ssh_secret: Option<String>,
    slot: TunnelSlot,
    /// The workspace's switched-to database; see [`Workspace::database`].
    database: Option<String>,
    traffic: Arc<Traffic>,
    /// See [`Workspace::tls`].
    tls: TlsState,
}

impl Reconnect {
    /// Points `config` at the switched-to database. Call after `unbind_stale_keyring`,
    /// and read the secrets with the config from before: both compare it with the saved
    /// connection.
    fn apply_database(&mut self) {
        if let Some(db) = self.database.take() {
            self.config.database = Some(db);
        }
    }
}

/// Control flags of one batch. A fresh one is installed for every batch, so no flag
/// can carry over from a previous batch.
#[derive(Default)]
struct BatchCtl {
    /// Cancel was requested: run no further statements.
    cancel_requested: AtomicBool,
    /// A statement is in flight (or about to start) on the driver.
    in_statement: AtomicBool,
    /// A cancel loop is re-sending cancels for this batch (dedupes the loop only).
    cancelling: AtomicBool,
}

struct SqlSession {
    workspace_id: String,
    session: Arc<dyn Session>,
    canceller: Arc<dyn Canceller>,
    /// The running batch, if any. Short lock, never held across `.await`.
    current: Mutex<Option<Arc<BatchCtl>>>,
    /// Cancel loops still alive on this session (they may outlive their batch while a
    /// re-sent cancel is in flight); a new batch waits for them before its first statement.
    resend_loops: AtomicUsize,
    /// A metrics board session (`board_sessions.rs`): it only runs `board_query`, and
    /// nothing but `board_query`, `cancel` and `close_sql_session` reaches it.
    board: Option<board_sessions::BoardSession>,
    /// Process List: what the last `processes_list` on this session read, the only
    /// processes a kill through it may target. Short lock, never held across `.await`.
    listed: Mutex<processes::Listed>,
    /// The texts of the statements the last batch ([`SessionManager::execute_batch`])
    /// started, as they were sent: the only statements the export of a result may run
    /// again ([`SqlClaim::ran`]). Short lock, never held across `.await`.
    ran: Mutex<Vec<String>>,
    /// A statement that may change what later statements of the session do was sent here
    /// (`safety::changes_session`: a ClickHouse `SET`…, #643): from then on every
    /// statement of the session is a write for safe mode (`safety::classify_in_session`),
    /// until the session is closed. Set before the statement is sent, never cleared.
    settings_changed: AtomicBool,
    /// A command on this session panicked ([`SessionManager::quarantine`]): its connection
    /// is being closed and every later call on it but a close, a cancel included (there is
    /// nothing left to cancel), is `ConnectionLost`.
    lost: AtomicBool,
    /// `lost` was set because an export of the tab's result closed the connection
    /// ([`SqlClaim::mark_closed`]): the error says so ([`SESSION_CLOSED_BY_EXPORT`]).
    closed_by_export: AtomicBool,
}

impl SqlSession {
    fn new(workspace_id: &str, session: Arc<dyn Session>) -> Self {
        Self {
            workspace_id: workspace_id.to_string(),
            canceller: session.canceller(),
            session,
            current: Mutex::new(None),
            resend_loops: AtomicUsize::new(0),
            board: None,
            listed: Mutex::new(processes::Listed::default()),
            ran: Mutex::new(Vec::new()),
            settings_changed: AtomicBool::new(false),
            lost: AtomicBool::new(false),
            closed_by_export: AtomicBool::new(false),
        }
    }

    fn ran(&self) -> MutexGuard<'_, Vec<String>> {
        self.ran.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn current(&self) -> MutexGuard<'_, Option<Arc<BatchCtl>>> {
        self.current.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn listed(&self) -> MutexGuard<'_, processes::Listed> {
        self.listed.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Uninstalls the batch's ctl when the batch ends (also on panic or drop).
struct EndBatch<'a>(&'a SqlSession, Arc<BatchCtl>);

impl Drop for EndBatch<'_> {
    fn drop(&mut self) {
        self.1.in_statement.store(false, SeqCst);
        let mut cur = self.0.current();
        if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, &self.1)) {
            *cur = None;
        }
    }
}

/// Claims the session for one batch: refused (`Invalid`) while another runs there. The
/// returned guard uninstalls the batch's ctl when dropped. A cancel loop left over from a
/// previous batch may still have a re-sent cancel in flight; this waits for it to land
/// (at most [`CANCEL_TIMEOUT`]) so it cannot hit the new batch. A cancel requested for the
/// new batch meanwhile is recorded on its ctl, for the caller to honour.
async fn begin_batch(entry: &SqlSession) -> AppResult<(Arc<BatchCtl>, EndBatch<'_>)> {
    let ctl = install_batch(entry)?;
    let end = EndBatch(entry, ctl.clone());
    wait_resend_loops(entry).await;
    Ok((ctl, end))
}

/// Installs a fresh batch ctl in the session's slot: refused while another batch holds it.
fn install_batch(entry: &SqlSession) -> AppResult<Arc<BatchCtl>> {
    let ctl = Arc::new(BatchCtl::default());
    let mut cur = entry.current();
    if cur.is_some() {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "a query is already running",
        ));
    }
    *cur = Some(ctl.clone());
    Ok(ctl)
}

/// Waits (at most [`CANCEL_TIMEOUT`]) for the cancel loops of earlier batches to end.
async fn wait_resend_loops(entry: &SqlSession) {
    let deadline = Instant::now() + CANCEL_TIMEOUT;
    while entry.resend_loops.load(SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(POLL).await;
    }
}

/// A SQL tab's session claimed for one export of its result
/// ([`SessionManager::claim_sql_session`]): its batch slot is held, so no batch runs there
/// meanwhile and the statements its last batch ran ([`Self::ran`]) cannot change. `sql_cancel`
/// on the session raises [`Self::cancel_requested`] and, while [`Self::set_in_statement`] says
/// a statement runs, sends the driver's cancel. Dropping the claim frees the slot.
pub(crate) struct SqlClaim {
    entry: Arc<SqlSession>,
    ctl: Arc<BatchCtl>,
}

impl SqlClaim {
    pub(crate) fn session(&self) -> Arc<dyn Session> {
        self.entry.session.clone()
    }

    pub(crate) fn workspace_id(&self) -> &str {
        &self.entry.workspace_id
    }

    pub(crate) fn dialect(&self) -> Dialect {
        self.entry.session.dialect()
    }

    /// The texts of the statements the session's last batch started, as sent.
    pub(crate) fn ran(&self) -> Vec<String> {
        self.entry.ran().clone()
    }

    /// `sql_cancel` was called on the session since the claim.
    pub(crate) fn cancel_requested(&self) -> bool {
        self.ctl.cancel_requested.load(SeqCst)
    }

    /// Marks a statement in flight (or not): `sql_cancel` sends the driver's cancel only then.
    pub(crate) fn set_in_statement(&self, running: bool) {
        self.ctl.in_statement.store(running, SeqCst);
    }

    /// The export closed the session's connection: every later call on it is
    /// `ConnectionLost` ([`SESSION_CLOSED_BY_EXPORT`]), and the tab opens a new one.
    pub(crate) fn mark_closed(&self) {
        self.entry.closed_by_export.store(true, SeqCst);
        self.entry.lost.store(true, SeqCst);
    }
}

impl Drop for SqlClaim {
    fn drop(&mut self) {
        drop(EndBatch(&self.entry, self.ctl.clone()));
    }
}

/// Frees a commit's cancel-loop slot when its loop ends (also when the call is dropped), so
/// a later cancel re-sends instead of answering `Ok` while the commit runs (#437).
struct EndCancelLoop<'a>(&'a AtomicBool);

impl Drop for EndCancelLoop<'_> {
    fn drop(&mut self) {
        self.0.store(false, SeqCst);
    }
}

/// Decrements the session's live cancel-loop count and frees the batch's loop slot.
struct EndResendLoop<'a>(&'a SqlSession, &'a BatchCtl);

impl Drop for EndResendLoop<'_> {
    fn drop(&mut self) {
        self.1.cancelling.store(false, SeqCst);
        self.0.resend_loops.fetch_sub(1, SeqCst);
    }
}

#[derive(Default)]
struct State {
    workspaces: HashMap<String, Workspace>,
    sessions: HashMap<String, Arc<SqlSession>>,
    /// Board sessions being opened, by workspace id: each holds a slot of
    /// `MAX_BOARD_SESSIONS` from before it connects (`board_sessions.rs`).
    board_reservations: HashMap<String, usize>,
    /// The window (label) each open workspace belongs to, by workspace id: written with
    /// the workspace ([`Opening::settle`], the only place a workspace is inserted) and
    /// removed with it ([`State::take_workspace`]). A workspace without an entry cannot
    /// exist; one that did would be no window's: every window is refused it.
    owners: HashMap<String, String>,
    /// Workspaces being opened ([`SessionManager::open_workspace_for`]), by claim number:
    /// their connection is already held for their window.
    opening: HashMap<u64, Claim>,
    /// How many claims were handed out.
    claims: u64,
}

/// A workspace being opened: the connection, and the window it is opened for.
struct Claim {
    connection_id: String,
    owner: String,
    /// Set by [`SessionManager::cancel_open`]: the open stops where it is (#608).
    cancel: tokio::sync::watch::Sender<bool>,
}

impl State {
    /// The window that owns the workspace `workspace_id`; `None` when no such workspace
    /// is open (or it has no owner entry, which never happens: see `owners`).
    fn owner_of(&self, workspace_id: &str) -> Option<&str> {
        self.owners.get(workspace_id).map(String::as_str)
    }

    /// The open workspace `workspace_id` is not `label`'s. Fails closed: a workspace
    /// without an owner entry is nobody's.
    fn is_foreign(&self, workspace_id: &str, label: &str) -> bool {
        self.workspaces.contains_key(workspace_id) && self.owner_of(workspace_id) != Some(label)
    }

    /// The window that holds the connection: one of its workspaces is open there, or is
    /// being opened there.
    fn owner_of_connection(&self, connection_id: &str) -> Option<&str> {
        if connection_id.is_empty() {
            // Not a saved connection: nothing to hold.
            return None;
        }
        self.workspaces
            .iter()
            .find(|(_, ws)| ws.config.id == connection_id)
            .and_then(|(id, _)| self.owner_of(id))
            .or_else(|| {
                self.opening
                    .values()
                    .find(|c| c.connection_id == connection_id)
                    .map(|c| c.owner.as_str())
            })
    }

    /// Another window than `label` holds the connection (a workspace open or being opened
    /// there). Fails closed like [`Self::is_foreign`].
    fn held_elsewhere(&self, connection_id: &str, label: &str) -> bool {
        if connection_id.is_empty() {
            return false;
        }
        self.workspaces
            .iter()
            .any(|(id, ws)| ws.config.id == connection_id && self.is_foreign(id, label))
            || self
                .opening
                .values()
                .any(|c| c.connection_id == connection_id && c.owner != label)
    }

    /// Takes the workspace out of the map, with its owner entry and its SQL sessions:
    /// from here on nothing finds them, and the caller closes them
    /// ([`SessionManager::close_taken`]).
    fn take_workspace(&mut self, workspace_id: &str) -> Option<(Workspace, Vec<Arc<SqlSession>>)> {
        let ws = self.workspaces.remove(workspace_id)?;
        self.owners.remove(workspace_id);
        let sessions = ws
            .sql_sessions
            .iter()
            .filter_map(|id| self.sessions.remove(id))
            .collect();
        Some((ws, sessions))
    }
}

/// A workspace being opened for a window: its [`Claim`], dropped when the open ends
/// (opened, failed, or its future dropped).
struct Opening<'a> {
    mgr: &'a SessionManager,
    claim: u64,
}

impl Opening<'_> {
    /// Hands the opened workspace to the window that claimed it. When the claim is gone
    /// ([`SessionManager::close_owned_by`]: that window was closed, or its page reloaded,
    /// while the connection was opening) or was cancelled ([`SessionManager::cancel_open`]),
    /// nothing is inserted and the workspace comes back to be closed, with the error the
    /// open ends with (`None`: handed over). One lock for the check and the insertion.
    fn settle(&self, workspace_id: &str, ws: Workspace) -> Option<(Workspace, AppError)> {
        let mut st = self.mgr.state();
        let Some(claim) = st.opening.get(&self.claim) else {
            return Some((ws, AppError::new(ErrorKind::Cancelled, WINDOW_CLOSED)));
        };
        if *claim.cancel.borrow() {
            return Some((ws, AppError::new(ErrorKind::Cancelled, OPEN_CANCELLED)));
        }
        let owner = claim.owner.clone();
        st.owners.insert(workspace_id.to_string(), owner);
        st.workspaces.insert(workspace_id.to_string(), ws);
        None
    }

    /// Resolves once the open is cancelled ([`SessionManager::cancel_open`]); never when it
    /// is not. A cancel sent before this is called is seen too (the channel keeps it).
    fn cancelled(&self) -> impl Future<Output = ()> + Send + 'static {
        let rx = self
            .mgr
            .state()
            .opening
            .get(&self.claim)
            .map(|c| c.cancel.subscribe());
        async move {
            match rx {
                Some(mut rx) => {
                    if rx.wait_for(|c| *c).await.is_err() {
                        // The claim is gone (the window closed): `settle` says so.
                        std::future::pending::<()>().await;
                    }
                }
                None => std::future::pending::<()>().await,
            }
        }
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        self.mgr.state().opening.remove(&self.claim);
    }
}


pub struct SessionManager {
    store: Arc<ConnectionStore>,
    secrets: Arc<dyn SecretStore>,
    known_hosts: KnownHosts,
    /// Replaces `~/.ssh/config` (tests); otherwise it is re-read at each connect.
    ssh_config: Option<Arc<SshConfigFile>>,
    /// The experimental engines switched on: read from the environment once, when the
    /// manager is built ([`Self::with_flags`] replaces them in tests).
    flags: flags::AppFlags,
    /// Previewed imports (with their secrets) waiting for a commit.
    imports: PendingImports,
    /// The export file last picked for an import, re-read by a retry.
    import_pick: LastPick,
    state: Mutex<State>,
    /// `<app data>/queries`: saved queries, one folder per connection.
    queries_dir: Option<PathBuf>,
    /// Completion catalogs per `(workspace, schema)`.
    catalogs: CatalogCache,
    /// Running file exports and imports, and the files picked for an import.
    transfers: Arc<Transfers>,
    /// Document reads in flight, for [`Self::documents_cancel`].
    doc_reads: DocReads,
    /// Users reads in flight, for [`Self::users_cancel`].
    users_reads: UsersReads,
    /// Held (inside the blocking work, never across an `.await`) by a save or a delete of
    /// a connection, which writes the keyring then the row, and by each keyring read with
    /// its identity check ([`Self::bound_secret`]): a read never sees a connection half
    /// saved, its old identity with its new secret.
    identity: Arc<Mutex<()>>,
    /// The keyring cleanup is armed (`with_keyring_sweep`) / has been started this run.
    sweep_on_use: bool,
    sweep_started: AtomicBool,
    /// Set once the saved connections were checked for a password in a saved field
    /// ([`Self::list_connections`]).
    leaks_repaired: Arc<Mutex<bool>>,
    /// Server-side time limit of a board query (`readonly::WIDGET_TIMEOUT`; tests shorten
    /// it, see `board_sessions.rs`).
    widget_timeout: Duration,
}

/// Takes the connection identity lock ([`SessionManager::identity`]).
fn lock_identity(identity: &Mutex<()>) -> MutexGuard<'_, ()> {
    // It guards no data: a poisoned lock is as good as a clean one.
    identity.lock().unwrap_or_else(|e| e.into_inner())
}

fn workspace_not_found(id: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("workspace {id} not found"))
}

fn session_not_found(id: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("SQL session {id} not found"))
}

/// Runs blocking work (SQLite store, OS keyring, files of `ssh`) off the async runtime
/// threads.
pub(crate) async fn blocking<T, F>(f: F) -> AppResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> AppResult<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(AppError::from)?
}

/// Connects with `cfg`, through `tunnel` when there is one (`host` stays the DB host as
/// seen from the SSH server, which is also the TLS name). A direct connection counts its
/// bytes into `traffic` when given (through SSH the tunnel does).
async fn connect(
    flags: flags::AppFlags,
    cfg: &ConnectionConfig,
    password: Option<String>,
    tunnel: Option<&Arc<SshTunnel>>,
    traffic: Option<&Arc<Traffic>>,
) -> AppResult<AnySession> {
    check_config(cfg, flags)?;
    let mut params = connect_params(cfg, password, tunnel);
    if tunnel.is_none() && counted(cfg) {
        params.traffic = traffic.cloned();
    }
    driver::connect_with(&params, flags).await
}

/// A later connection of a workspace (browse rebuild, query, job or board session; #641),
/// kept only when it is not weaker than the state the frontend was given (`recorded`,
/// [`Workspace::tls`]): nothing reports it, so a weaker one would leave the indicator
/// promising more than the workspace has. Closed and refused (`TlsUnavailable`) otherwise.
/// Opened under [`driver::tls::SslMode::pinned`], none is expected to be weaker: this holds for any
/// driver that reports its state.
///
/// The state is read before connecting: a Reconnect that completes meanwhile may raise it.
/// Every registration of a later connection therefore checks again, under the state lock
/// ([`weaker_than_shown`]).
async fn admit_later(session: AnySession, recorded: TlsState) -> AppResult<AnySession> {
    if session.base().tls_state().is_weaker_than(recorded) {
        let _ = close_bounded(session).await;
        return Err(driver::tls::tls_unavailable());
    }
    Ok(session)
}

/// Whether `session` is weaker than the state the workspace shows ([`Workspace::tls`]), as
/// read under the state lock at registration (#641): a query, job or board session whose
/// connect started before a Reconnect raised that state must not be kept.
fn weaker_than_shown(ws: &Workspace, session: &dyn Session) -> bool {
    session.tls_state().is_weaker_than(ws.tls)
}

/// The engine checks on `cfg`: for the experimental engines (SQL Server, ClickHouse, Redis)
/// their flag in `flags`, then what the driver does not take (those and MongoDB). To save,
/// to test and to open. Other drivers pass.
fn check_config(cfg: &ConnectionConfig, flags: flags::AppFlags) -> AppResult<()> {
    check_sqlserver_config_with(cfg, flags.sqlserver)?;
    check_clickhouse_config_with(cfg, flags.clickhouse)?;
    check_mongo_config(cfg)?;
    check_redis_config_with(cfg, flags.redis)?;
    // Every engine: a host that is not one (a typed URL with its password, #483) is never
    // saved, tested nor dialed. After the engines' own checks, which say more (`srv\INSTANCE`).
    match store::host_problem(cfg) {
        Some(message) => Err(AppError::new(ErrorKind::Invalid, message)),
        None => Ok(()),
    }
}

/// [`check_config`] before anything is read or contacted to connect with `cfg` (the
/// keyring, an SSH server, the database).
fn check_connectable(cfg: &ConnectionConfig, flags: flags::AppFlags) -> AppResult<()> {
    check_config(cfg, flags)?;
    Ok(())
}

/// Whether a workspace on `cfg` has its network bytes counted: PostgreSQL, MySQL and
/// MariaDB (`Capabilities::throughput`), through SSH or over TCP. Not a PostgreSQL
/// Unix-socket directory given as host: no network there.
fn counted(cfg: &ConnectionConfig) -> bool {
    driver::capabilities(cfg.kind).throughput
        && (ssh_of(cfg).is_some() || !cfg.host.starts_with('/'))
}

/// What a workspace on `cfg` offers: its driver's capabilities, `throughput` only when
/// its bytes are actually counted ([`counted`]), so the pill never keeps a slot that
/// would stay blank.
fn workspace_capabilities(cfg: &ConnectionConfig) -> Capabilities {
    Capabilities {
        throughput: counted(cfg),
        diagrams: diagrams_on(cfg.kind, std::env::var(flags::ENV_VAR).ok().as_deref()),
        ..driver::capabilities(cfg.kind)
    }
}

/// Whether a workspace of `kind` offers ER diagrams: its driver draws them and, while they
/// are being built, `experimental` (the `TABLEMAX_EXPERIMENTAL` value) names `diagrams`.
fn diagrams_on(kind: DriverKind, experimental: Option<&str>) -> bool {
    driver::capabilities(kind).diagrams && flags::experimental_in(experimental, "diagrams")
}

fn connect_params(
    cfg: &ConnectionConfig,
    password: Option<String>,
    tunnel: Option<&Arc<SshTunnel>>,
) -> ConnectParams {
    ConnectParams {
        kind: cfg.kind,
        host: cfg.host.clone(),
        port: cfg.port,
        user: cfg.user.clone(),
        password,
        database: cfg.database.clone(),
        sqlite_path: cfg.sqlite_path.as_ref().map(Into::into),
        ssl: cfg.ssl.clone(),
        tunnel: tunnel.cloned(),
        mongo: cfg.mongo.clone(),
        traffic: None,
    }
}

/// The CA file extensions the SQL Server driver reads.
const SQLSERVER_CA_EXTENSIONS: [&str; 3] = ["pem", "crt", "der"];

/// Refuses a SQL Server connection (to save, to test or to open) while the feature is off
/// (`enabled`), with a TLS mode the driver does not offer, a client certificate or key, a
/// CA file that is not a `.pem`, `.crt` or `.der`, a named instance (`host\INSTANCE`) or
/// port 0. Each message says what to change. Other drivers pass.
fn check_sqlserver_config_with(cfg: &ConnectionConfig, enabled: bool) -> AppResult<()> {
    if cfg.kind != DriverKind::SqlServer {
        return Ok(());
    }
    crate::flags::ensure_sqlserver_enabled(enabled)?;
    let invalid = |message: &str| Err(AppError::new(ErrorKind::Invalid, message));
    if !driver::tls::ssl_modes_for(cfg.kind).contains(&cfg.ssl.mode) {
        return invalid(
            "SQL Server connections support the TLS modes disable, prefer, require and verify-full only",
        );
    }
    if cfg.ssl.cert_file.is_some() || cfg.ssl.key_file.is_some() {
        return invalid(
            "SQL Server connections do not use a client certificate or key: remove them from the TLS settings",
        );
    }
    if let Some(ca) = &cfg.ssl.ca_file {
        let extension = Path::new(ca).extension().and_then(|e| e.to_str());
        let known = extension
            .is_some_and(|e| SQLSERVER_CA_EXTENSIONS.iter().any(|k| e.eq_ignore_ascii_case(k)));
        if !known {
            return invalid(
                "the CA file of a SQL Server connection must be one certificate in a .pem, .crt or .der file",
            );
        }
    }
    if cfg.host.contains('\\') {
        return invalid(
            "named instances are not supported yet: give the instance's port instead",
        );
    }
    if cfg.port == 0 {
        return invalid(
            "the port of a SQL Server connection cannot be 0: give the server's port (1433 by default)",
        );
    }
    Ok(())
}

/// Refuses a ClickHouse connection (to save, to test or to open) while the feature is off
/// (`enabled`) or with a TLS mode the driver does not offer (`prefer`: HTTP and HTTPS are
/// two ports). Other drivers pass.
fn check_clickhouse_config_with(cfg: &ConnectionConfig, enabled: bool) -> AppResult<()> {
    if cfg.kind != DriverKind::ClickHouse {
        return Ok(());
    }
    crate::flags::ensure_clickhouse_enabled(enabled)?;
    if !driver::tls::ssl_modes_for(cfg.kind).contains(&cfg.ssl.mode) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "ClickHouse connections support the TLS modes disable, require, verify-ca and verify-full",
        ));
    }
    Ok(())
}

/// Refuses a MongoDB connection (to save or to open) with an SSL mode the driver does not
/// offer, or without its MongoDB settings. No experimental flag since #76. Other drivers
/// pass.
fn check_mongo_config(cfg: &ConnectionConfig) -> AppResult<()> {
    if cfg.kind != DriverKind::MongoDb {
        return Ok(());
    }
    if !driver::tls::ssl_modes_for(cfg.kind).contains(&cfg.ssl.mode) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "MongoDB connections support the TLS modes disable, require and verify-full only",
        ));
    }
    if cfg.mongo.is_none() {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "the MongoDB settings of this connection are missing",
        ));
    }
    Ok(())
}

/// Before a MongoDB connection is saved: its advanced options are only the allowed keys
/// (`mongo::options::check_saved_options`, #762). Not part of [`check_config`], which also
/// runs when a connection opens: a row saved earlier with another key still opens (the
/// driver options skip such a key). Other drivers pass.
fn check_mongo_options(cfg: &ConnectionConfig) -> AppResult<()> {
    match (&cfg.kind, &cfg.mongo) {
        (DriverKind::MongoDb, Some(m)) => driver::mongo::options::check_saved_options(&m.options),
        _ => Ok(()),
    }
}

/// Longest Redis key separator, in characters (spec R7).
const REDIS_SEPARATOR_MAX_CHARS: usize = 8;

/// Refuses a Redis connection (to save, test or open) while the feature is off
/// (`enabled`), with a TLS mode the driver does not offer, a database that is not an
/// index (`""` or absent = 0), or a key separator with a `\` or longer than
/// [`REDIS_SEPARATOR_MAX_CHARS`]. Other drivers pass.
fn check_redis_config_with(cfg: &ConnectionConfig, enabled: bool) -> AppResult<()> {
    if cfg.kind != DriverKind::Redis {
        return Ok(());
    }
    crate::flags::ensure_redis_enabled(enabled)?;
    let invalid = |m: &str| Err(AppError::new(ErrorKind::Invalid, m));
    if !driver::tls::ssl_modes_for(cfg.kind).contains(&cfg.ssl.mode) {
        return invalid(
            "Redis connections support the TLS modes disable, require, verify-ca and verify-full only",
        );
    }
    let db = cfg.database.as_deref().unwrap_or_default();
    let index = db.bytes().all(|b| b.is_ascii_digit()) && db.parse::<u32>().is_ok();
    if !db.is_empty() && !index {
        return invalid("the Redis database must be a number (0, 1, 2…)");
    }
    if let Some(redis) = &cfg.redis {
        if redis.separator.contains('\\') {
            return invalid("the key separator cannot contain a backslash");
        }
        if redis.separator.chars().count() > REDIS_SEPARATOR_MAX_CHARS {
            return invalid("the key separator is 8 characters at most");
        }
    }
    Ok(())
}

/// Before an SSH tunnel opens for a MongoDB connection: [`check_mongo_config`], then
/// what a tunnel cannot carry (`mongo::options::check_tunnel`). Other drivers pass.
fn check_mongo_tunnel(cfg: &ConnectionConfig) -> AppResult<()> {
    if cfg.kind != DriverKind::MongoDb {
        return Ok(());
    }
    check_mongo_config(cfg)?;
    driver::mongo::options::check_tunnel(&connect_params(cfg, None, None))
}

/// The SQL session of `session`; a session of another family is closed and refused.
async fn sql_only(session: AnySession) -> AppResult<Arc<dyn Session>> {
    match session.sql() {
        Ok(sql) => Ok(sql.clone()),
        Err(e) => {
            let _ = session.base().close().await;
            Err(e)
        }
    }
}

/// The statement that reads the database a connection is on, for the engines whose
/// connection lands on a database nobody named (PostgreSQL: the one named like the user;
/// SQL Server: the login's default database). `None` for the others.
fn current_database_sql(kind: DriverKind) -> Option<&'static str> {
    match kind {
        DriverKind::Postgres => Some("SELECT current_database()::text"),
        DriverKind::SqlServer => Some("SELECT DB_NAME()"),
        _ => None,
    }
}

/// The database a freshly opened browse connection is on: the configured one, else (for
/// PostgreSQL and SQL Server, see [`current_database_sql`], and ClickHouse, through a read
/// of its own) asked from the server. Best effort: `None` when unknown. Redis: the schema of
/// its logical database (`db3`, `db0` when none is set), the one the workspace opens on.
async fn opened_database(cfg: &ConnectionConfig, browse: &AnySession) -> Option<String> {
    use crate::value::CellValue;
    if cfg.kind == DriverKind::Redis {
        let index = non_empty(cfg.database.as_deref()).unwrap_or("0").parse().ok()?;
        return Some(driver::redis::key::schema_name(index));
    }
    if let Some(db) = non_empty(cfg.database.as_deref()) {
        return Some(db.to_string());
    }
    if cfg.kind == DriverKind::ClickHouse {
        // A read of TableMax's own: `execute` is the SQL tab's, with its settings.
        let stmt = driver::query::Statement {
            sql: driver::clickhouse::meta::CURRENT_DATABASE_SQL.into(),
            params: Vec::new(),
        };
        let rs = browse.sql().ok()?.query(&stmt).await.ok()?;
        return match rs.rows.into_iter().next()?.into_iter().next()? {
            CellValue::Text(s) => Some(s),
            _ => None,
        };
    }
    let out = browse
        .sql()
        .ok()?
        .execute(current_database_sql(cfg.kind)?)
        .await
        .ok()?;
    match out.result?.rows.into_iter().next()?.into_iter().next()? {
        CellValue::Text(s) => Some(s),
        _ => None,
    }
}

/// Bounds `fut` by [`SSH_OPEN_TIMEOUT`] (Connection "ssh connection timed out").
async fn with_ssh_timeout<T>(fut: impl Future<Output = AppResult<T>>) -> AppResult<T> {
    tokio::time::timeout(SSH_OPEN_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| {
            Err(AppError::new(
                ErrorKind::Connection,
                "ssh connection timed out",
            ))
        })
}

/// The SSH settings that apply to `cfg` (SQLite never uses a tunnel).
fn ssh_of(cfg: &ConnectionConfig) -> Option<&SshSettings> {
    cfg.ssh.as_ref().filter(|_| cfg.kind != DriverKind::Sqlite)
}

/// Requests cancellation of the batch running on `entry` (no-op when idle).
/// Records `cancel_requested` on the batch first (so no further statement starts,
/// even if another cancel loop is already active), then sends the driver cancel and
/// re-sends it every [`CANCEL_RESEND_INTERVAL`] until the in-flight statement
/// returns, for at most [`CANCEL_TIMEOUT`]. On timeout the request stays recorded (the
/// batch stops after the statement) but the statement still runs, so it is an error (as
/// in [`resend_until`]: a re-send cut by the deadline is no answer). Only the re-send
/// loop is deduplicated: a cancel made while another one re-sends waits for that loop and
/// has the same contract (Ok once the statement returned, else Connection
/// [`CANCEL_TIMED_OUT`]).
async fn request_cancel(entry: &SqlSession) -> AppResult<()> {
    let Some(ctl) = entry.current().clone() else {
        return Ok(());
    };
    ctl.cancel_requested.store(true, SeqCst);
    if ctl.cancelling.swap(true, SeqCst) {
        // Another loop is already re-sending for this batch: wait for its outcome.
        while ctl.cancelling.load(SeqCst) && ctl.in_statement.load(SeqCst) {
            tokio::time::sleep(POLL).await;
        }
        if ctl.in_statement.load(SeqCst) {
            return Err(AppError::new(ErrorKind::Connection, CANCEL_TIMED_OUT));
        }
        return Ok(());
    }
    // Count the loop before reading `in_statement`: a batch starting after this point
    // waits for the loop, so a late re-send cannot hit its first statement.
    entry.resend_loops.fetch_add(1, SeqCst);
    let _end = EndResendLoop(entry, &ctl);
    resend_until(
        || !ctl.in_statement.load(SeqCst),
        || entry.canceller.cancel(),
    )
    .await
}

/// Stops whatever runs on the session, then closes its connection ([`close_bounded`]):
/// up to [`CANCEL_TIMEOUT`] + [`CLOSE_TIMEOUT`] (10 s) when the statement ignores both.
async fn shutdown_sql(entry: &SqlSession) -> AppResult<()> {
    let _ = request_cancel(entry).await;
    close_bounded(AnySession::Sql(entry.session.clone())).await
}

/// Closes `session`, waiting at most [`CLOSE_TIMEOUT`]: a driver's close may wait for a
/// statement that ignored its cancel. The close runs in a task of its own, so past the
/// bound it still completes in the background once that statement returns; nothing uses
/// the connection any more, so that is not an error.
async fn close_bounded(session: AnySession) -> AppResult<()> {
    // Past the bound this close is abandoned to the background. The stuck statement can
    // still commit when it is an autocommit write or a COMMIT (unavoidable, as before);
    // inside an explicit transaction nothing more is sent, so the server rolls it back
    // only when the connection is torn down (no explicit ROLLBACK; on a direct MySQL
    // connection its row locks are held until then). Through SSH the tunnel may close
    // before the abandoned close finishes, which only ends that connection sooner.
    let close = tokio::spawn(async move { session.base().close().await });
    match tokio::time::timeout(CLOSE_TIMEOUT, close).await {
        Ok(Ok(closed)) => closed,
        Ok(Err(e)) => Err(e.into()),
        Err(_) => Ok(()),
    }
}

/// Ends a browse rebuild ([`SessionManager::browse_any`]): closes the replaced connection
/// (`old`, already gone) and returns `fresh`; or, when the workspace was closed while
/// `fresh` was being opened (`old` = `None`), closes `fresh` and reports the workspace
/// NotFound. Each close is [`close_bounded`].
async fn settle_browse_swap(
    workspace_id: &str,
    old: Option<AnySession>,
    fresh: AnySession,
) -> AppResult<AnySession> {
    match old {
        Some(old) => {
            let _ = close_bounded(old).await;
            Ok(fresh)
        }
        None => {
            let _ = close_bounded(fresh).await;
            Err(workspace_not_found(workspace_id))
        }
    }
}

/// The whole value of one cell through `browse` (see [`SessionManager::cell_value`]).
async fn read_cell_value(
    browse: &dyn Session,
    info: &TableInfo,
    key: &RowKey,
    column: &str,
) -> AppResult<CellValue> {
    let d = browse.dialect();
    let gone = || AppError::new(ErrorKind::NotFound, STALE_ROW);
    // Binary columns: no size check (always a preview).
    let bytes = match build_cell_size(d, info, key, column)? {
        None => 0,
        Some(stmt) => match browse
            .query(&stmt)
            .await?
            .rows
            .first()
            .and_then(|r| r.first())
        {
            None => return Err(gone()),
            Some(CellValue::Int(n)) => (*n).max(0) as u64,
            Some(CellValue::BigInt(s) | CellValue::Decimal(s)) => s.parse().unwrap_or(u64::MAX),
            // NULL: nothing to load.
            Some(_) => 0,
        },
    };
    if bytes > MAX_EDIT_BYTES {
        return Err(AppError::new(
            ErrorKind::Invalid,
            format!("value too large to edit ({} MB)", bytes.div_ceil(1 << 20)),
        ));
    }
    let rs = browse
        .query_full(&build_cell_value(d, info, key, column)?)
        .await?;
    rs.rows
        .into_iter()
        .next()
        .and_then(|r| r.into_iter().next())
        .ok_or_else(gone)
}

impl SessionManager {
    /// `known_hosts`: the system file (read only) and the app file (written when the
    /// user trusts a host key).
    pub fn new(
        store: Arc<ConnectionStore>,
        secrets: Arc<dyn SecretStore>,
        known_hosts: KnownHosts,
    ) -> Self {
        Self {
            store,
            secrets,
            known_hosts,
            ssh_config: None,
            flags: flags::app_flags(),
            imports: PendingImports::new(IMPORT_TTL),
            import_pick: LastPick::default(),
            state: Mutex::new(State::default()),
            queries_dir: None,
            catalogs: CatalogCache::new(CATALOG_TTL),
            transfers: Arc::new(Transfers::new()),
            doc_reads: DocReads::default(),
            users_reads: UsersReads::default(),
            identity: Arc::default(),
            sweep_on_use: false,
            sweep_started: AtomicBool::new(false),
            leaks_repaired: Default::default(),
            widget_timeout: driver::readonly::WIDGET_TIMEOUT,
        }
    }

    /// The file transfer jobs (export, import) of every workspace.
    pub fn transfers(&self) -> Arc<Transfers> {
        self.transfers.clone()
    }

    /// Replaces the catalog cache lifetime (tests).
    #[doc(hidden)]
    pub fn with_catalog_ttl(mut self, ttl: Duration) -> Self {
        self.catalogs = CatalogCache::new(ttl);
        self
    }

    /// Where saved queries live (`<app data>/queries`); without it they are unavailable.
    pub fn with_queries_dir(mut self, dir: PathBuf) -> Self {
        self.queries_dir = Some(dir);
        self
    }

    /// Keeps previewed imports committable for `ttl` instead of [`IMPORT_TTL`].
    pub fn with_import_ttl(mut self, ttl: Duration) -> Self {
        self.imports = PendingImports::new(ttl);
        self
    }

    /// Resolves SSH aliases with `config` instead of `~/.ssh/config`.
    pub fn with_ssh_config(mut self, config: SshConfigFile) -> Self {
        self.ssh_config = Some(Arc::new(config));
        self
    }

    /// Replaces the experimental flags read from the environment (tests).
    #[doc(hidden)]
    pub fn with_flags(mut self, flags: flags::AppFlags) -> Self {
        self.flags = flags;
        self
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Map updates never panic half-way, so a poisoned lock still holds consistent data.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A SQL session for statements of any kind: a board session is refused
    /// (`boards::BOARD_SESSION_ONLY`) before anything is sent, so a command added later
    /// cannot reuse one by mistake (its session default is read-only; see
    /// `board_sessions.rs`).
    fn sql_entry(&self, session_id: &str) -> AppResult<Arc<SqlSession>> {
        let entry = self.any_entry(session_id)?;
        if entry.board.is_some() {
            return Err(AppError::new(
                ErrorKind::Invalid,
                boards::BOARD_SESSION_ONLY,
            ));
        }
        Ok(entry)
    }

    /// A SQL session of either kind (query or board): for cancel and close only.
    fn any_entry(&self, session_id: &str) -> AppResult<Arc<SqlSession>> {
        let entry = self
            .state()
            .sessions
            .get(session_id)
            .cloned()
            .ok_or_else(|| session_not_found(session_id))?;
        if entry.lost.load(SeqCst) {
            // The page drops a lost session and opens a new one (`QueryTab`, boards).
            let message = if entry.closed_by_export.load(SeqCst) {
                SESSION_CLOSED_BY_EXPORT
            } else {
                SESSION_QUARANTINED
            };
            return Err(AppError::new(ErrorKind::ConnectionLost, message));
        }
        Ok(entry)
    }

    /// Runs `f` on the store once the saved connections were repaired of any password found
    /// in a saved field (`store::repair_leaked_secrets`, #483; once per process, best effort:
    /// a failure leaves them as they were, for the next call). The flag is taken inside the
    /// blocking work, so a second window listing at the same time waits for the repair.
    async fn after_leak_repair<T: Send + 'static>(
        &self,
        f: impl FnOnce(&ConnectionStore) -> AppResult<T> + Send + 'static,
    ) -> AppResult<T> {
        let (store, secrets, identity, done) = (
            self.store.clone(),
            self.secrets.clone(),
            self.identity.clone(),
            self.leaks_repaired.clone(),
        );
        blocking(move || {
            {
                let mut done = done.lock().unwrap_or_else(|e| e.into_inner());
                if !*done {
                    let _identity = lock_identity(&identity);
                    *done = store::repair_leaked_secrets(&store, secrets.as_ref()).is_ok();
                }
            }
            f(&store)
        })
        .await
    }

    /// The saved connections, repaired first ([`Self::after_leak_repair`]).
    pub async fn list_connections(&self) -> AppResult<Vec<ConnectionConfig>> {
        self.after_leak_repair(|store| store.list()).await
    }

    /// The notice of a data folder that could not be written at start (#593): the same
    /// answer every time it is asked.
    pub fn data_folder_notice(&self) -> Option<store::DataFolderNotice> {
        self.store.notice()
    }

    /// The notice of the start-up repair, due once (the first window that asks gets it).
    pub async fn repair_notice(&self) -> AppResult<store::RepairNotice> {
        self.after_leak_repair(|store| store.take_repair_notice()).await
    }

    pub async fn save_connection(
        &self,
        cfg: ConnectionConfig,
        password: Option<String>,
        ssh_secret: Option<String>,
    ) -> AppResult<ConnectionConfig> {
        check_config(&cfg, self.flags)?;
        check_mongo_options(&cfg)?;
        let (st, sec, identity) = (
            self.store.clone(),
            self.secrets.clone(),
            self.identity.clone(),
        );
        let wrote = password.is_some() || ssh_secret.is_some();
        let saved = blocking(move || {
            let _identity = lock_identity(&identity);
            store::save_connection(&st, sec.as_ref(), cfg, password, ssh_secret)
        })
        .await;
        if wrote && saved.is_ok() {
            self.keyring_used();
        }
        saved
    }

    /// Reads the TablePlus export at `path` (decrypted with `password`) and keeps its
    /// entries, secrets included, as a pending import; the preview carries no secret.
    pub async fn import_tableplus_preview(
        &self,
        path: PathBuf,
        password: String,
    ) -> AppResult<ImportPreview> {
        let store = self.store.clone();
        let (entries, warnings, existing) = blocking(move || {
            let data = import::read_export(&path)?;
            let plain = import::rncryptor::decrypt(&data, &password)?;
            let (entries, warnings) = import::tableplus::parse_export(&plain)?;
            Ok((entries, warnings, store.list()?))
        })
        .await?;
        let items = import::preview_items(&entries, &existing);
        let import_id = self.imports.insert(entries);
        Ok(ImportPreview {
            import_id,
            items,
            warnings,
        })
    }

    /// [`Self::import_tableplus_preview`] of the file [`LastPick::resolve`] gives: the
    /// last picked one when `reuse_pick` (a retry with another password), else the one
    /// `pick` returns. `None` when the picker is cancelled.
    pub async fn import_tableplus_preview_picked<F, Fut>(
        &self,
        password: String,
        reuse_pick: bool,
        pick: F,
    ) -> AppResult<Option<ImportPreview>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = AppResult<Option<PathBuf>>>,
    {
        let Some(path) = self.import_pick.resolve(reuse_pick, pick).await? else {
            return Ok(None);
        };
        self.import_tableplus_preview(path, password)
            .await
            .map(Some)
    }

    /// Drops a pending import and its secrets (none, unknown or expired id: nothing to do)
    /// and forgets the remembered export file: the import dialog is closing.
    pub fn import_tableplus_discard(&self, import_id: Option<&str>) {
        if let Some(id) = import_id {
            self.imports.discard(id);
        }
        self.import_pick.clear();
    }

    /// Saves the entries of a pending import at `indexes`, drops the import and forgets
    /// the remembered export file (NotFound "import expired" when unknown or older than
    /// its TTL: the file stays remembered, so the retry can re-read it).
    pub async fn import_tableplus_commit(
        &self,
        import_id: &str,
        indexes: &[usize],
    ) -> AppResult<ImportResult> {
        let entries = self.imports.take(import_id, indexes)?;
        self.import_pick.clear();
        let (st, sec) = (self.store.clone(), self.secrets.clone());
        blocking(move || Ok(import::commit_entries(&st, sec.as_ref(), entries))).await
    }

    /// Concrete host aliases of `~/.ssh/config`.
    pub async fn ssh_hosts(&self) -> AppResult<Vec<String>> {
        let config = self.ssh_config.clone();
        blocking(move || Ok(config.unwrap_or_else(|| Arc::new(user_config())).aliases())).await
    }

    /// Arms the daily keyring cleanup (`keyring_sweep`): it then runs once per process, in the
    /// background, after the first successful keyring use (see [`Self::keyring_used`]).
    pub fn with_keyring_sweep(mut self) -> Self {
        self.sweep_on_use = true;
        self
    }

    /// Called after a save that wrote the keyring or a connect that read it: the collection
    /// is unlocked by the user's own action, so the cleanup's deletes cannot open an unlock
    /// prompt of their own (a locked Linux collection asks, unbounded). Starts the cleanup
    /// once. It holds the identity lock for one entry at a time, never across the run. Never
    /// an error; a failure is one stderr line with counts.
    fn keyring_used(&self) {
        if !self.sweep_on_use || self.sweep_started.swap(true, SeqCst) {
            return;
        }
        let (st, sec, identity) = (self.store.clone(), self.secrets.clone(), self.identity.clone());
        tauri::async_runtime::spawn(async move {
            let report = blocking(move || {
                Ok(keyring_sweep::sweep_if_due(&st, sec.as_ref(), crate::updates::now_ms(), &keyring_sweep::LIMITS, || {
                    lock_identity(&identity)
                }))
            })
            .await;
            if let Ok(report) = report
                && (report.failed > 0 || report.cut_short)
            {
                crate::stderr::notice(&format!(
                    "tablemax: keyring cleanup: {} of {} removals failed{}",
                    report.failed,
                    report.calls,
                    if report.cut_short { ", stopped early" } else { "" }
                ));
            }
        });
    }

    pub async fn delete_connection(&self, id: &str) -> AppResult<()> {
        let (st, sec, id) = (self.store.clone(), self.secrets.clone(), id.to_string());
        let (queries, identity) = (self.queries_dir.clone(), self.identity.clone());
        blocking(move || {
            // A store that cannot be written refuses first: moving the queries aside before
            // that refusal, on an empty stand-in that lists no connection, deleted them (#593).
            st.ensure_writable()?;
            // Saved queries may hold sensitive values like the history: they go with
            // the connection. Their folder is moved aside first (a failure there keeps
            // everything, so the user can retry), then the connection is deleted. The
            // folder goes back if the connection is still saved afterwards (fail-safe:
            // also when that cannot be read), else it is removed. Whatever is left aside
            // (the app died, a step failed) is settled at the next start
            // (`saved_queries::recover_parked`).
            let parked = match &queries {
                Some(dir) => saved_queries::park_connection_dir(dir, &id)?,
                None => None,
            };
            let deleted = {
                let _identity = lock_identity(&identity);
                store::delete_connection(&st, sec.as_ref(), &id)
            };
            if let Some(p) = parked {
                // Best effort: the delete's own outcome is the one to report.
                let _ = if deleted.is_err() && st.exists(&id).unwrap_or(true) {
                    p.restore()
                } else {
                    p.remove()
                };
            }
            deleted
        })
        .await
    }

    /// Password for connecting with `cfg`: SQLite → always none (the keyring is never
    /// touched); `None` mode → none; `Ask` → the argument or an Auth error (before any
    /// network I/O); `Keyring` → the argument if given, else the stored secret (only for
    /// saved configs, i.e. non-empty id, that it still follows: see
    /// [`Self::bound_secret`]; otherwise Auth "password required", an unsaved config
    /// included: a Test asks for the password exactly when a Connect would, #597).
    ///
    /// Callers holding a frontend-supplied config check `secret_follows` first, to fail
    /// before any I/O; the keyring read checks it again.
    async fn resolve_password(
        &self,
        cfg: &ConnectionConfig,
        password: Option<String>,
    ) -> AppResult<Option<String>> {
        if cfg.kind == DriverKind::Sqlite {
            return Ok(None);
        }
        let required = || AppError::new(ErrorKind::Auth, "password required");
        match cfg.password_mode {
            PasswordMode::None => Ok(None),
            PasswordMode::Ask => password.map(Some).ok_or_else(required),
            PasswordMode::Keyring => {
                if password.is_some() {
                    return Ok(password);
                }
                if cfg.id.is_empty() {
                    return Err(required());
                }
                self.bound_secret(cfg, SecretKind::DbPassword)
                    .await?
                    .ok_or_else(required)
            }
        }
    }

    /// SSH secret for `ssh` (password or passphrase; none for the agent): the argument
    /// if given (whatever the mode), else the stored secret in `Keyring` mode for saved
    /// configs (non-empty id) still having `cfg`'s identity ([`Self::bound_secret`]),
    /// else none.
    async fn resolve_ssh_secret(
        &self,
        cfg: &ConnectionConfig,
        ssh: &SshSettings,
        secret: Option<String>,
    ) -> AppResult<Option<String>> {
        let Some(kind) = ssh.secret_kind() else {
            return Ok(None);
        };
        if secret.is_some() || ssh.secret_mode != PasswordMode::Keyring || cfg.id.is_empty() {
            return Ok(secret);
        }
        Ok(self.bound_secret(cfg, kind).await?.flatten())
    }

    /// The keyring secret `kind` of the saved connection `cfg.id`, read only while it
    /// follows `cfg` (`secret_follows`: same target, and for the DB password TLS settings
    /// that accept no server the stored ones refused); `None` when it does not (edited to
    /// another target, or deleted), and then nothing is read. The check and
    /// the read run in one blocking call right before connecting, under the identity lock
    /// a save or a delete holds: a reconnect checks the identity earlier
    /// ([`Self::unbind_stale_keyring`]), then may wait for the reconnect lock and a tunnel
    /// reopen, and an edit made meanwhile (or half done: a save writes the new secret
    /// before the row) must not send the new target's secret to the old one.
    async fn bound_secret(
        &self,
        cfg: &ConnectionConfig,
        kind: SecretKind,
    ) -> AppResult<Option<Option<String>>> {
        let (store, secrets, cfg) = (self.store.clone(), self.secrets.clone(), cfg.clone());
        let identity = self.identity.clone();
        let read = blocking(move || {
            let _identity = lock_identity(&identity);
            match store.get(&cfg.id) {
                Ok(saved) if secret_follows(&saved, &cfg, kind) => {}
                Ok(_) => return Ok(None),
                Err(e) if e.kind == ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            }
            // A marked entry (#895) is removed first, or the read refused.
            crate::store::read_keyring_secret(&store, secrets.as_ref(), &SecretKey::new(cfg.id, kind)).map(Some)
        })
        .await;
        if matches!(read, Ok(Some(Some(_)))) {
            self.keyring_used();
        }
        read
    }

    /// Opens the SSH tunnel of `cfg` to its DB `host:port`, or `None` without SSH.
    /// Bounded by [`SSH_OPEN_TIMEOUT`].
    async fn open_tunnel(
        &self,
        cfg: &ConnectionConfig,
        ssh_secret: Option<String>,
        accept_fingerprint: Option<String>,
        traffic: Arc<Traffic>,
    ) -> AppResult<Option<Arc<SshTunnel>>> {
        // Nothing reaches the SSH server for a SQL Server, ClickHouse, MongoDB or Redis
        // connection that would be refused.
        check_connectable(cfg, self.flags)?;
        let Some(ssh) = ssh_of(cfg) else {
            return Ok(None);
        };
        check_mongo_tunnel(cfg)?;
        with_ssh_timeout(async {
            let secret = self.resolve_ssh_secret(cfg, ssh, ssh_secret).await?;
            let (config, ssh) = (self.ssh_config.clone(), ssh.clone());
            let target = blocking(move || {
                let config = config.unwrap_or_else(|| Arc::new(user_config()));
                resolve_ssh_target(&ssh, &config, home_dir().as_deref(), secret)
            })
            .await?;
            let policy = HostKeyPolicy {
                known_hosts: self.known_hosts.clone(),
                accept_fingerprint,
            };
            tunnel::open_counted_tunnel(&target, &cfg.host, cfg.port, &policy, traffic).await
        })
        .await
        .map(Some)
        // Everything the SSH side answers is marked as SSH's, whatever its text (#608): the
        // interface asks for the SSH secret on these only, never on a database's refusal.
        .map_err(AppError::from_ssh)
    }

    /// The workspace's live tunnel (`None` without SSH), reopened with `held_secret` or
    /// the keyring when it died. A closed workspace is NotFound.
    async fn live_tunnel(
        &self,
        workspace_id: &str,
        config: &ConnectionConfig,
        slot: &TunnelSlot,
        held_secret: Option<String>,
        traffic: &Arc<Traffic>,
    ) -> AppResult<Option<Arc<SshTunnel>>> {
        if ssh_of(config).is_none() {
            return Ok(None);
        }
        let mut current = slot.lock().await;
        self.revive_tunnel(workspace_id, config, &mut current, held_secret, traffic)
            .await
            .map(Some)
    }

    /// `current` (the locked slot of an SSH workspace) if alive, else a new tunnel
    /// stored in its place (the dead one is closed). `None` = workspace closed.
    async fn revive_tunnel(
        &self,
        workspace_id: &str,
        config: &ConnectionConfig,
        current: &mut Option<Arc<SshTunnel>>,
        held_secret: Option<String>,
        traffic: &Arc<Traffic>,
    ) -> AppResult<Arc<SshTunnel>> {
        match current.as_ref() {
            None => return Err(workspace_not_found(workspace_id)),
            Some(t) if t.is_alive() => return Ok(t.clone()),
            Some(_) => {}
        }
        // The host key was confirmed when the workspace was opened: no new trust here.
        let fresh = self
            .open_tunnel(config, held_secret, None, traffic.clone())
            .await?
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "no SSH settings"))?;
        if let Some(dead) = current.replace(fresh.clone()) {
            dead.close().await;
        }
        Ok(fresh)
    }

    /// Connects with `cfg` (saved or not), returns the server version, disconnects
    /// (and closes the tunnel when `cfg` goes through SSH).
    ///
    /// `cfg` comes from the frontend and may differ from what is stored under
    /// `cfg.id`: keyring secrets (DB password, SSH secret) are only reused when they
    /// follow the edit (`secret_follows`: same server, account and SSH target, and for
    /// the DB password TLS settings that accept no server the stored ones refused), so an edited config
    /// can never send a stored secret elsewhere. Otherwise the DB password must be given
    /// (Auth "password required", before any I/O) and the SSH secret is treated as not
    /// stored.
    pub async fn test_connection(
        &self,
        cfg: &ConnectionConfig,
        password: Option<String>,
        ssh_secret: Option<String>,
        accept_fingerprint: Option<String>,
    ) -> AppResult<String> {
        let mut cfg = cfg.clone();
        // A refused connection reads no stored config and no keyring entry.
        check_connectable(&cfg, self.flags)?;
        if cfg.kind == DriverKind::Sqlite {
            // No password, no keyring, no tunnel, no stored identity to check.
            let session = connect(self.flags, &cfg, None, None, None).await?;
            let version = session.base().server_version();
            let _ = session.base().close().await;
            return Ok(version);
        }
        let db_from_keyring = cfg.password_mode == PasswordMode::Keyring && password.is_none();
        let ssh_from_keyring = ssh_secret.is_none()
            && cfg.ssh.as_ref().is_some_and(|s| {
                s.secret_kind().is_some() && s.secret_mode == PasswordMode::Keyring
            });
        if (db_from_keyring || ssh_from_keyring) && !cfg.id.is_empty() {
            let store = self.store.clone();
            let id = cfg.id.clone();
            match blocking(move || store.get(&id)).await {
                Ok(stored) => {
                    let follows = |kind| secret_follows(&stored, &cfg, kind);
                    if db_from_keyring && !follows(SecretKind::DbPassword) {
                        return Err(AppError::new(ErrorKind::Auth, "password required"));
                    }
                    // Another target: no stored secret may be read for it.
                    if ssh_from_keyring && !follows(SecretKind::SshPassword) {
                        cfg.id.clear();
                    }
                }
                // Not saved: there is no stored identity to bind a secret to.
                Err(e) if e.kind == ErrorKind::NotFound => cfg.id.clear(),
                Err(e) => return Err(e),
            }
        }
        let cfg = &cfg;
        let password = self.resolve_password(cfg, password).await?;
        // Not counted: nothing shows a test connection's traffic.
        let tunnel = self
            .open_tunnel(cfg, ssh_secret, accept_fingerprint, Arc::default())
            .await?;
        let result = match connect(self.flags, cfg, password, tunnel.as_ref(), None).await {
            Ok(session) => {
                let version = session.base().server_version();
                let _ = session.base().close().await;
                Ok(version)
            }
            Err(e) => Err(e),
        };
        if let Some(t) = tunnel {
            t.close().await;
        }
        result
    }

    /// [`Self::open_workspace_for`] the first window ([`crate::windows::MAIN`]): the form
    /// of the tests and of any caller that has no window. The `workspace_open` command
    /// always names its window.
    pub async fn open_workspace(
        &self,
        connection_id: &str,
        password: Option<String>,
        ssh_secret: Option<String>,
        accept_fingerprint: Option<String>,
    ) -> AppResult<WorkspaceInfo> {
        self.open_workspace_for(
            crate::windows::MAIN,
            connection_id,
            password,
            ssh_secret,
            accept_fingerprint,
        )
        .await
    }

    /// Opens a workspace on the saved connection for the window `owner` (its label): SSH
    /// tunnel first when configured (`accept_fingerprint` trusts an unknown host key the
    /// user confirmed), then the browse connection through it.
    ///
    /// A connection is open in one window at a time: while another window holds it (a
    /// workspace open there, or being opened), this is refused with `OpenInOtherWindow`
    /// ([`OPEN_IN_OTHER_WINDOW`]) before the store, any secret, the tunnel or the
    /// connection is touched. The same window may open it again, as before. The connection
    /// is held from that check on, so two windows opening it at once cannot both get it.
    /// When `owner` goes away meanwhile ([`Self::close_owned_by`]), what was opened is
    /// closed and the call ends with `Cancelled` ([`WINDOW_CLOSED`]).
    pub async fn open_workspace_for(
        &self,
        owner: &str,
        connection_id: &str,
        password: Option<String>,
        ssh_secret: Option<String>,
        accept_fingerprint: Option<String>,
    ) -> AppResult<WorkspaceInfo> {
        let opening = self.claim_connection(connection_id, owner)?;
        self.open_claimed(
            opening,
            connection_id,
            password,
            ssh_secret,
            accept_fingerprint,
        )
        .await
    }

    /// The rest of [`Self::open_workspace_for`], once the connection is held (`opening`).
    async fn open_claimed(
        &self,
        opening: Opening<'_>,
        connection_id: &str,
        password: Option<String>,
        ssh_secret: Option<String>,
        accept_fingerprint: Option<String>,
    ) -> AppResult<WorkspaceInfo> {
        let store = self.store.clone();
        let id = connection_id.to_string();
        let (config, rebuilt) = blocking(move || Ok((store.get(&id)?, store.is_rebuilt(&id)?))).await?;
        // A refused connection reads no keyring entry.
        check_connectable(&config, self.flags)?;
        // Rebuilt by the start-up repair (#483): checked in its form and saved before it connects.
        if rebuilt {
            return Err(AppError::new(ErrorKind::Invalid, store::REBUILT_CHECK));
        }
        let held_password = match config.password_mode {
            PasswordMode::None => None,
            _ if config.kind == DriverKind::Sqlite => None,
            _ => password.clone().map(HeldSecret),
        };
        let held_ssh_secret = ssh_of(&config)
            .and_then(SshSettings::secret_kind)
            .and(ssh_secret.clone())
            .map(HeldSecret);
        let resolved = self.resolve_password(&config, password).await?;
        // A cancel (#608) drops the step in flight: the tunnel's open (as its timeout does),
        // then the driver's connect, whose socket and relay go with it.
        let cancelled = opening.cancelled();
        tokio::pin!(cancelled);
        let stopped = || AppError::new(ErrorKind::Cancelled, OPEN_CANCELLED);
        let traffic = Arc::new(Traffic::default());
        let tunnel = tokio::select! {
            biased;
            () = &mut cancelled => return Err(stopped()),
            t = self.open_tunnel(&config, ssh_secret, accept_fingerprint, traffic.clone()) => t?,
        };
        let measured = counted(&config);
        let connecting = connect(
            self.flags,
            &config,
            resolved,
            tunnel.as_ref(),
            Some(&traffic),
        );
        let browse = tokio::select! {
            biased;
            () = &mut cancelled => Err(stopped()),
            c = connecting => c,
        };
        let browse = match browse {
            Ok(browse) => browse,
            Err(e) => {
                if let Some(t) = tunnel {
                    t.close().await;
                }
                return Err(e);
            }
        };
        let database = opened_database(&config, &browse).await;
        let info = WorkspaceInfo {
            workspace_id: uuid::Uuid::new_v4().to_string(),
            connection_id: config.id.clone(),
            dialect: browse.sql().ok().map(|s| s.dialect()),
            capabilities: workspace_capabilities(&config),
            server_version: browse.base().server_version(),
            database,
            security: SessionSecurity::of(&browse, tunnel.is_some()),
            target: store::target_id(&config),
        };
        let tls = info.security.tls;
        let unclaimed = opening.settle(
            &info.workspace_id,
            Workspace {
                config,
                held_password,
                held_ssh_secret,
                browse_tunnel: tunnel.clone(),
                browse_lost: false,
                tunnel: Arc::new(tokio::sync::Mutex::new(tunnel)),
                browse,
                sql_sessions: Vec::new(),
                table_info: HashMap::new(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Counts::default(),
                pages: Counts::default(),
                database: None,
                opened_database: info.database.clone(),
                traffic,
                measured,
                rate: RateWindow::default(),
                tls,
            },
        );
        if let Some((ws, e)) = unclaimed {
            // Its window went away, or the open was cancelled, while it connected: nobody
            // would ever close it.
            let _ = self.close_taken(&info.workspace_id, ws, Vec::new()).await;
            return Err(e);
        }
        Ok(info)
    }

    /// Closes the workspace: cancels its transfers first (waiting for them, at most
    /// [`CANCEL_TIMEOUT`], while their connections and the tunnel still work), then its
    /// SQL sessions (cancelling running batches) and its browse connection all at once,
    /// each within its cancel and close bounds (so up to 10 s whatever their number, see
    /// [`CLOSE_TIMEOUT`]), then its SSH tunnel. Every close is attempted; the first error
    /// is returned.
    pub async fn close_workspace(&self, workspace_id: &str) -> AppResult<()> {
        let (ws, sessions) = self
            .state()
            .take_workspace(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        self.close_taken(workspace_id, ws, sessions).await
    }

    /// Closes a workspace already taken out of the map ([`State::take_workspace`]) with its
    /// SQL sessions, as [`Self::close_workspace`] describes.
    async fn close_taken(
        &self,
        workspace_id: &str,
        ws: Workspace,
        sessions: Vec<Arc<SqlSession>>,
    ) -> AppResult<()> {
        // Removed from the map first: no new job connection can open meanwhile.
        self.transfers.cancel_workspace(workspace_id).await;
        self.catalogs.forget(workspace_id);
        // Concurrently: N stuck connections cost one cancel bound and one close bound.
        let mut closing = JoinSet::new();
        for s in sessions {
            closing.spawn(async move { shutdown_sql(&s).await });
        }
        let browse = ws.browse.clone();
        closing.spawn(async move {
            // A hung browse query (page, count) would otherwise hold the close (MySQL's
            // close waits for the connection lock). Best-effort and bounded.
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, browse.base().canceller().cancel()).await;
            close_bounded(browse).await
        });
        let mut first_err = None;
        while let Some(done) = closing.join_next().await {
            let closed = done.unwrap_or_else(|e| Err(e.into()));
            if let Err(e) = closed {
                first_err.get_or_insert(e);
            }
        }
        if let Some(t) = ws.tunnel.lock().await.take() {
            t.close().await;
        }
        first_err.map_or(Ok(()), Err)
    }

    /// Reconnect (#123): drops every connection of the workspace and opens new ones with
    /// the parameters it was opened with, under the same workspace id. Its transfer jobs are
    /// cancelled first (as on a close); then its SQL sessions are closed, running batches
    /// cancelled first (a query tab opens a new session at its next run), and the browse
    /// query in flight is cancelled, all at once within their bounds as in
    /// [`Self::close_workspace`]; then the SSH tunnel is closed. The browse
    /// connection is then rebuilt as after a lost connection ([`Self::browse_any`]): a new
    /// tunnel (the host key confirmed at opening must still match), the held secrets or the
    /// keyring (only while the saved connection keeps the workspace's identity), the
    /// switched-to database. The opened config stays, and with it the workspace's safe mode
    /// (a loosening saved since still waits for the next open). Table metadata and
    /// completion catalogs are dropped.
    ///
    /// Refused with `Invalid` ([`RECONNECT_DURING_COMMIT`]) while a grid commit runs, and
    /// ([`RECONNECT_RUNNING`]) while another reconnect of the workspace runs, and
    /// ([`SWITCH_RUNNING`]) while it switches database, before anything is closed. Until it
    /// returns, grid commits and new SQL sessions of the workspace are refused
    /// ([`RECONNECT_RUNNING`]): one could otherwise go through the old tunnel and be
    /// cut mid-transaction. On failure the workspace stays open with a lost browse connection
    /// (the next call retries), as after a lost connection.
    pub async fn reconnect_workspace(&self, workspace_id: &str) -> AppResult<WorkspaceInfo> {
        let (sessions, browse, slot) = {
            let mut guard = self.state();
            let st = &mut *guard;
            let ws = st
                .workspaces
                .get_mut(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            if ws.applying.is_some() {
                return Err(AppError::new(ErrorKind::Invalid, RECONNECT_DURING_COMMIT));
            }
            if ws.reconnecting {
                return Err(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING));
            }
            if ws.switching {
                return Err(AppError::new(ErrorKind::Invalid, SWITCH_RUNNING));
            }
            ws.reconnecting = true;
            ws.browse_lost = true;
            ws.table_info.clear();
            ws.table_info_gen += 1;
            let ids = std::mem::take(&mut ws.sql_sessions);
            let (browse, slot) = (ws.browse.clone(), ws.tunnel.clone());
            let sessions: Vec<_> = ids.iter().filter_map(|id| st.sessions.remove(id)).collect();
            (sessions, browse, slot)
        };
        let _end = EndReconnect {
            mgr: self,
            workspace_id,
        };
        self.catalogs.invalidate(workspace_id);
        // Their connections go through the tunnel closed below.
        self.transfers.cancel_workspace(workspace_id).await;
        // Concurrently, as in `close_workspace`: N stuck sessions cost one cancel bound and
        // one close bound. The old browse connection is only cancelled here: `browse_any`
        // closes it once the new one is in place.
        let mut closing = JoinSet::new();
        for s in sessions {
            closing.spawn(async move {
                let _ = shutdown_sql(&s).await;
            });
        }
        closing.spawn(async move {
            let _ = tokio::time::timeout(CANCEL_TIMEOUT, browse.base().canceller().cancel()).await;
        });
        while closing.join_next().await.is_some() {}
        {
            // Left in its slot, dead: `browse_any` replaces it (`revive_tunnel`).
            let current = slot.lock().await;
            if let Some(t) = current.as_ref() {
                t.close().await;
            }
        }
        let browse = self.browse_any(workspace_id).await?;
        let (config, switched, security) = {
            let st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            (
                ws.config.clone(),
                ws.database.clone(),
                SessionSecurity {
                    tls: ws.tls,
                    ssh_tunnel: ws.browse_tunnel.is_some(),
                },
            )
        };
        let database = match switched {
            Some(db) => Some(db),
            None => {
                let opened = opened_database(&config, &browse).await;
                // What the frontend shows from now on: the tabs it opens name it (#725).
                if let Some(ws) = self.state().workspaces.get_mut(workspace_id) {
                    ws.opened_database = opened.clone();
                }
                opened
            }
        };
        Ok(WorkspaceInfo {
            workspace_id: workspace_id.to_string(),
            connection_id: config.id.clone(),
            dialect: browse.sql().ok().map(|s| s.dialect()),
            capabilities: workspace_capabilities(&config),
            server_version: browse.base().server_version(),
            security,
            database,
            target: store::target_id(&config),
        })
    }

    /// The workspace's current SSH tunnel (tests: simulate a dropped SSH connection).
    #[doc(hidden)]
    pub async fn workspace_tunnel(&self, workspace_id: &str) -> Option<Arc<SshTunnel>> {
        let slot = self.state().workspaces.get(workspace_id)?.tunnel.clone();
        slot.lock().await.clone()
    }

    /// Bytes per second moved by the workspace's network connections over the last
    /// [`crate::traffic::RATE_WINDOW`] (byte counts only, never content). `None` when its
    /// traffic is not counted (SQLite, MongoDB, a Unix-socket host) or no rate is known
    /// yet: the first call only takes a reference, and so does a call after a long pause.
    pub fn workspace_throughput(&self, workspace_id: &str) -> AppResult<Option<Throughput>> {
        self.workspace_throughput_at(workspace_id, std::time::Instant::now())
    }

    /// [`Self::workspace_throughput`] with the clock given by the caller (tests drive the
    /// window with synthetic instants instead of sleeping).
    #[doc(hidden)]
    pub fn workspace_throughput_at(
        &self,
        workspace_id: &str,
        now: std::time::Instant,
    ) -> AppResult<Option<Throughput>> {
        let mut st = self.state();
        let ws = st
            .workspaces
            .get_mut(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        if !ws.measured {
            return Ok(None);
        }
        let totals = ws.traffic.totals();
        Ok(ws.rate.sample(now, totals))
    }

    /// Bytes counted so far for the workspace (tests assert on counts, not on time).
    #[doc(hidden)]
    pub fn workspace_traffic_totals(&self, workspace_id: &str) -> AppResult<Totals> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(ws.traffic.totals())
    }

    /// The database the workspace is on, by name: the one it switched to, else its
    /// connection's own (`None` when the connection names none, e.g. SQLite). Unlike
    /// [`Self::workspace_database`], switching back to the connection's own database gives
    /// the same answer as never switching.
    pub fn workspace_database_name(&self, workspace_id: &str) -> AppResult<Option<String>> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(ws.database.clone().or_else(|| {
            ws.config
                .database
                .clone()
                .filter(|db| !db.trim().is_empty())
        }))
    }

    /// The workspace's switched-to database (`None`: the connection's own).
    pub fn workspace_database(&self, workspace_id: &str) -> AppResult<Option<String>> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(ws.database.clone())
    }

    /// What reconnecting a workspace needs, copied out of the state lock.
    fn reconnect_material(&self, workspace_id: &str) -> AppResult<Reconnect> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(Reconnect {
            config: ws.config.clone(),
            password: ws.held_password.as_ref().map(|p| p.0.clone()),
            ssh_secret: ws.held_ssh_secret.as_ref().map(|p| p.0.clone()),
            slot: ws.tunnel.clone(),
            database: ws.database.clone(),
            traffic: ws.traffic.clone(),
            tls: ws.tls,
        })
    }

    /// Guards the keyring on reconnect paths. A workspace keeps the config it was
    /// opened with, but the keyring follows the saved connection: once that was edited
    /// to another target (`secret_follows`) or deleted, the stored secrets belong to
    /// another target and must never be read for this one. Then only the secrets held
    /// by the workspace are used: no DB password held in Keyring mode is Auth "password
    /// required", and the SSH secret is treated as not stored (Auth "ssh password
    /// required" / "ssh passphrase required" when the tunnel needs it). This early check
    /// fails before any I/O; each keyring read checks again ([`Self::bound_secret`]).
    async fn unbind_stale_keyring(&self, r: &mut Reconnect) -> AppResult<()> {
        let cfg = &r.config;
        if cfg.kind == DriverKind::Sqlite || cfg.id.is_empty() {
            return Ok(());
        }
        let db_from_keyring = cfg.password_mode == PasswordMode::Keyring && r.password.is_none();
        let ssh_from_keyring = r.ssh_secret.is_none()
            && ssh_of(cfg).is_some_and(|s| {
                s.secret_kind().is_some() && s.secret_mode == PasswordMode::Keyring
            });
        if !db_from_keyring && !ssh_from_keyring {
            return Ok(());
        }
        let store = self.store.clone();
        let id = cfg.id.clone();
        let follows = match blocking(move || store.get(&id)).await {
            Ok(stored) => [SecretKind::DbPassword, SecretKind::SshPassword]
                .map(|kind| secret_follows(&stored, cfg, kind)),
            Err(e) if e.kind == ErrorKind::NotFound => [false, false],
            Err(e) => return Err(e),
        };
        if (!db_from_keyring || follows[0]) && (!ssh_from_keyring || follows[1]) {
            return Ok(());
        }
        if db_from_keyring && !follows[0] {
            return Err(AppError::new(ErrorKind::Auth, "password required"));
        }
        // No id: resolve_password / resolve_ssh_secret never read the keyring.
        r.config.id.clear();
        Ok(())
    }

    /// The browse connection, unless it is lost or the tunnel it went through has died.
    fn usable_browse(&self, workspace_id: &str) -> AppResult<Option<AnySession>> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        let usable = !ws.browse_lost
            && !ws.browse.base().is_lost()
            && ws.browse_tunnel.as_ref().is_none_or(|t| t.is_alive());
        Ok(usable.then(|| ws.browse.clone()))
    }

    /// Records that a call on `session` saw its connection gone, if it is still the
    /// workspace's browse connection (a rebuilt one is left alone).
    fn mark_browse_lost(&self, workspace_id: &str, session: &dyn SessionBase) {
        if let Some(ws) = self.state().workspaces.get_mut(workspace_id)
            && std::ptr::addr_eq(ws.browse.base(), session)
        {
            ws.browse_lost = true;
        }
    }

    /// The workspace's shared browse connection as a SQL session (pages, metadata, edits):
    /// [`Self::browse_any`], `Invalid` when the connection has no SQL.
    pub async fn browse(&self, workspace_id: &str) -> AppResult<Arc<dyn Session>> {
        Ok(self.browse_any(workspace_id).await?.sql()?.clone())
    }

    /// The workspace's shared browse connection (schemas, objects, pages, counts).
    ///
    /// Once it is lost (the session reports it, a call saw `ConnectionLost`, or the SSH
    /// tunnel it went through died), the browse connection is rebuilt (tunnel reopened
    /// if no SQL session did it yet; held secrets or keyring) and swapped into the
    /// workspace, so browsing recovers without reopening the workspace. Concurrent
    /// callers share one rebuild per loss (the workspace's reconnect lock). Keyring
    /// secrets are only read while the saved connection still has the workspace's
    /// identity ([`Self::unbind_stale_keyring`]).
    pub async fn browse_any(&self, workspace_id: &str) -> AppResult<AnySession> {
        if let Some(browse) = self.usable_browse(workspace_id)? {
            return Ok(browse);
        }
        let mut r = self.reconnect_material(workspace_id)?;
        self.unbind_stale_keyring(&mut r).await?;
        let mut current = r.slot.lock().await;
        // Another caller may have rebuilt it while we waited for the lock.
        if let Some(browse) = self.usable_browse(workspace_id)? {
            return Ok(browse);
        }
        // The switched-to database, read under the slot lock: `switch_database` holds it
        // too, so a switch that ran while we waited is seen, and none can run until the
        // swap below.
        let database = self.workspace_database(workspace_id)?;
        // A Reconnect (#123) renegotiates and reports the new state; any other rebuild is
        // silent: pinned, and refused when weaker (#641). Read under the slot lock, which a
        // Reconnect's own rebuild holds too.
        let (recorded, reported) = {
            let st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            (ws.tls, ws.reconnecting)
        };
        let mut cfg = r.config.clone();
        if let Some(db) = &database {
            cfg.database = Some(db.clone());
        }
        if !reported {
            cfg.ssl.mode = cfg.ssl.mode.pinned(recorded);
        }
        let tunnel = match ssh_of(&r.config) {
            Some(_) => Some(
                self.revive_tunnel(
                    workspace_id,
                    &r.config,
                    &mut current,
                    r.ssh_secret,
                    &r.traffic,
                )
                .await?,
            ),
            None => None,
        };
        let password = self.resolve_password(&r.config, r.password).await?;
        let fresh = connect(
            self.flags,
            &cfg,
            password,
            tunnel.as_ref(),
            Some(&r.traffic),
        )
        .await?;
        let fresh = if reported {
            fresh
        } else {
            admit_later(fresh, recorded).await?
        };
        let old = {
            let mut st = self.state();
            st.workspaces.get_mut(workspace_id).map(|ws| {
                if reported {
                    ws.tls = fresh.base().tls_state();
                }
                ws.browse_tunnel = tunnel;
                ws.browse_lost = false;
                if ws.database != database {
                    // Not expected under the slot lock; if the effective database ever
                    // changes here, the metadata of the previous one must go.
                    ws.database = database;
                    ws.database_epoch += 1;
                    ws.table_info.clear();
                    ws.table_info_gen += 1;
                }
                std::mem::replace(&mut ws.browse, fresh.clone())
            })
        };
        drop(current);
        settle_browse_swap(workspace_id, old, fresh).await
    }

    /// The workspace's [`Workspace::database_epoch`]: what a read on the browse connection
    /// keeps from its start ([`Self::on_browse_any_at`]).
    fn database_epoch(&self, workspace_id: &str) -> AppResult<u64> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(ws.database_epoch)
    }

    /// [`Self::database_epoch`] for a table tab's read that builds or previews a write: in
    /// the same state-lock step, `Invalid` ([`TAB_ON_OTHER_DATABASE`]) when `database` (the
    /// one the tab was opened on) is not the workspace's (#725). The epoch then keeps the
    /// read on that database ([`Self::browse_any_at`]).
    fn epoch_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
    ) -> AppResult<u64> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        ws.check_tab_place(tab)?;
        Ok(ws.database_epoch)
    }

    /// `Cancelled` ([`DATABASE_CHANGED_DURING_READ`]) once the workspace's browse
    /// connection moved to another database since `epoch`. A closed workspace passes: its
    /// reads end as they did before.
    fn still_on_epoch(&self, workspace_id: &str, epoch: u64) -> AppResult<()> {
        let moved = self
            .state()
            .workspaces
            .get(workspace_id)
            .is_some_and(|ws| ws.database_epoch != epoch);
        if moved {
            return Err(AppError::new(
                ErrorKind::Cancelled,
                DATABASE_CHANGED_DURING_READ,
            ));
        }
        Ok(())
    }

    /// [`Self::browse_any`], unless the workspace moved to another database since `epoch`.
    async fn browse_any_at(&self, workspace_id: &str, epoch: u64) -> AppResult<AnySession> {
        let browse = self.browse_any(workspace_id).await?;
        // The epoch only grows and was read before `browse_any`: unchanged now, it was
        // unchanged when `browse` was the workspace's connection.
        self.still_on_epoch(workspace_id, epoch)?;
        Ok(browse)
    }

    /// Runs a read on the browse connection. When it fails because the connection is
    /// gone, the connection is rebuilt ([`Self::browse_any`]) and the read retried once.
    /// Reads only: a write whose outcome is unknown must never be replayed. The read is
    /// answered only from the database it started on ([`Self::on_browse_any_at`]).
    pub async fn on_browse_any<T, F, Fut>(&self, workspace_id: &str, read: F) -> AppResult<T>
    where
        F: Fn(AnySession) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let epoch = self.database_epoch(workspace_id)?;
        self.on_browse_any_at(workspace_id, epoch, read).await
    }

    /// [`Self::on_browse_any`] for a read that started at `epoch` (read with
    /// [`Self::database_epoch`] before anything it uses, such as cached table metadata):
    /// once the workspace switched database since, the read is not started, not retried
    /// on the new connection, and its answer is dropped: `Cancelled`
    /// ([`DATABASE_CHANGED_DURING_READ`]) (#542).
    async fn on_browse_any_at<T, F, Fut>(
        &self,
        workspace_id: &str,
        epoch: u64,
        read: F,
    ) -> AppResult<T>
    where
        F: Fn(AnySession) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let browse = self.browse_any_at(workspace_id, epoch).await?;
        let out = match read(browse.clone()).await {
            Err(e) if e.kind == ErrorKind::ConnectionLost => {
                self.mark_browse_lost(workspace_id, browse.base());
                read(self.browse_any_at(workspace_id, epoch).await?).await
            }
            other => other,
        };
        self.still_on_epoch(workspace_id, epoch)?;
        out
    }

    /// [`Self::on_browse_any`] for a read that needs SQL (`Invalid` without it).
    pub async fn on_browse<T, F, Fut>(&self, workspace_id: &str, read: F) -> AppResult<T>
    where
        F: Fn(Arc<dyn Session>) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let epoch = self.database_epoch(workspace_id)?;
        self.on_browse_at(workspace_id, epoch, read).await
    }

    /// [`Self::on_browse_any_at`] for a read that needs SQL (`Invalid` without it).
    async fn on_browse_at<T, F, Fut>(&self, workspace_id: &str, epoch: u64, read: F) -> AppResult<T>
    where
        F: Fn(Arc<dyn Session>) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let read = &read;
        self.on_browse_any_at(workspace_id, epoch, |b| {
            let sql = b.sql().cloned();
            async move { read(sql?).await }
        })
        .await
    }

    /// [`Self::on_browse_any`] for a read that needs a key-value session (`Invalid`
    /// without it): the key browser of a Redis workspace.
    pub async fn on_key_value<T, F, Fut>(&self, workspace_id: &str, read: F) -> AppResult<T>
    where
        F: Fn(Arc<dyn KeyValueSession>) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let read = &read;
        self.on_browse_any(workspace_id, |b| {
            let kv = b.key_value().cloned();
            async move { read(kv?).await }
        })
        .await
    }

    /// The logical databases of a key-value workspace and their key counts.
    pub async fn keyspace_list(&self, workspace_id: &str) -> AppResult<Vec<DbKeyspace>> {
        self.on_key_value(workspace_id, |kv| async move { kv.keyspace().await })
            .await
    }

    /// One bounded `SCAN` step of `schema` (`db<n>`); see `driver::redis::keys`.
    pub async fn keys_scan(
        &self,
        workspace_id: &str,
        schema: &str,
        scan: &KeyScan,
    ) -> AppResult<KeyScanPage> {
        let db = redis_key::schema_db(schema)?;
        self.on_key_value(workspace_id, |kv| async move { kv.scan_keys(db, scan).await })
            .await
    }

    /// The header of a key (`object`: schema `db<n>`, name the escaped key).
    pub async fn key_info(&self, workspace_id: &str, object: &ObjectRef) -> AppResult<KeyInfo> {
        let (db, key) = key_of(object)?;
        let key = &key;
        self.on_key_value(workspace_id, |kv| async move { kv.key_info(db, key).await })
            .await
    }

    /// Deletes one key (`UNLINK`), `true` when it existed.
    ///
    /// Refused with `Invalid` on a workspace that is not key-value, before anything else.
    /// Safe mode, before anything is sent: the delete is a write; unless `confirmed`, a
    /// workspace whose effective mode wants writes confirmed is refused with
    /// `ConfirmationRequired` `"0"`. Runs once on the browse connection, never replayed: a
    /// cancel, a timeout or a lost connection is [`KEY_DELETE_UNKNOWN`] (`ConnectionLost`),
    /// in the reply and in the history. One history
    /// entry, `UNLINK <key quoted like redis-cli>`, with the error if any.
    pub async fn key_delete(
        &self,
        workspace_id: &str,
        object: &ObjectRef,
        confirmed: bool,
    ) -> AppResult<bool> {
        let (kind, conn_id) = {
            let st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            (ws.config.kind, ws.config.id.clone())
        };
        if !driver::capabilities(kind).key_value {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "deleting a key is not supported by this connection",
            ));
        }
        let (db, key) = key_of(object)?;
        if !confirmed {
            let mode = self.workspace_safe_mode(workspace_id).await?;
            if !safety::needs_confirmation(mode, &[safety::StatementClass::Write]).is_empty() {
                return Err(AppError::new(ErrorKind::ConfirmationRequired, "0"));
            }
        }
        let browse = self.browse_any(workspace_id).await?;
        let started = std::time::Instant::now();
        let result = match browse.key_value() {
            Ok(kv) => kv.delete_key(db, &key).await,
            Err(e) => Err(e),
        };
        let elapsed_ms = started.elapsed().as_millis() as u64;
        // A cancel, a lost connection, or any failure that stopped the session (the 60 s
        // bound closes it) may come after the server ran the command: unknown outcome.
        let result = result.map_err(|e| {
            let stopped = browse.base().is_lost();
            if !(stopped || matches!(e.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost)) {
                return e;
            }
            self.mark_browse_lost(workspace_id, browse.base());
            AppError::new(ErrorKind::ConnectionLost, KEY_DELETE_UNKNOWN)
        });
        self.flush_history(vec![NewHistoryEntry {
            connection_id: conn_id,
            sql: format!("UNLINK {}", redis_key::quote_arg(&key)),
            executed_at: history::now_ms(),
            elapsed_ms: Some(elapsed_ms),
            rows: result.as_ref().ok().map(|removed| u64::from(*removed)),
            error: result.as_ref().err().map(|e| e.message.clone()),
        }]);
        result
    }

    /// The metadata of a table or view, read once through the browse connection and
    /// cached until [`Self::invalidate_table_info`] or the workspace closes. A read that
    /// was in flight when an invalidation happened is returned but not cached (it may
    /// predate the change that caused the invalidation).
    pub async fn table_info(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
    ) -> AppResult<Arc<TableInfo>> {
        let key = (obj.schema.clone(), obj.name.clone());
        let generation = {
            let st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            if let Some(hit) = ws.table_info.get(&key) {
                return Ok(hit.clone());
            }
            ws.table_info_gen
        };
        let info = Arc::new(
            self.on_browse(workspace_id, |b| async move { b.table_info(obj).await })
                .await?,
        );
        if let Some(ws) = self.state().workspaces.get_mut(workspace_id)
            && ws.table_info_gen == generation
        {
            ws.table_info.insert(key, info.clone());
        }
        Ok(info)
    }

    /// `Invalid` ("not supported by this connection") for a workspace whose engine edits no
    /// rows in the grid (`Capabilities::grid_editing` false: ClickHouse, MongoDB, Redis):
    /// the grid's write paths (`changes_apply`, `changes_preview`, `cell_value`) stop here,
    /// before any statement and before the commit slot.
    fn refuse_without_grid_editing(&self, workspace_id: &str) -> AppResult<()> {
        let kind = self
            .state()
            .workspaces
            .get(workspace_id)
            .map(|ws| ws.config.kind)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        if driver::capabilities(kind).grid_editing {
            return Ok(());
        }
        Err(AppError::new(
            ErrorKind::Invalid,
            "not supported by this connection",
        ))
    }

    /// Forgets the cached metadata of `obj` (no-op when absent or the workspace is closed).
    pub fn invalidate_table_info(&self, workspace_id: &str, obj: &ObjectRef) {
        if let Some(ws) = self.state().workspaces.get_mut(workspace_id) {
            ws.table_info_gen += 1;
            ws.table_info
                .remove(&(obj.schema.clone(), obj.name.clone()));
        }
    }

    /// The statements of `changes`, built from the cached metadata, with the browse
    /// connection. `Invalid` "change <index>: …" (0-based) for the first one refused, and
    /// ([`TAB_ON_OTHER_DATABASE`]) when `database`, the one the tab was opened on, is not
    /// the workspace's.
    async fn build_changes(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        changes: &[RowChange],
    ) -> AppResult<(Arc<dyn Session>, Arc<TableInfo>, Vec<Statement>)> {
        // The metadata and the connection of one database (#542), the tab's (#725).
        let epoch = self.epoch_on(workspace_id, tab)?;
        let info = self.table_info(workspace_id, obj).await?;
        let browse = self
            .browse_any_at(workspace_id, epoch)
            .await?
            .sql()?
            .clone();
        let d = browse.dialect();
        let stmts = changes
            .iter()
            .enumerate()
            .map(|(i, c)| {
                build_change(d, &info, c)
                    .map_err(|e| AppError::new(e.kind, format!("change {i}: {}", e.message)))
            })
            .collect::<AppResult<Vec<_>>>()?;
        Ok((browse, info, stmts))
    }

    /// Tests: [`Self::changes_preview_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn changes_preview(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        changes: &[RowChange],
    ) -> AppResult<Vec<String>> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.changes_preview_on(workspace_id, &tab, obj, changes)
            .await
    }

    /// The SQL of each change with its values as literals, for display only. `database`:
    /// the one the table tab was opened on; `Invalid` ([`TAB_ON_OTHER_DATABASE`]) when the
    /// workspace is on another one (see [`Self::changes_apply_on`]).
    pub async fn changes_preview_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        changes: &[RowChange],
    ) -> AppResult<Vec<String>> {
        self.refuse_without_grid_editing(workspace_id)?;
        let (browse, _, stmts) = self
            .build_changes(workspace_id, tab, obj, changes)
            .await?;
        let d = browse.dialect();
        // MySQL / MariaDB under a known NO_BACKSLASH_ESCAPES: `\` is shown single (#44).
        let escapes = d != Dialect::MySql || browse.backslash_escapes().await;
        Ok(stmts
            .iter()
            .map(|s| render_preview(d, s, escapes))
            .collect())
    }

    /// Tests: [`Self::changes_apply_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn changes_apply(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        changes: &[RowChange],
        confirmed: bool,
    ) -> AppResult<ApplyOutcome> {
        let tab = self.tab_place_for_tests(workspace_id);
        // The identity of the metadata the statements are built from: a tab that read the
        // table through the cache, as tabs do.
        self.apply_changes(workspace_id, &tab, obj, changes, confirmed, TabTable::OfMetadata)
            .await
    }

    /// Tests: [`Self::changes_apply`] without the table check of #791, to see what the
    /// database answers to statements built from stale metadata.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn changes_apply_unchecked(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        changes: &[RowChange],
        confirmed: bool,
    ) -> AppResult<ApplyOutcome> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.apply_changes(workspace_id, &tab, obj, changes, confirmed, TabTable::Unchecked)
            .await
    }

    /// Tests: [`Self::changes_apply_on`] on the workspace's current database and target,
    /// with the table identity given (#791).
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn changes_apply_with_identity(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        changes: &[RowChange],
        confirmed: bool,
        identity: Option<&str>,
    ) -> AppResult<ApplyOutcome> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.changes_apply_on(workspace_id, &tab, obj, changes, confirmed, identity)
            .await
    }

    /// The database and target a table tab opened now would name (`WorkspaceInfo.database`
    /// and `.target`), for the test wrappers of the `*_on` commits.
    #[cfg(any(test, feature = "test-hooks"))]
    fn tab_place_for_tests(&self, workspace_id: &str) -> TabPlace {
        self.state()
            .workspaces
            .get(workspace_id)
            .map_or_else(TabPlace::default, |ws| TabPlace {
                database: ws.current_database().map(str::to_string),
                target: Some(store::target_id(&ws.config)),
            })
    }

    /// Applies `changes` in one transaction on the browse connection (the only write path
    /// of the grid): all or nothing, each UPDATE / DELETE touching exactly one row, lock
    /// waits bounded (`dml::apply_lock_timeout_secs`). A failure that hints at a schema
    /// change drops the table's cached metadata. [`Self::changes_cancel`] interrupts it:
    /// everything is rolled back and the result is `Cancelled`. A lost connection is
    /// returned as `ConnectionLost`, an interrupted COMMIT as `Connection` (outcome
    /// unknown either way) and the browse connection is rebuilt by the next call. A write
    /// is never retried once a change may have reached the server; a connection found lost
    /// before any change was sent (a server that closed it while it was idle: MySQL /
    /// MariaDB only learn it then) is rebuilt and the same statements run once more on the
    /// new one, under the confirmation already given, the commit slot still held, unless
    /// the commit was cancelled meanwhile. If that is not possible either, the outcome says
    /// nothing was written (`dml::NOTHING_SENT`). An UPDATE / DELETE that touched no row
    /// although its row is there was skipped by the database (`dml::SKIPPED_ROW`).
    ///
    /// Safe mode: every change is a write. Unless `confirmed`, a non-empty commit the
    /// workspace's effective mode wants confirmed is refused with `ConfirmationRequired`
    /// (message: the change indices, `"0,1"`) before anything else: nothing is built or
    /// run. One commit per workspace at a time: a second one is refused with `Invalid`
    /// ([`COMMIT_ALREADY_RUNNING`]) and leaves the running one (and its cancel) alone; so is
    /// one while the workspace reconnects ([`RECONNECT_RUNNING`]) or switches database
    /// ([`SWITCH_RUNNING`]).
    ///
    /// `database` is the one the table tab was opened on (`WorkspaceInfo.database` then):
    /// where the connection switches database, a commit that names another database than
    /// the workspace's is refused with `Invalid` ([`TAB_ON_OTHER_DATABASE`]), before the
    /// safe mode question and again in the step that takes the commit slot, so nothing is
    /// built or run for the same-named table of the database switched to (#725). `None`
    /// names no database and is refused once the workspace knows its own.
    ///
    /// `target` is the `WorkspaceInfo.target` the tab was opened on: a commit whose target is
    /// not the workspace's (the saved connection was edited to reach another server and the
    /// workspace connected again) is refused with `Invalid` ([`TAB_ON_OTHER_TARGET`]) at the
    /// same two points, on every engine (#768). `None` is refused.
    ///
    /// `identity` is the table's identity as the tab read it with the page its changes were
    /// made on (`TablePage.table_identity`, #791). Where the engine has identities, before
    /// the safe mode question, it is compared with the table's identity read now
    /// ([`Self::check_table_now`]): another one, or no such table, is refused with `Invalid`
    /// ([`dml::not_the_table_read`]: [`dml::TABLE_REPLACED`], on SQLite
    /// [`dml::DATABASE_STRUCTURE_CHANGED`]), nothing built or run. `None` is refused with
    /// `Invalid` ([`TABLE_NOT_IDENTIFIED`]), and so is one that is not the metadata the
    /// statements are built from. Then the commit's own transaction checks it again before
    /// any change (`Session::apply_guarded`). Each refusal drops the table's cached metadata.
    /// The identity carries the server identity of the session it was read on (#790,
    /// `Session::server_identity`): at both points, a connection that reaches another server
    /// now (the same saved connection resolved elsewhere, another SQLite file at the path)
    /// is refused with `Invalid` ([`dml::SERVER_CHANGED`]), nothing written.
    pub async fn changes_apply_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        changes: &[RowChange],
        confirmed: bool,
        identity: Option<&str>,
    ) -> AppResult<ApplyOutcome> {
        self.apply_changes(workspace_id, tab, obj, changes, confirmed, TabTable::Read(identity))
            .await
    }

    /// [`Self::changes_apply_on`], the table named as `table` says.
    async fn apply_changes(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        changes: &[RowChange],
        confirmed: bool,
        table: TabTable<'_>,
    ) -> AppResult<ApplyOutcome> {
        // A grid that edits nothing (ClickHouse): refused before anything is read or sent,
        // and before the commit slot.
        self.refuse_without_grid_editing(workspace_id)?;
        // Before the safe mode question: a commit for another database is never asked about.
        let epoch = self.epoch_on(workspace_id, tab)?;
        // Nor one for a table that is not the one the tab read (#791).
        if let TabTable::Read(Some(identity)) = table {
            self.check_table_now(workspace_id, epoch, obj, identity)
                .await?;
        }
        if !confirmed && !changes.is_empty() {
            let mode = self.workspace_safe_mode(workspace_id).await?;
            let classes = vec![safety::StatementClass::Write; changes.len()];
            let pending = safety::needs_confirmation(mode, &classes);
            if !pending.is_empty() {
                let indices: Vec<String> = pending.iter().map(usize::to_string).collect();
                return Err(AppError::new(
                    ErrorKind::ConfirmationRequired,
                    indices.join(","),
                ));
            }
        }
        let ctl = self.take_commit_slot(workspace_id, tab)?;
        // Only now: the slot holds this call's ctl, so the guard uninstalls only its own.
        let _end = EndApply {
            mgr: self,
            workspace_id,
            ctl: ctl.clone(),
        };
        let (browse, info, stmts) = self
            .build_changes(workspace_id, tab, obj, changes)
            .await?;
        let d = browse.dialect();
        let guard = match table {
            TabTable::Read(identity) => table_guard(d, &info, identity)?,
            #[cfg(any(test, feature = "test-hooks"))]
            TabTable::OfMetadata => table_guard(d, &info, info.identity.as_deref())?,
            #[cfg(any(test, feature = "test-hooks"))]
            TabTable::Unchecked => None,
        };
        let probes = changes
            .iter()
            .map(|c| build_probe(d, &info, c))
            .collect::<AppResult<Vec<_>>>()?;
        let expect_one: Vec<bool> = changes.iter().map(RowChange::expects_one_row).collect();
        // The database the statements were built for, while `browse` is the workspace's.
        let built_for = self.browse_database(workspace_id, browse.as_ref());
        let work = CommitWork {
            stmts: &stmts,
            expect_one: &expect_one,
            probes: &probes,
            guard: guard.as_ref(),
        };
        let run = |browse: Arc<dyn Session>| {
            let (ctl, work) = (&ctl, &work);
            async move {
                let out = self.apply_on(workspace_id, ctl, &browse, work).await;
                // Not the table the tab read: its cached metadata is not either.
                if matches!(&out, Err(e) if dml::is_not_the_table_read(e)) {
                    self.invalidate_table_info(workspace_id, obj);
                }
                out
            }
        };
        let mut outcome = run(browse.clone()).await?;
        // Nothing reached the server: the same statements, once, on a fresh connection to
        // the same database, and only while the lost connection is still the workspace's
        // (a connection replaced meanwhile may point elsewhere: no retry then).
        if nothing_sent(&outcome)
            && let Some(database) = built_for
            && self.browse_database(workspace_id, browse.as_ref()).as_ref() == Some(&database)
            && let Some(fresh) = self.retry_browse(workspace_id, &ctl).await?
            && fresh.dialect() == d
            && self.browse_database(workspace_id, fresh.as_ref()) == Some(database)
        {
            outcome = run(fresh).await?;
        }
        if outcome.error.as_ref().is_some_and(suggests_schema_change) {
            self.invalidate_table_info(workspace_id, obj);
        }
        Ok(outcome)
    }

    /// A row commit's table, read now on the browse connection of `epoch` before the safe
    /// mode question (#791): `Invalid` ([`dml::not_the_table_read`]) when it is not
    /// `identity` any more or is gone, its cached metadata dropped; a cached metadata of
    /// another identity than `identity` (read before the table changed) is dropped too, so
    /// the statements are built from the table the tab read. Nothing on engines without
    /// identities. The commit's transaction checks again (`Session::apply_guarded`).
    async fn check_table_now(
        &self,
        workspace_id: &str,
        epoch: u64,
        obj: &ObjectRef,
        identity: &str,
    ) -> AppResult<()> {
        let (d, live) = self
            .on_browse_at(workspace_id, epoch, |b| async move {
                let d = b.dialect();
                match b.table_identity(obj).await {
                    Ok(live) => Ok((d, live)),
                    // No such table on this server: still compared as being on it (#790).
                    Err(e) if e.kind == ErrorKind::NotFound => {
                        Ok((d, Some(dml::bind_server(b.server_identity(), ""))))
                    }
                    Err(e) => Err(e),
                }
            })
            .await?;
        let Some(live) = live else {
            return Ok(());
        };
        let key = (obj.schema.clone(), obj.name.clone());
        let stale = self.state().workspaces.get(workspace_id).is_some_and(|ws| {
            ws.table_info
                .get(&key)
                .is_some_and(|info| info.identity.as_deref() != Some(identity))
        });
        if live != identity || stale {
            self.invalidate_table_info(workspace_id, obj);
        }
        if live != identity {
            return Err(dml::identity_mismatch(d, identity, &live));
        }
        Ok(())
    }

    /// One attempt of [`Self::changes_apply`] on `browse`: the commit's cancel goes to it
    /// from now on, and a lost connection marks it for the next call to rebuild.
    async fn apply_on(
        &self,
        workspace_id: &str,
        ctl: &ApplyCtl,
        browse: &Arc<dyn Session>,
        work: &CommitWork<'_>,
    ) -> AppResult<ApplyOutcome> {
        *ctl.canceller.lock().unwrap_or_else(|e| e.into_inner()) = Some(browse.canceller());
        if ctl.cancel_requested.load(SeqCst) {
            return Err(AppError::new(ErrorKind::Cancelled, "commit cancelled"));
        }
        let CommitWork {
            stmts,
            expect_one,
            probes,
            guard,
        } = *work;
        let out = match guard {
            Some(guard) => browse.apply_guarded(stmts, expect_one, probes, guard).await,
            None => browse.apply_probed(stmts, expect_one, probes).await,
        };
        let lost = match &out {
            Ok(o) => nothing_sent(o),
            Err(e) => e.kind == ErrorKind::ConnectionLost,
        };
        if lost {
            self.mark_browse_lost(workspace_id, browse.as_ref());
        }
        out
    }

    /// The workspace's database (`switch_database`; `None` inside: the configured one)
    /// while `session` is still its browse connection; `None` once it was replaced or the
    /// workspace closed.
    fn browse_database(
        &self,
        workspace_id: &str,
        session: &dyn SessionBase,
    ) -> Option<Option<String>> {
        let st = self.state();
        let ws = st.workspaces.get(workspace_id)?;
        std::ptr::addr_eq(ws.browse.base(), session).then(|| ws.database.clone())
    }

    /// The browse connection rebuilt for a commit's retry ([`Self::browse`]), or `None`
    /// when it cannot be had within [`RETRY_CONNECT_TIMEOUT`]. A cancel of the commit
    /// drops the connect at once (`Cancelled`: nothing was sent).
    async fn retry_browse(
        &self,
        workspace_id: &str,
        ctl: &ApplyCtl,
    ) -> AppResult<Option<Arc<dyn Session>>> {
        let cancelled = async {
            while !ctl.cancel_requested.load(SeqCst) {
                tokio::time::sleep(CANCEL_RESEND_INTERVAL).await;
            }
        };
        tokio::select! {
            fresh = tokio::time::timeout(RETRY_CONNECT_TIMEOUT, self.browse(workspace_id)) => {
                Ok(fresh.ok().and_then(Result::ok))
            }
            () = cancelled => Err(AppError::new(ErrorKind::Cancelled, "commit cancelled")),
        }
    }

    /// Cancels the workspace's commit in flight, of rows or of structure
    /// ([`Self::structure_apply`]; no-op when none): it stops before its
    /// transaction starts, or the running statement (e.g. waiting for a row lock) is
    /// interrupted and everything is rolled back. Re-sends the cancel every
    /// [`CANCEL_RESEND_INTERVAL`] until the commit returns, for at most
    /// [`CANCEL_TIMEOUT`]; `Ok` once the commit ended, an error when it still runs at the
    /// deadline (the last canceller error, else Connection [`CANCEL_TIMED_OUT`]). Never
    /// `Ok` while the commit runs (#437): a call made while another one re-sends waits for
    /// that loop and has the same contract, and a call after a loop that timed out
    /// re-sends.
    pub async fn changes_cancel(&self, workspace_id: &str) -> AppResult<()> {
        let ctl = self
            .state()
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?
            .applying
            .clone();
        let Some(ctl) = ctl else {
            return Ok(());
        };
        ctl.cancel_requested.store(true, SeqCst);
        ctl.statement.request();
        if ctl.cancelling.swap(true, SeqCst) {
            // Another loop is already re-sending for this commit: wait for its outcome.
            while ctl.cancelling.load(SeqCst) && !ctl.finished.load(SeqCst) {
                tokio::time::sleep(POLL).await;
            }
            if !ctl.finished.load(SeqCst) {
                return Err(AppError::new(ErrorKind::Connection, CANCEL_TIMED_OUT));
            }
            return Ok(());
        }
        let ctl = &*ctl;
        let _end = EndCancelLoop(&ctl.cancelling);
        resend_cancel(&ctl.finished, move || async move {
            match ctl.canceller() {
                Some(canceller) => canceller.cancel().await,
                None => Ok(()),
            }
        })
        .await
    }

    /// The whole value of one cell (text and JSON never cut; bytes stay a preview), found
    /// by its row key. `NotFound` when the row is gone, `Invalid` above `MAX_EDIT_BYTES`.
    pub async fn cell_value(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        key: &RowKey,
        column: &str,
    ) -> AppResult<CellValue> {
        self.refuse_without_grid_editing(workspace_id)?;
        let epoch = self.database_epoch(workspace_id)?;
        let info = self.table_info(workspace_id, obj).await?;
        self.on_browse_at(workspace_id, epoch, |browse| {
            let info = info.clone();
            async move { read_cell_value(&*browse, &info, key, column).await }
        })
        .await
    }

    /// One page of a table or view (filters, order, limit) through the browse connection,
    /// built from the cached metadata.
    pub async fn table_page(&self, workspace_id: &str, req: &PageRequest) -> AppResult<ResultSet> {
        Ok(self.table_page_keyed(workspace_id, req).await?.result)
    }

    /// [`Self::table_page`] with the rows' rowids apart from the columns, for a SQLite
    /// table whose row key may hold NULL (`query::rowid_fallback`): what the grid edits
    /// such a row by.
    pub async fn table_page_keyed(
        &self,
        workspace_id: &str,
        req: &PageRequest,
    ) -> AppResult<TablePage> {
        self.table_page_with_id(workspace_id, req, None).await
    }

    /// [`Self::table_page_keyed`]; with a `page_id` (unique in the workspace while it
    /// runs), [`Self::table_page_cancel`] can stop it (#946): it then fails with
    /// `Cancelled` ([`PAGE_CANCELLED`]). A page whose id was cancelled before it started
    /// fails with `Cancelled` at once; an id already running is `Invalid`.
    pub async fn table_page_with_id(
        &self,
        workspace_id: &str,
        req: &PageRequest,
        page_id: Option<&str>,
    ) -> AppResult<TablePage> {
        let ctl = match page_id {
            Some(id) => Some(self.begin_read(workspace_id, IdRead::Page, id)?),
            None => None,
        };
        let _end = page_id.zip(ctl.clone()).map(|(id, ctl)| EndCount {
            mgr: self,
            workspace_id,
            id,
            ctl,
            kind: IdRead::Page,
        });
        let ctl = ctl.as_deref();
        // The metadata of the database the page is read from (#542).
        let epoch = self.database_epoch(workspace_id)?;
        let info = self.table_info(workspace_id, &req.object).await?;
        let out = self
            .on_browse_at(workspace_id, epoch, |browse| {
                let info = info.clone();
                async move {
                    let d = browse.dialect();
                    let stmt = build_page(d, &info, req)?;
                    // Just before the rows: a table replaced in between gives rows of the
                    // new table under the old identity, which a commit refuses, never the
                    // reverse.
                    let identity = browse.table_identity(&info.object).await?;
                    let rs = match ctl {
                        Some(ctl) => {
                            ctl.set_on(&browse);
                            browse.query_cancellable(&stmt, &ctl.cancel).await?
                        }
                        None => browse.query(&stmt).await?,
                    };
                    let mut page = split_row_ids(d, &info, rs);
                    page.table_identity = identity;
                    Ok(page)
                }
            })
            .await;
        match out {
            // The driver's own text ("query cancelled") for one the user stopped.
            Err(e) if e.kind == ErrorKind::Cancelled && ctl.is_some_and(|c| c.cancel.is_requested()) => {
                Err(page_cancelled())
            }
            other => other,
        }
    }

    /// Rows of a table or view, `exact_threshold` being the user's exact count threshold
    /// (`Settings::exact_count_threshold`). Without filters: the driver's count (estimated
    /// above the threshold where the engine keeps an estimate). With filters: counted up to
    /// one past the threshold ([`filtered_count_cap`]), then `Estimate(exact_threshold)`
    /// ("at least"). `combine` joins the filters as the page does.
    pub async fn table_count(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        filters: &[Filter],
        combine: FilterCombine,
        exact_threshold: u64,
    ) -> AppResult<RowCount> {
        self.table_count_with_id(workspace_id, obj, filters, combine, exact_threshold, None)
            .await
    }

    /// [`Self::table_count`]; with a `count_id` (unique in the workspace while it runs),
    /// [`Self::table_count_cancel`] can stop it: it then fails with `Cancelled`. A count
    /// whose id was cancelled before it started fails with `Cancelled` at once; an id
    /// already running is `Invalid`.
    pub async fn table_count_with_id(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        filters: &[Filter],
        combine: FilterCombine,
        exact_threshold: u64,
        count_id: Option<&str>,
    ) -> AppResult<RowCount> {
        let ctl = match count_id {
            Some(id) => Some(self.begin_read(workspace_id, IdRead::Count, id)?),
            None => None,
        };
        let _end = count_id.zip(ctl.clone()).map(|(id, ctl)| EndCount {
            mgr: self,
            workspace_id,
            id,
            ctl,
            kind: IdRead::Count,
        });
        let ctl = ctl.as_deref();
        if filters.is_empty() {
            // The engine's estimate or a count below the threshold: only a cancel that
            // came first stops it.
            if ctl.is_some_and(|c| c.cancel.is_requested()) {
                return Err(count_cancelled());
            }
            return self
                .on_browse_any(workspace_id, |b| async move {
                    b.base().count_rows(obj, exact_threshold).await
                })
                .await;
        }
        let epoch = self.database_epoch(workspace_id)?;
        let info = self.table_info(workspace_id, obj).await?;
        let cap = filtered_count_cap(exact_threshold);
        self.on_browse_at(workspace_id, epoch, |browse| {
            let info = info.clone();
            async move {
                let stmt = build_filtered_count(browse.dialect(), &info, filters, combine, cap)?;
                let rs = match ctl {
                    Some(ctl) => browse.query_cancellable(&stmt, &ctl.cancel).await?,
                    None => browse.query(&stmt).await?,
                };
                read_count(&rs, cap)
            }
        })
        .await
    }

    /// Installs the ctl of count or page `id` in the workspace (see
    /// [`Self::table_count_with_id`], [`Self::table_page_with_id`]).
    fn begin_read(&self, workspace_id: &str, kind: IdRead, id: &str) -> AppResult<Arc<CountCtl>> {
        let mut st = self.state();
        let reads = kind.of(
            st.workspaces
                .get_mut(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?,
        );
        if let Some(at) = reads.cancelled_early.iter().position(|c| c == id) {
            reads.cancelled_early.remove(at);
            return Err(kind.cancelled());
        }
        if reads.running.contains_key(id) {
            return Err(AppError::new(ErrorKind::Invalid, kind.already_running()));
        }
        let ctl = Arc::new(CountCtl::default());
        reads.running.insert(id.to_string(), ctl.clone());
        Ok(ctl)
    }

    /// Stops the count started with `count_id` ([`Self::table_count_with_id`]): a filtered
    /// count does not start its statement, or the statement is interrupted on the browse
    /// connection (which stays usable), and the count fails with `Cancelled`; an unfiltered
    /// one only stops before it starts. The driver interrupts the count's statement and
    /// nothing else: its cancel is only armed while the statement holds the connection
    /// alone (after a commit or a page it waited behind) and is never sent once the
    /// statement returned (`Session::query_cancellable`). Re-sent every
    /// [`CANCEL_RESEND_INTERVAL`] while armed, until the count returns, for at most
    /// [`CANCEL_TIMEOUT`]: an error when it still runs then (e.g. still queued behind a
    /// commit; it stops once it gets the connection). An id that is not running is
    /// remembered (the cancel may have overtaken its count) and `Ok`.
    pub async fn table_count_cancel(&self, workspace_id: &str, count_id: &str) -> AppResult<()> {
        let Some(ctl) = self.running_read(workspace_id, IdRead::Count, count_id)? else {
            return Ok(());
        };
        cancel_read(&ctl).await
    }

    /// Stops the grid page started with `page_id` ([`Self::table_page_with_id`], #946), as
    /// [`Self::table_count_cancel`] stops a count: the page does not start its statement,
    /// or the statement is interrupted by the engine's own mechanism (PostgreSQL cancel
    /// request, MySQL / MariaDB `KILL QUERY` of the browse connection's thread, SQLite
    /// interrupt, SQL Server attention), armed only while that statement holds the browse
    /// connection alone, so a commit it waited behind or the next page is never hit, and
    /// never sent once it returned. The page fails with `Cancelled`. When the server
    /// confirms (the statement comes back), the browse connection is kept. When the page
    /// still holds the connection at [`CANCEL_TIMEOUT`], the cancel was not carried out:
    /// that connection is marked lost, so the next call rebuilds it instead of queuing
    /// behind the page, and the error is Connection [`CANCEL_TIMED_OUT`] (or the
    /// canceller's own). An id that is not running is remembered and `Ok`.
    pub async fn table_page_cancel(&self, workspace_id: &str, page_id: &str) -> AppResult<()> {
        let Some(ctl) = self.running_read(workspace_id, IdRead::Page, page_id)? else {
            return Ok(());
        };
        let out = cancel_read(&ctl).await;
        if out.is_err()
            && !ctl.finished.load(SeqCst)
            && ctl.cancel.is_armed()
            && let Some(browse) = ctl.on()
        {
            let browse: &dyn SessionBase = &*browse;
            self.mark_browse_lost(workspace_id, browse);
        }
        out
    }

    /// The ctl of the read `id` of `kind` while it runs; else the id is remembered as
    /// cancelled early (the cancel may have overtaken its read) and `None`.
    fn running_read(
        &self,
        workspace_id: &str,
        kind: IdRead,
        id: &str,
    ) -> AppResult<Option<Arc<CountCtl>>> {
        let mut st = self.state();
        let reads = kind.of(
            st.workspaces
                .get_mut(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?,
        );
        if let Some(ctl) = reads.running.get(id) {
            return Ok(Some(ctl.clone()));
        }
        if !reads.cancelled_early.iter().any(|c| c == id) {
            if reads.cancelled_early.len() == EARLY_CANCELS_KEPT {
                reads.cancelled_early.pop_front();
            }
            reads.cancelled_early.push_back(id.to_string());
        }
        Ok(None)
    }

    /// The WHERE clause the grid's page uses for `filters` joined by `combine`, with its
    /// placeholders, and the same clause with the values written in for display only
    /// ([`where_preview`]): the filter bar's read-only SQL preview. Reads at most the table metadata (on a cache miss) and the browse
    /// session's dialect; never values, never a query on the rows.
    pub async fn filters_preview_sql(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        filters: &[Filter],
        combine: FilterCombine,
    ) -> AppResult<WherePreview> {
        let info = self.table_info(workspace_id, obj).await?;
        let dialect = self
            .on_browse(workspace_id, |b| async move { Ok(b.dialect()) })
            .await?;
        where_preview(dialect, &info, filters, combine)
    }

    /// Opens a dedicated connection with the workspace's parameters, through its
    /// tunnel (reopened first if it died). Same keyring rule as [`Self::browse`].
    pub async fn open_sql_session(&self, workspace_id: &str) -> AppResult<String> {
        self.open_sql_session_on(workspace_id, None).await
    }

    /// [`Self::open_sql_session`] on `database` instead of the workspace's current one
    /// (where the connection switches database; Invalid elsewhere): a query tab reopens a
    /// lost session on the database its session was opened on, even after the workspace
    /// switched. A database that does not exist is NotFound.
    pub async fn open_sql_session_on(
        &self,
        workspace_id: &str,
        database: Option<&str>,
    ) -> AppResult<String> {
        let session = self.connect_sql(workspace_id, database).await?;
        self.register_sql_session(workspace_id, session).await
    }

    /// A dedicated connection for a transfer job (export or import of a table), opened
    /// like [`Self::open_sql_session`] (workspace parameters and current database, same
    /// tunnel, same keyring rule) but not registered as a query tab: the job closes it
    /// when it ends. `Invalid` for a connection without SQL, before connecting; `NotFound`
    /// (connection closed) when the workspace was closed while connecting. Call it after
    /// `Transfers::begin`, and check `Job::is_cancelled` after `Job::set_canceller`: a
    /// close after this check cancels the job.
    pub async fn open_job_session(&self, workspace_id: &str) -> AppResult<Arc<dyn Session>> {
        let session = self.connect_sql(workspace_id, None).await?;
        self.keep_job_session(workspace_id, session, false).await
    }

    /// [`Self::open_job_session`] on the database the workspace was on when the job was
    /// asked for (`database`, read with [`Self::workspace_database`] before the file dialog
    /// opened): a database switch meanwhile does not move the job. `None` is the
    /// connection's own database: named from its config when the workspace has switched
    /// since; `Invalid` ([`DATABASE_SWITCHED`]) when that database has no name to reconnect
    /// to, or the workspace switches while the job's connection opens.
    pub async fn open_job_session_on(
        &self,
        workspace_id: &str,
        database: Option<&str>,
    ) -> AppResult<Arc<dyn Session>> {
        let named = match database {
            Some(db) => Some(db.to_string()),
            None => {
                let st = self.state();
                let ws = st
                    .workspaces
                    .get(workspace_id)
                    .ok_or_else(|| workspace_not_found(workspace_id))?;
                match (&ws.database, &ws.config.database) {
                    (None, _) => None,
                    (Some(_), Some(own)) if !own.trim().is_empty() => Some(own.clone()),
                    (Some(_), _) => {
                        return Err(AppError::new(ErrorKind::Invalid, DATABASE_SWITCHED));
                    }
                }
            }
        };
        let session = self.connect_sql(workspace_id, named.as_deref()).await?;
        self.keep_job_session(workspace_id, session, named.is_none())
            .await
    }

    /// The job's connection, unless the workspace was closed or began to reconnect while it
    /// opened (it may have gone through the tunnel the reconnect closes), or, for a job on
    /// the connection's own database (`own_database`), switched database meanwhile: then
    /// the connection is closed and refused.
    async fn keep_job_session(
        &self,
        workspace_id: &str,
        session: Arc<dyn Session>,
        own_database: bool,
    ) -> AppResult<Arc<dyn Session>> {
        let refused = match self.state().workspaces.get(workspace_id) {
            // Closed while we were connecting: the job must not get a live connection.
            None => Some(workspace_not_found(workspace_id)),
            // It may have gone through the tunnel the reconnect is closing.
            Some(ws) if ws.reconnecting => {
                Some(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING))
            }
            // It may have opened on the database the workspace switched to.
            Some(ws) if own_database && ws.database.is_some() => {
                Some(AppError::new(ErrorKind::Invalid, DATABASE_SWITCHED))
            }
            Some(ws) if weaker_than_shown(ws, session.as_ref()) => {
                Some(driver::tls::tls_unavailable())
            }
            Some(_) => None,
        };
        match refused {
            None => Ok(session),
            Some(e) => {
                let _ = close_bounded(AnySession::Sql(session)).await;
                Err(e)
            }
        }
    }

    /// A new SQL connection of the workspace (see [`Self::open_sql_session_on`]).
    async fn connect_sql(
        &self,
        workspace_id: &str,
        database: Option<&str>,
    ) -> AppResult<Arc<dyn Session>> {
        let mut r = self.reconnect_material(workspace_id)?;
        let caps = driver::capabilities(r.config.kind);
        // Refused before connecting: the other families have no SQL session.
        if caps.documents || caps.key_value {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "not supported by this connection",
            ));
        }
        if let Some(db) = database {
            if !driver::capabilities(r.config.kind).database_switch {
                return Err(AppError::new(
                    ErrorKind::Invalid,
                    "this connection does not switch database; use the schema instead",
                ));
            }
            if db.trim().is_empty() {
                return Err(AppError::new(ErrorKind::Invalid, "database name is empty"));
            }
        }
        self.unbind_stale_keyring(&mut r).await?;
        // The workspace's own config: the keyring reads check it against the saved one.
        let opened = r.config.clone();
        r.apply_database();
        if let Some(db) = database {
            r.config.database = Some(db.to_string());
        }
        // Silent: nothing reports this connection's state (#641).
        r.config.ssl.mode = r.config.ssl.mode.pinned(r.tls);
        let password = self.resolve_password(&opened, r.password).await?;
        let tunnel = self
            .live_tunnel(workspace_id, &opened, &r.slot, r.ssh_secret, &r.traffic)
            .await?;
        let session = connect(
            self.flags,
            &r.config,
            password,
            tunnel.as_ref(),
            Some(&r.traffic),
        )
        .await?;
        sql_only(admit_later(session, r.tls).await?).await
    }

    async fn register_sql_session(
        &self,
        workspace_id: &str,
        session: Arc<dyn Session>,
    ) -> AppResult<String> {
        let id = uuid::Uuid::new_v4().to_string();
        let refused = {
            let mut guard = self.state();
            let st = &mut *guard;
            match st.workspaces.get_mut(workspace_id) {
                // It may have gone through the tunnel the reconnect is closing.
                Some(ws) if ws.reconnecting => {
                    Some(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING))
                }
                Some(ws) if weaker_than_shown(ws, session.as_ref()) => {
                    Some(driver::tls::tls_unavailable())
                }
                Some(ws) => {
                    ws.sql_sessions.push(id.clone());
                    let entry = Arc::new(SqlSession::new(workspace_id, session.clone()));
                    st.sessions.insert(id.clone(), entry);
                    None
                }
                // The workspace was closed while we were connecting.
                None => Some(workspace_not_found(workspace_id)),
            }
        };
        match refused {
            None => Ok(id),
            Some(e) => {
                let _ = close_bounded(AnySession::Sql(session)).await;
                Err(e)
            }
        }
    }

    /// Removes the SQL session, cancels its batch and closes its connection: up to 10 s
    /// when the statement ignores both (see [`CLOSE_TIMEOUT`]).
    pub async fn close_sql_session(&self, session_id: &str) -> AppResult<()> {
        let entry = {
            let mut st = self.state();
            let entry = st
                .sessions
                .remove(session_id)
                .ok_or_else(|| session_not_found(session_id))?;
            if let Some(ws) = st.workspaces.get_mut(&entry.workspace_id) {
                ws.sql_sessions.retain(|s| s != session_id);
            }
            entry
        };
        shutdown_sql(&entry).await
    }

    /// The workspace's effective safe mode (Ruling R16): the stricter of the saved
    /// connection's (re-read from the store at each batch and grid commit) and the config
    /// the workspace was opened with. Tightening (a stricter mode, a retag to prod) applies
    /// to the next batch or commit at once; loosening (a looser mode, a retag away from
    /// prod, or an identity change pointing the saved connection elsewhere) only at the
    /// next workspace open. A deleted connection keeps the opened config's mode. Fails
    /// closed: a store error yields `ConfirmAll`. The frontend shows the same rule
    /// (`enforcedSafeMode` in src/lib/safeMode.ts).
    pub(crate) async fn workspace_safe_mode(&self, workspace_id: &str) -> AppResult<SafeMode> {
        let opened = {
            let st = self.state();
            st.workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?
                .config
                .clone()
        };
        let store = self.store.clone();
        let id = opened.id.clone();
        Ok(match blocking(move || store.get(&id)).await {
            Ok(saved) => safety::stricter(
                safety::effective_safe_mode(&saved),
                safety::effective_safe_mode(&opened),
            ),
            Err(e) if e.kind == ErrorKind::NotFound => safety::effective_safe_mode(&opened),
            Err(_) => SafeMode::ConfirmAll,
        })
    }

    /// Runs `statements` in order, one driver call each. Stops at the first error
    /// (`StatementFailed`) or when cancel is requested; always ends with
    /// `BatchFinished`. Only one batch may run per session at a time.
    ///
    /// Safe mode: unless `confirmed`, a batch with statements to confirm under the
    /// workspace's effective mode is refused with `ConfirmationRequired` (message: their
    /// indices, `"1"` or `"0,2"`) before anything runs: no statement, no event, and the
    /// session stays idle. Statements are classified in the session
    /// (`safety::classify_batch`): on ClickHouse, once a statement that may change the
    /// server session's settings ran or comes earlier in the batch (a `SET`…), every later
    /// one is a write (#643).
    pub async fn execute_batch(
        &self,
        session_id: &str,
        statements: Vec<String>,
        confirmed: bool,
        sink: impl Fn(ExecEvent) + Send + Sync,
    ) -> AppResult<()> {
        let entry = self.sql_entry(session_id)?;
        if !confirmed {
            let mode = self.workspace_safe_mode(&entry.workspace_id).await?;
            let dialect = entry.session.dialect();
            let changed = entry.settings_changed.load(SeqCst);
            let classes = safety::classify_batch(dialect, changed, &statements);
            let pending = safety::needs_confirmation(mode, &classes);
            if !pending.is_empty() {
                let indices: Vec<String> = pending.iter().map(usize::to_string).collect();
                return Err(AppError::new(
                    ErrorKind::ConfirmationRequired,
                    indices.join(","),
                ));
            }
        }
        // A cancel requested for this batch while it starts is honoured below.
        let (ctl, _end) = begin_batch(&entry).await?;
        entry.ran().clear();

        let history_conn = self
            .state()
            .workspaces
            .get(&entry.workspace_id)
            .map(|ws| ws.config.id.clone());
        let mut history_entries: Vec<NewHistoryEntry> = Vec::new();
        let mut cancelled = false;
        for (index, sql) in statements.iter().enumerate() {
            // Mark the statement in flight before checking the flag: `request_cancel`
            // sets the flag before reading `in_statement`, so one side always sees the other.
            ctl.in_statement.store(true, SeqCst);
            if ctl.cancel_requested.load(SeqCst) {
                ctl.in_statement.store(false, SeqCst);
                cancelled = true;
                break;
            }
            // Only a read followed by nothing but reads stays exportable: a statement that is
            // not a read (a write, `SET search_path`, `USE`…) may change what the earlier
            // ones would read if they ran again.
            let dialect = entry.session.dialect();
            let changed = entry.settings_changed.load(SeqCst);
            if safety::classify_in_session(dialect, changed, sql) == safety::StatementClass::Read
            {
                entry.ran().push(sql.clone());
            } else {
                entry.ran().clear();
            }
            // Before it is sent: a statement that fails may still have changed the session.
            if safety::changes_session(dialect, sql) {
                entry.settings_changed.store(true, SeqCst);
            }
            sink(ExecEvent::StatementStarted { index });
            let result = entry.session.execute_with_received(sql).await;
            ctl.in_statement.store(false, SeqCst);
            if let Some(conn_id) = &history_conn {
                let outcome = result.as_ref().map_err(|f| &f.error);
                history_entries.push(history_entry(conn_id, sql, outcome));
            }
            match result {
                Ok(outcome) => {
                    sink(ExecEvent::StatementFinished { index, outcome });
                    if ctl.cancel_requested.load(SeqCst) {
                        cancelled = true;
                        break;
                    }
                }
                Err(ExecFailure { error, received }) => {
                    cancelled =
                        error.kind == ErrorKind::Cancelled || ctl.cancel_requested.load(SeqCst);
                    sink(ExecEvent::StatementFailed {
                        index,
                        error,
                        received,
                    });
                    break;
                }
            }
        }
        sink(ExecEvent::BatchFinished { cancelled });
        self.flush_history(history_entries);
        Ok(())
    }

    /// Claims the SQL tab session `session_id` for the export of a result
    /// (`transfer::export`): its batch slot, as a batch takes it (refused, `Invalid` "a query
    /// is already running", while one runs there; a batch is refused while the claim lives).
    /// A board session, an unknown or a lost one is refused as by [`Self::execute_batch`].
    pub(crate) async fn claim_sql_session(&self, session_id: &str) -> AppResult<SqlClaim> {
        let entry = self.sql_entry(session_id)?;
        let ctl = install_batch(&entry)?;
        // Built first: a claim dropped while it waits frees the slot.
        let claim = SqlClaim { entry, ctl };
        wait_resend_loops(&claim.entry).await;
        Ok(claim)
    }

    /// The dialect and workspace of the SQL tab session `session_id`, and the texts its last
    /// batch started, without claiming it: what an export of its result checks before its
    /// save dialog opens.
    pub(crate) fn sql_session_ran(
        &self,
        session_id: &str,
    ) -> AppResult<(String, Dialect, Vec<String>)> {
        let entry = self.sql_entry(session_id)?;
        let ran = entry.ran().clone();
        Ok((entry.workspace_id.clone(), entry.session.dialect(), ran))
    }

    /// Cancels the batch running on the session; `Ok(())` when idle or once the running
    /// statement returned, an error when it still runs at [`CANCEL_TIMEOUT`] (the batch
    /// still stops after it).
    pub async fn cancel(&self, session_id: &str) -> AppResult<()> {
        let entry = self.any_entry(session_id)?;
        request_cancel(&entry).await
    }

    /// Runs one read on a dedicated SQL session as its batch (see [`Self::execute_batch`]):
    /// refused while a batch runs there (and a batch is refused meanwhile),
    /// [`Self::cancel`] sends the driver's cancel, and an error that follows a cancel
    /// request is `Cancelled`. No history, no safe mode: for catalog reads only.
    async fn read_on_session<T, F, Fut>(&self, session_id: &str, read: F) -> AppResult<T>
    where
        F: FnOnce(Arc<dyn Session>) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let entry = self.sql_entry(session_id)?;
        let (ctl, _end) = begin_batch(&entry).await?;
        let cancelled = || AppError::new(ErrorKind::Cancelled, "query cancelled");
        // In flight before the flag is read, as in `execute_batch`.
        ctl.in_statement.store(true, SeqCst);
        if ctl.cancel_requested.load(SeqCst) {
            return Err(cancelled());
        }
        let result = read(entry.session.clone()).await;
        ctl.in_statement.store(false, SeqCst);
        match result {
            Err(_) if ctl.cancel_requested.load(SeqCst) => Err(cancelled()),
            other => other,
        }
    }

    /// The ER graph of `schema` (`None` = the engine's default) read on the dedicated SQL
    /// session `session_id`, as its batch ([`Self::read_on_session`]); never on `browse`.
    pub async fn schema_graph(
        &self,
        session_id: &str,
        schema: Option<&str>,
    ) -> AppResult<SchemaGraph> {
        self.read_on_session(session_id, |s| async move { s.schema_graph(schema).await })
            .await
    }
}

/// `processes_list` that the server did not answer within its limit
/// ([`PROCESS_LIST_TIMEOUT`]): it was cancelled.
pub const PROCESS_LIST_TIMED_OUT: &str =
    "the server did not list its processes in time: the read was cancelled";
/// A confirmed `processes_kill` that does not say which statements were confirmed.
pub const KILL_APPROVAL_MISSING: &str =
    "a confirmed kill must carry the statements that were confirmed";
/// `processes_kill` whose statements are not the ones the call says were confirmed: other
/// targets, another order, another action. Nothing was sent.
pub const KILL_NOT_CONFIRMED: &str =
    "the processes to kill are not the ones that were confirmed: nothing was sent";
/// `processes_kill_sql` for a target the last list read on the session did not show.
pub const KILL_TARGET_NOT_LISTED: &str =
    "a selected process is not in the last process list read on this connection: refresh the list";
/// A process list read gets this long before it is cancelled (a `pg_stat_activity` read can
/// wait behind a lock on a catalog).
pub const PROCESS_LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// The Process List (spec part A): commands on a dedicated SQL session the dialog opens
/// with `sql_session_open` and closes with `sql_session_close`, never the browse
/// connection. Nothing here reopens a session: after a lost connection or a workspace
/// reconnect the dialog opens a new one, and a target is killable only through the
/// session whose last list showed it ([`processes::Listed`]).
impl SessionManager {
    /// The server's processes, read on the dedicated SQL session `session_id` as its batch
    /// (refused with `Invalid` while a call runs there, and a batch is refused meanwhile;
    /// [`Self::cancel`] interrupts it). Cancelled past [`PROCESS_LIST_TIMEOUT`]
    /// (`Query`, [`PROCESS_LIST_TIMED_OUT`]). No history, no safe mode (a read). What it
    /// read is what a kill on this session may target. Server errors are cut to
    /// `processes::MAX_ERROR_CHARS`.
    pub async fn processes_list(&self, session_id: &str) -> AppResult<ProcessList> {
        self.processes_list_within(session_id, PROCESS_LIST_TIMEOUT)
            .await
    }

    async fn processes_list_within(
        &self,
        session_id: &str,
        limit: Duration,
    ) -> AppResult<ProcessList> {
        let entry = self.sql_entry(session_id)?;
        let (ctl, _end) = begin_batch(&entry).await?;
        let cancelled = || AppError::new(ErrorKind::Cancelled, "query cancelled");
        // In flight before the flag is read, as in `execute_batch`.
        ctl.in_statement.store(true, SeqCst);
        if ctl.cancel_requested.load(SeqCst) {
            return Err(cancelled());
        }
        let timed_out = AtomicBool::new(false);
        let read = async {
            let read = processes::list(entry.session.as_ref()).await;
            ctl.in_statement.store(false, SeqCst);
            read
        };
        tokio::pin!(read);
        let result = tokio::select! {
            biased;
            read = &mut read => read,
            () = tokio::time::sleep(limit) => {
                timed_out.store(true, SeqCst);
                // Past the limit, the session's cancel, re-sent until the read returns: the
                // read ends with an error and the session stays usable. The cancel loop is
                // awaited to its end (it stops once the read returned, each cancel sent
                // having completed), so none of it can land on the session's next call.
                let (read, _) = tokio::join!(&mut read, request_cancel(&entry));
                read
            }
        };
        ctl.in_statement.store(false, SeqCst);
        match result {
            Ok(list) => {
                *entry.listed() = processes::Listed::of(&list);
                Ok(list)
            }
            Err(_) if timed_out.load(SeqCst) => {
                Err(AppError::new(ErrorKind::Query, PROCESS_LIST_TIMED_OUT))
            }
            Err(_) if ctl.cancel_requested.load(SeqCst) => Err(cancelled()),
            Err(e) => Err(AppError::new(e.kind, processes::bounded(&e.message))),
        }
    }

    /// The exact statements [`Self::processes_kill`] would send for `targets` (one per
    /// target, duplicates removed, in order) with what the confirmation shows about each
    /// (`background`). Display only: nothing is sent, and it runs outside the session's
    /// batch control (it answers while a list read is in flight). `Invalid` for the whole
    /// call: a dialect without processes, no target, more than
    /// `processes::MAX_KILL_TARGETS`, a target the statement cannot name, or one the last
    /// list read on this session did not show ([`KILL_TARGET_NOT_LISTED`]).
    pub async fn processes_kill_sql(
        &self,
        session_id: &str,
        targets: &[KillTarget],
        action: KillAction,
    ) -> AppResult<Vec<KillStatement>> {
        let entry = self.sql_entry(session_id)?;
        let plan = processes::kill_plan(entry.session.dialect(), targets, action)?;
        let listed = entry.listed();
        plan.into_iter()
            .map(|(target, sql)| {
                let background = listed
                    .background(&target)
                    .ok_or_else(|| AppError::new(ErrorKind::Invalid, KILL_TARGET_NOT_LISTED))?;
                Ok(KillStatement {
                    id: target.id,
                    sql,
                    background,
                })
            })
            .collect()
    }

    /// Kills `targets` on the dedicated SQL session `session_id`, each independently
    /// (`processes::kill`: one outcome per target, duplicates removed). Before anything is
    /// sent, in this order:
    ///
    /// - the request is checked (`processes::kill_plan`): `Invalid` for a dialect without
    ///   processes, no target, too many, a target the statement cannot name;
    /// - what runs is what was confirmed: `approved` holds the statements the user was
    ///   shown (`processes_kill_sql`'s `sql`, in the same order, for exactly these
    ///   targets). When it is given and the statements planned now differ, `Invalid`
    ///   ([`KILL_NOT_CONFIRMED`]); a `confirmed` call must give it
    ///   ([`KILL_APPROVAL_MISSING`]);
    /// - safe mode: each target is a write (never `safety::classify`). Unless `confirmed`,
    ///   a call the workspace's effective mode wants confirmed is refused with
    ///   `ConfirmationRequired` (message: the target indices, `"0,1"`);
    /// - the session's batch slot is taken (`Invalid` while a list read runs there);
    ///   [`Self::cancel`] stops the run before the next kill.
    ///
    /// A target the last list read on this session did not show (same id and start) is
    /// not sent (`NotSent`, `processes::NOT_LISTED`). One history entry per statement
    /// sent (every outcome but `NotSent`, the "lost" ones included): the kill statement
    /// and its error, never another session's text.
    pub async fn processes_kill(
        &self,
        session_id: &str,
        targets: &[KillTarget],
        action: KillAction,
        confirmed: bool,
        approved: Option<&[String]>,
    ) -> AppResult<Vec<KillOutcome>> {
        let entry = self.sql_entry(session_id)?;
        let plan = processes::kill_plan(entry.session.dialect(), targets, action)?;
        let planned: Vec<&str> = plan.iter().map(|(_, sql)| sql.as_str()).collect();
        if approved.is_some_and(|seen| seen != planned.as_slice()) {
            return Err(AppError::new(ErrorKind::Invalid, KILL_NOT_CONFIRMED));
        }
        if confirmed {
            if approved.is_none() {
                return Err(AppError::new(ErrorKind::Invalid, KILL_APPROVAL_MISSING));
            }
        } else {
            let mode = self.workspace_safe_mode(&entry.workspace_id).await?;
            let classes = vec![safety::StatementClass::Write; plan.len()];
            let pending = safety::needs_confirmation(mode, &classes);
            if !pending.is_empty() {
                let indices: Vec<String> = pending.iter().map(usize::to_string).collect();
                return Err(AppError::new(
                    ErrorKind::ConfirmationRequired,
                    indices.join(","),
                ));
            }
        }
        let (ctl, _end) = begin_batch(&entry).await?;
        ctl.in_statement.store(true, SeqCst);
        if ctl.cancel_requested.load(SeqCst) {
            ctl.in_statement.store(false, SeqCst);
            return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
        }
        // Read under the batch slot: no list read changes it meanwhile.
        let shown: Vec<bool> = {
            let listed = entry.listed();
            plan.iter()
                .map(|(t, _)| listed.background(t).is_some())
                .collect()
        };
        let send: Vec<KillTarget> = plan
            .iter()
            .zip(&shown)
            .filter(|(_, shown)| **shown)
            .map(|((t, _), _)| *t)
            .collect();
        let result = if send.is_empty() {
            Ok(Vec::new())
        } else {
            processes::kill(entry.session.as_ref(), &send, action, &ctl.cancel_requested).await
        };
        ctl.in_statement.store(false, SeqCst);
        let mut sent: HashMap<u64, KillOutcome> = match result {
            Ok(outcomes) => outcomes.into_iter().map(|o| (o.id, o)).collect(),
            // Nothing was sent (`processes::kill` fails only before its first kill).
            Err(_) if ctl.cancel_requested.load(SeqCst) => {
                return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
            }
            Err(e) => return Err(AppError::new(e.kind, processes::bounded(&e.message))),
        };
        let outcomes: Vec<KillOutcome> = plan
            .into_iter()
            .map(|(target, sql)| {
                sent.remove(&target.id).unwrap_or(KillOutcome {
                    id: target.id,
                    sql,
                    kind: KillOutcomeKind::NotSent,
                    error: Some(processes::NOT_LISTED.to_string()),
                })
            })
            .collect();
        let history_conn = self
            .state()
            .workspaces
            .get(&entry.workspace_id)
            .map(|ws| ws.config.id.clone());
        if let Some(conn_id) = history_conn {
            let executed_at = history::now_ms();
            self.flush_history(
                outcomes
                    .iter()
                    .filter(|o| o.kind != KillOutcomeKind::NotSent)
                    .map(|o| NewHistoryEntry {
                        connection_id: conn_id.clone(),
                        sql: o.sql.clone(),
                        executed_at,
                        elapsed_ms: None,
                        rows: None,
                        error: o.error.clone(),
                    })
                    .collect(),
            );
        }
        Ok(outcomes)
    }
}

// ---- Document reads (collections of a document session) ----

/// One document read in flight (a page, a count, a sample or a document load).
#[derive(Default)]
struct DocReadCtl {
    /// [`SessionManager::documents_cancel`] asked for this read: it must not start, or is
    /// being interrupted.
    cancel_requested: AtomicBool,
    /// The canceller of the read on the session it runs on, once it has one.
    canceller: Mutex<Option<Arc<dyn Canceller>>>,
    /// The read returned.
    finished: AtomicBool,
    /// The cancels waiting for this read to return ([`DocCancelGroup`]). Read and written
    /// under the [`DocReads`] lock.
    waiters: Mutex<Vec<Arc<DocCancelGroup>>>,
}

/// The reads one [`SessionManager::documents_cancel`] waits for.
struct DocCancelGroup {
    /// Reads of the group that have not returned yet.
    left: AtomicUsize,
    /// Every read of the group returned.
    done: AtomicBool,
}

impl DocReadCtl {
    fn canceller(&self) -> Option<Arc<dyn Canceller>> {
        self.canceller
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// The document reads in flight on one collection of one workspace.
#[derive(Default)]
struct DocScope {
    reads: Vec<Arc<DocReadCtl>>,
    /// Cancel loops alive on this collection (one may have a re-sent cancel in flight): a
    /// new read waits for them before it starts.
    cancel_loops: usize,
}

/// (workspace, schema, name) of a collection.
type DocKey = (String, Option<String>, String);

/// The document reads in flight, by collection. Short lock, never held across `.await`.
#[derive(Default)]
struct DocReads(Mutex<HashMap<DocKey, DocScope>>);

impl DocReads {
    fn lock(&self) -> MutexGuard<'_, HashMap<DocKey, DocScope>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn key(workspace_id: &str, obj: &ObjectRef) -> DocKey {
        (
            workspace_id.to_string(),
            obj.schema.clone(),
            obj.name.clone(),
        )
    }

    /// Whether a cancel loop is alive on `key`.
    fn cancelling(&self, key: &DocKey) -> bool {
        self.lock().get(key).is_some_and(|s| s.cancel_loops > 0)
    }

    /// Drops the entry of `key` once nothing reads or cancels there.
    fn sweep(map: &mut HashMap<DocKey, DocScope>, key: &DocKey) {
        if map
            .get(key)
            .is_some_and(|s| s.reads.is_empty() && s.cancel_loops == 0)
        {
            map.remove(key);
        }
    }
}

/// Marks the read finished and takes it off its collection (also on error, panic or drop).
struct EndDocRead<'a> {
    reads: &'a DocReads,
    key: DocKey,
    ctl: Arc<DocReadCtl>,
}

impl Drop for EndDocRead<'_> {
    fn drop(&mut self) {
        self.ctl.finished.store(true, SeqCst);
        let mut map = self.reads.lock();
        if let Some(scope) = map.get_mut(&self.key) {
            scope.reads.retain(|c| !Arc::ptr_eq(c, &self.ctl));
        }
        let mut waiters = self.ctl.waiters.lock().unwrap_or_else(|e| e.into_inner());
        for group in waiters.drain(..) {
            if group.left.fetch_sub(1, SeqCst) == 1 {
                group.done.store(true, SeqCst);
            }
        }
        DocReads::sweep(&mut map, &self.key);
    }
}

/// The cancel scope of a database's own reads ([`SessionManager::database_stats`]): the
/// database with an empty name, which no collection has.
pub fn database_scope(database: &str) -> ObjectRef {
    ObjectRef {
        schema: Some(database.to_string()),
        name: String::new(),
    }
}

/// Ends a cancel loop of [`SessionManager::documents_cancel`].
struct EndDocCancel<'a> {
    reads: &'a DocReads,
    key: DocKey,
}

impl Drop for EndDocCancel<'_> {
    fn drop(&mut self) {
        let mut map = self.reads.lock();
        if let Some(scope) = map.get_mut(&self.key) {
            scope.cancel_loops = scope.cancel_loops.saturating_sub(1);
        }
        DocReads::sweep(&mut map, &self.key);
    }
}

impl SessionManager {
    /// Runs one document read of `obj` on the browse connection, like every read
    /// ([`Self::on_browse_any`]: rebuilt and retried once when the connection is gone).
    /// `Invalid` on a connection without documents. [`Self::documents_cancel`] stops it:
    /// an error that follows a cancel request is `Cancelled`. Reads only: nothing a
    /// [`DocumentSession`] offers writes.
    async fn document_read<T, F, Fut>(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        read: F,
    ) -> AppResult<T>
    where
        F: Fn(Arc<dyn DocumentSession>) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let key = DocReads::key(workspace_id, obj);
        let ctl = Arc::new(DocReadCtl::default());
        self.doc_reads
            .lock()
            .entry(key.clone())
            .or_default()
            .reads
            .push(ctl.clone());
        let _end = EndDocRead {
            reads: &self.doc_reads,
            key: key.clone(),
            ctl: ctl.clone(),
        };
        // A cancel loop of earlier reads may still have a re-sent cancel in flight: wait
        // for it to land (at most `CANCEL_TIMEOUT`) so it cannot hit this read. A cancel
        // asked for this read meanwhile ends the wait.
        let deadline = Instant::now() + CANCEL_TIMEOUT;
        while self.doc_reads.cancelling(&key)
            && !ctl.cancel_requested.load(SeqCst)
            && Instant::now() < deadline
        {
            tokio::time::sleep(POLL).await;
        }
        let cancelled = || AppError::new(ErrorKind::Cancelled, "query cancelled");
        let (read, this) = (&read, &ctl);
        let result = self
            .on_browse_any(workspace_id, |browse| async move {
                let docs = browse.documents()?.clone();
                let canceller = docs.reads_canceller(obj);
                *this.canceller.lock().unwrap_or_else(|e| e.into_inner()) = Some(canceller);
                // Read after the canceller is known: a cancel from now on reaches the read.
                if this.cancel_requested.load(SeqCst) {
                    return Err(cancelled());
                }
                read(docs).await
            })
            .await;
        match result {
            Err(_) if ctl.cancel_requested.load(SeqCst) => Err(cancelled()),
            other => other,
        }
    }

    /// One page of the documents `q` selects in the collection or view `obj`: `limit`
    /// documents from `offset` (see [`DocumentSession::find_page`]). A first page (offset
    /// 0) that succeeded records `q` in the collection's recent queries
    /// ([`Self::record_document_query`]); a failed or cancelled one records nothing.
    pub async fn documents_page(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        q: &DocumentQuery,
        offset: u64,
        limit: u32,
        known_columns: &[String],
    ) -> AppResult<DocumentPage> {
        let page = self
            .document_read(workspace_id, obj, |docs| async move {
                docs.find_page(obj, q, offset, limit, known_columns).await
            })
            .await?;
        if offset == 0 {
            self.record_document_query(workspace_id, obj, q);
        }
        Ok(page)
    }

    /// How many documents `q` selects in `obj`, `exact_threshold` being the user's exact
    /// count threshold: an estimate without a filter, counted up to one past the
    /// threshold with one (see [`DocumentSession::count`]).
    pub async fn documents_count(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        q: &DocumentQuery,
        exact_threshold: u64,
    ) -> AppResult<RowCount> {
        self.document_read(workspace_id, obj, |docs| async move {
            docs.count(obj, q, exact_threshold).await
        })
        .await
    }

    /// Top-level field names of a sample of `obj`, `_id` first: the table view's first
    /// columns and the query bar's completion.
    pub async fn documents_fields(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
    ) -> AppResult<Vec<String>> {
        self.document_read(workspace_id, obj, |docs| async move {
            docs.sample_fields(obj).await
        })
        .await
    }

    /// The whole document of `obj` whose `_id` is `id` (canonical Extended JSON, as a
    /// page's `ids` gives it), written in `format`.
    pub async fn document_get(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        id: &str,
        format: DocFormat,
    ) -> AppResult<String> {
        self.document_read(workspace_id, obj, |docs| async move {
            docs.get_document(obj, id, format).await
        })
        .await
    }

    /// The structure of the collection or view `obj` (indexes, validation, options or view
    /// definition, statistics; see [`DocumentSession::collection_info`]). One of the
    /// collection's reads: [`Self::documents_cancel`] of `obj` stops it, so does closing
    /// the workspace (its session is closed).
    pub async fn collection_info(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
    ) -> AppResult<CollectionInfo> {
        self.document_read(workspace_id, obj, |docs| async move {
            docs.collection_info(obj).await
        })
        .await
    }

    /// How the server runs the page `documents_page(obj, q, offset, limit)` reads: the
    /// explain of that same `find` (see [`DocumentSession::explain`]). One of the
    /// collection's reads: [`Self::documents_cancel`] of `obj` stops it. Not recorded in the
    /// recent queries.
    pub async fn documents_explain(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        q: &DocumentQuery,
        offset: u64,
        limit: u32,
    ) -> AppResult<ExplainResult> {
        self.document_read(workspace_id, obj, |docs| async move {
            docs.explain(obj, q, offset, limit).await
        })
        .await
    }

    /// The statistics of `database`; `None` when the server refuses them to the account.
    /// [`Self::documents_cancel`] of [`database_scope`] stops it.
    pub async fn database_stats(
        &self,
        workspace_id: &str,
        database: &str,
    ) -> AppResult<Option<DbStats>> {
        let scope = database_scope(database);
        self.document_read(workspace_id, &scope, |docs| async move {
            docs.database_stats(database).await
        })
        .await
    }

    /// Cancels the document reads in flight on `obj` (pages, counts, samples, document
    /// loads, the structure): they reject with `Cancelled`. No-op when there is none. Same contract as
    /// [`Self::cancel`]: the reads are marked first (one that has not started will not),
    /// then the driver cancel is sent and re-sent until they returned ([`resend_cancel`]):
    /// `Ok(())` once they did; when one still runs at [`CANCEL_TIMEOUT`], the last
    /// canceller error if any, else Connection [`CANCEL_TIMED_OUT`]. Reads started after
    /// this call are not its targets.
    pub async fn documents_cancel(&self, workspace_id: &str, obj: &ObjectRef) -> AppResult<()> {
        let key = DocReads::key(workspace_id, obj);
        let (targets, group) = {
            let mut map = self.doc_reads.lock();
            let Some(scope) = map.get_mut(&key).filter(|s| !s.reads.is_empty()) else {
                return Ok(());
            };
            scope.cancel_loops += 1;
            let group = Arc::new(DocCancelGroup {
                left: AtomicUsize::new(scope.reads.len()),
                done: AtomicBool::new(false),
            });
            for read in &scope.reads {
                read.cancel_requested.store(true, SeqCst);
                read.waiters
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(group.clone());
            }
            (scope.reads.clone(), group)
        };
        let _end = EndDocCancel {
            reads: &self.doc_reads,
            key,
        };
        let targets = &targets;
        resend_cancel(&group.done, move || async move {
            // Usually one canceller for all (same collection, same session); a read that
            // runs on a rebuilt connection has its own.
            let mut sent = Ok(());
            for target in targets.iter().filter(|t| !t.finished.load(SeqCst)) {
                if let Some(canceller) = target.canceller()
                    && let Err(e) = canceller.cancel().await
                {
                    sent = Err(e);
                }
            }
            sent
        })
        .await
    }
}

// ---- end of document reads ----

impl SessionManager {
    /// Tables, views and columns of `schema` for completion and the palette, cached per
    /// `(workspace, schema)` for [`CATALOG_TTL`]; `refresh` bypasses and refills the cache.
    /// One fetch per key at a time: a miss that waited for another one's fetch is served
    /// from the cache it filled. Shared, not copied (thousands of tables).
    pub async fn catalog(
        &self,
        workspace_id: &str,
        schema: Option<&str>,
        refresh: bool,
    ) -> AppResult<Arc<Catalog>> {
        if !refresh && let Some(hit) = self.catalogs.get(workspace_id, schema) {
            return Ok(hit);
        }
        let flight = self.catalogs.flight(workspace_id, schema);
        let _fetching = flight.lock().await;
        if !refresh && let Some(hit) = self.catalogs.get(workspace_id, schema) {
            return Ok(hit);
        }
        // Taken before the fetch: a database switch in between discards the result.
        let generation = self.catalogs.generation(workspace_id);
        let browse = self.browse_any(workspace_id).await?;
        let fresh = Arc::new(browse.base().catalog(schema).await?);
        self.catalogs
            .put(workspace_id, schema, generation, fresh.clone(), || {
                self.state().workspaces.contains_key(workspace_id)
            });
        Ok(fresh)
    }

    /// Marks the workspace as switching database (`switching`), in the one state-lock step
    /// that also reads `applying` and `reconnecting`: `Invalid` ([`RECONNECT_DURING_COMMIT`])
    /// while a commit (rows or structure) runs, its browse connection must not be replaced
    /// under it; ([`RECONNECT_RUNNING`]) while the workspace reconnects; ([`SWITCH_RUNNING`])
    /// while another switch runs. The caller wraps it in an [`EndSwitch`] at once.
    fn begin_switch(&self, workspace_id: &str) -> AppResult<()> {
        let mut st = self.state();
        let ws = st
            .workspaces
            .get_mut(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        if ws.applying.is_some() {
            return Err(AppError::new(ErrorKind::Invalid, RECONNECT_DURING_COMMIT));
        }
        if ws.reconnecting {
            return Err(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING));
        }
        if ws.switching {
            return Err(AppError::new(ErrorKind::Invalid, SWITCH_RUNNING));
        }
        ws.switching = true;
        Ok(())
    }

    /// Functions and procedures of `schema` (every user schema when `None` on PostgreSQL).
    pub async fn routines_list(
        &self,
        workspace_id: &str,
        schema: Option<&str>,
    ) -> AppResult<Vec<DbRoutine>> {
        self.browse(workspace_id).await?.list_routines(schema).await
    }

    /// Databases the connection can switch to (MySQL: the schemas, SQLite: attached).
    pub async fn databases_list(&self, workspace_id: &str) -> AppResult<Vec<String>> {
        self.browse_any(workspace_id)
            .await?
            .base()
            .list_databases()
            .await
    }

    /// Where `Capabilities::database_switch` is on (PostgreSQL, SQL Server): moves the
    /// workspace's browse connection to `database` (same host, user, TLS, secrets
    /// already held by the workspace, same SSH tunnel). SQL
    /// sessions opened from now on use it too; the ones already open keep their
    /// connection and database, except board sessions, which are closed (a board follows
    /// the workspace's database). The workspace's cached catalogs are dropped.
    ///
    /// MySQL / MariaDB / SQLite have no such switch (they change schema, as before):
    /// Invalid. A database that does not exist is NotFound and nothing changes.
    ///
    /// The rule for what runs on the browse connection meanwhile (#542): a switch and a
    /// commit never overlap, and a read is answered only from the database it started on.
    /// So the switch is refused with `Invalid` while a commit runs
    /// ([`RECONNECT_DURING_COMMIT`]), while the workspace reconnects ([`RECONNECT_RUNNING`])
    /// or switches already ([`SWITCH_RUNNING`]); from its start until it returns, commits
    /// (rows or structure) and reconnects are refused ([`SWITCH_RUNNING`]). It does not wait
    /// for reads: the old connection is closed (its statement cancelled, within
    /// [`CLOSE_TIMEOUT`]), and a read that was in flight on it is dropped, never run again
    /// on the new database ([`DATABASE_CHANGED_DURING_READ`]).
    pub async fn switch_database(
        &self,
        workspace_id: &str,
        database: &str,
    ) -> AppResult<WorkspaceInfo> {
        let mut r = self.reconnect_material(workspace_id)?;
        if !driver::capabilities(r.config.kind).database_switch {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "this connection does not switch database; use the schema instead",
            ));
        }
        if database.trim().is_empty() {
            return Err(AppError::new(ErrorKind::Invalid, "database name is empty"));
        }
        self.begin_switch(workspace_id)?;
        let _end = EndSwitch {
            mgr: self,
            workspace_id,
        };
        self.unbind_stale_keyring(&mut r).await?;
        // The slot lock also serializes the switch with browse rebuilds.
        let mut current = r.slot.lock().await;
        let tunnel = if ssh_of(&r.config).is_some() {
            Some(
                self.revive_tunnel(
                    workspace_id,
                    &r.config,
                    &mut current,
                    r.ssh_secret,
                    &r.traffic,
                )
                .await?,
            )
        } else {
            None
        };
        let password = self.resolve_password(&r.config, r.password).await?;
        let mut cfg = r.config.clone();
        cfg.database = Some(database.to_string());
        let fresh = connect(
            self.flags,
            &cfg,
            password,
            tunnel.as_ref(),
            Some(&r.traffic),
        )
        .await?;
        // No commit can have started since `begin_switch` (`take_commit_slot` refuses it).
        let tunnel_used = tunnel.is_some();
        let mut recorded = fresh.base().tls_state();
        let swapped = {
            let mut st = self.state();
            st.workspaces.get_mut(workspace_id).map(|ws| {
                ws.browse_tunnel = tunnel;
                ws.browse_lost = false;
                // The query sessions opened before the switch stay (#641): the state shown
                // is the weakest since the open or the last Reconnect.
                ws.tls = ws.tls.weakest(recorded);
                recorded = ws.tls;
                ws.database = Some(database.to_string());
                // Reads in flight on the old connection are dropped from now on.
                ws.database_epoch += 1;
                // Table metadata is keyed by (schema, name) only: another database's
                // `public.users` must not reuse this one's columns and row key.
                ws.table_info.clear();
                ws.table_info_gen += 1;
                (
                    std::mem::replace(&mut ws.browse, fresh.clone()),
                    ws.config.id.clone(),
                )
            })
        };
        drop(current);
        let Some((old, connection_id)) = swapped else {
            // The workspace was closed while we were connecting.
            let _ = close_bounded(fresh).await;
            return Err(workspace_not_found(workspace_id));
        };
        // Board sessions follow the workspace's database (spec M3): closed, reopened by
        // the board on the new one.
        let security = SessionSecurity {
            tls: recorded,
            ssh_tunnel: tunnel_used,
        };
        let boards = board_sessions::take(&mut self.state(), workspace_id);
        self.catalogs.invalidate(workspace_id);
        let _ = close_bounded(old).await;
        board_sessions::shut_down(boards).await;
        Ok(WorkspaceInfo {
            workspace_id: workspace_id.to_string(),
            connection_id,
            dialect: fresh.sql().ok().map(|s| s.dialect()),
            capabilities: workspace_capabilities(&r.config),
            server_version: fresh.base().server_version(),
            database: Some(database.to_string()),
            security,
            target: store::target_id(&r.config),
        })
    }
}

// ---- Users and privileges (plan 2026-12-08-tablemax-user-management-01, Task 4): the reads
// of `driver::accounts` on the browse connection, beside the catalog reads above.

use crate::driver::accounts::{self, AccountDetail, AccountList, AccountRef};

/// `users_list` / `user_detail` on an engine whose accounts are not read: every one but
/// PostgreSQL, MySQL and MariaDB (SQLite has its own text, [`accounts::NO_USERS`]).
pub const USERS_NOT_SUPPORTED: &str = "users and privileges are not available on this connection";
/// `user_detail` for an account name or host with a NUL character, which no engine allows.
pub const ACCOUNT_NUL: &str = "an account name or host cannot contain a NUL character";
/// `user_detail` for an account name or host longer than [`MAX_ACCOUNT_CHARS`].
pub const ACCOUNT_TOO_LONG: &str = "an account name or host is too long";
/// The longest account name or host `user_detail` passes on, in characters: above every
/// engine's own limit (PostgreSQL 63 bytes; MySQL 32 and 255; MariaDB 128 and 255).
pub const MAX_ACCOUNT_CHARS: usize = 1024;
/// `ConnectionLost`: the browse connection a users read ran on stopped being the
/// workspace's while it ran (the workspace was closed, reconnected in place or switched to
/// another database, or another call rebuilt its lost connection). The answer read on it
/// is dropped, and the read is not run again on the connection that took its place.
pub const USERS_CONNECTION_CHANGED: &str =
    "the connection changed while the accounts were read: read them again";

/// The engines whose accounts the backend reads (spec C1: decided by the workspace's
/// engine, not by `Capabilities::users`, which stays off until the dialog ships). An
/// allowlist: any other engine, and any engine added later, is refused until listed here.
fn users_readable(kind: DriverKind) -> AppResult<()> {
    match kind {
        DriverKind::Postgres | DriverKind::MySql | DriverKind::MariaDb | DriverKind::SqlServer => {
            Ok(())
        }
        DriverKind::Sqlite => Err(AppError::new(ErrorKind::Invalid, accounts::NO_USERS)),
        _ => Err(AppError::new(ErrorKind::Invalid, USERS_NOT_SUPPORTED)),
    }
}

/// What `user_detail` sends on must be a name some engine could hold: no NUL, at most
/// [`MAX_ACCOUNT_CHARS`] characters for the name and for the host. The refusals never
/// repeat the name. Anything else (quotes, `%`, spaces, newlines, any script) is passed to
/// the driver, which only ever binds it as a parameter.
fn check_account(a: &AccountRef) -> AppResult<()> {
    let parts = || std::iter::once(a.name.as_str()).chain(a.host.as_deref());
    if parts().any(|p| p.contains('\0')) {
        return Err(AppError::new(ErrorKind::Invalid, ACCOUNT_NUL));
    }
    if parts().any(|p| p.chars().nth(MAX_ACCOUNT_CHARS).is_some()) {
        return Err(AppError::new(ErrorKind::Invalid, ACCOUNT_TOO_LONG));
    }
    Ok(())
}

/// One `users_list` or `user_detail` in flight, for [`SessionManager::users_cancel`].
#[derive(Default)]
struct UsersRead {
    slot: Mutex<UsersReadSlot>,
    /// The read returned.
    finished: AtomicBool,
}

#[derive(Default)]
struct UsersReadSlot {
    cancel_requested: bool,
    /// The cancel of the statement the read runs or waits to run: the driver's own
    /// (`Session::query_cancellable`), armed only while that statement holds the connection
    /// alone. The statements of a read run one after the other.
    statement: Option<StatementCancel>,
}

impl UsersRead {
    fn slot(&self) -> MutexGuard<'_, UsersReadSlot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Before a statement: it becomes the one a cancel reaches, and it does not start when
    /// the read was cancelled already (the driver refuses to arm a requested cancel).
    fn enter(&self, cancel: &StatementCancel) {
        let mut slot = self.slot();
        if slot.cancel_requested {
            cancel.request();
        }
        slot.statement = Some(cancel.clone());
    }

    /// From now on no statement of the read starts, and the one waiting for the connection
    /// will not.
    fn request_cancel(&self) {
        let mut slot = self.slot();
        slot.cancel_requested = true;
        if let Some(statement) = &slot.statement {
            statement.request();
        }
    }

    /// Whether a statement of the read runs on the connection now (armed), as opposed to
    /// waiting for it.
    fn holds_connection(&self) -> bool {
        self.slot()
            .statement
            .as_ref()
            .is_some_and(StatementCancel::is_armed)
    }

    /// Interrupts the statement of the read while it holds the connection; nothing is sent
    /// otherwise, so nothing else on the connection is ever hit.
    async fn send_cancel(&self) -> AppResult<()> {
        let statement = self.slot().statement.clone();
        match statement {
            Some(statement) => statement.send().await.map(|_| ()),
            None => Ok(()),
        }
    }
}

/// The read's own statements only: what [`AccountReads::canceller`] hands out.
#[async_trait::async_trait]
impl Canceller for UsersRead {
    async fn cancel(&self) -> AppResult<()> {
        self.request_cancel();
        self.send_cancel().await
    }
}

/// Forgets the statement of a read once it returned (or was dropped).
struct LeaveStatement<'a>(&'a UsersRead);

impl Drop for LeaveStatement<'_> {
    fn drop(&mut self) {
        self.0.slot().statement = None;
    }
}

/// The users reads in flight, by workspace.
#[derive(Default)]
struct UsersReads(Mutex<HashMap<String, Vec<Arc<UsersRead>>>>);

impl UsersReads {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Vec<Arc<UsersRead>>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn of(&self, workspace_id: &str) -> Vec<Arc<UsersRead>> {
        self.lock().get(workspace_id).cloned().unwrap_or_default()
    }
}

/// Installs a users read in its workspace while it runs; marks it finished and removes it
/// when it ends (returned, failed, panicked or dropped).
struct EndUsersRead<'a> {
    reads: &'a UsersReads,
    workspace_id: &'a str,
    read: Arc<UsersRead>,
}

impl<'a> EndUsersRead<'a> {
    fn begin(reads: &'a UsersReads, workspace_id: &'a str) -> Self {
        let read = Arc::new(UsersRead::default());
        reads
            .lock()
            .entry(workspace_id.to_string())
            .or_default()
            .push(read.clone());
        EndUsersRead {
            reads,
            workspace_id,
            read,
        }
    }
}

impl Drop for EndUsersRead<'_> {
    fn drop(&mut self) {
        self.read.finished.store(true, SeqCst);
        let mut map = self.reads.lock();
        if let Some(list) = map.get_mut(self.workspace_id) {
            list.retain(|r| !Arc::ptr_eq(r, &self.read));
            if list.is_empty() {
                map.remove(self.workspace_id);
            }
        }
    }
}

fn not_an_account_read() -> AppError {
    AppError::new(ErrorKind::Invalid, "not a read of the account catalogs")
}

/// The browse connection as `driver::accounts` sees it during one users read. It passes on
/// only the statements of the engine's `ALL_SQL` (each one a read that names no password
/// or hash, tested in `accounts`), always through `query_cancellable` with the cancel the
/// read's [`UsersRead`] reaches, plus the dialect and the server version. Everything else
/// (writes, other reads, the session's canceller, closing) is refused or kept to the read,
/// before it reaches the connection: whatever a driver of `accounts` does, these commands
/// can send nothing else.
struct AccountReads {
    browse: Arc<dyn Session>,
    read: Arc<UsersRead>,
}

impl AccountReads {
    fn listed(&self, sql: &str) -> bool {
        let all: &[&str] = match self.browse.dialect() {
            Dialect::Postgres => accounts::postgres::ALL_SQL,
            Dialect::MySql => accounts::mysql::ALL_SQL,
            Dialect::SqlServer => accounts::sqlserver::ALL_SQL,
            _ => &[],
        };
        all.contains(&sql)
    }
}

#[async_trait::async_trait]
impl SessionBase for AccountReads {
    fn server_version(&self) -> String {
        self.browse.server_version()
    }
    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        Err(not_an_account_read())
    }
    async fn list_objects(&self, _schema: Option<&str>) -> AppResult<Vec<driver::DbObject>> {
        Err(not_an_account_read())
    }
    async fn count_rows(&self, _obj: &ObjectRef, _exact_threshold: u64) -> AppResult<RowCount> {
        Err(not_an_account_read())
    }
    /// This read's statements, never the connection's other work.
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.read.clone()
    }
    async fn close(&self) -> AppResult<()> {
        Err(not_an_account_read())
    }
    fn is_lost(&self) -> bool {
        self.browse.is_lost()
    }
    async fn catalog(&self, _schema: Option<&str>) -> AppResult<Catalog> {
        Err(not_an_account_read())
    }
    async fn list_databases(&self) -> AppResult<Vec<String>> {
        Err(not_an_account_read())
    }
}

#[async_trait::async_trait]
impl Session for AccountReads {
    fn dialect(&self) -> Dialect {
        self.browse.dialect()
    }
    /// Cancellable as well.
    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.query_cancellable(stmt, &StatementCancel::default())
            .await
    }
    async fn query_full(&self, _stmt: &Statement) -> AppResult<ResultSet> {
        Err(not_an_account_read())
    }
    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        if !self.listed(&stmt.sql) {
            return Err(not_an_account_read());
        }
        self.read.enter(cancel);
        let _leave = LeaveStatement(&self.read);
        self.browse.query_cancellable(stmt, cancel).await
    }
    async fn apply(&self, _stmts: &[Statement], _expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        Err(not_an_account_read())
    }
    async fn table_info(&self, _obj: &ObjectRef) -> AppResult<TableInfo> {
        Err(not_an_account_read())
    }
    async fn table_ddl(&self, _obj: &ObjectRef) -> AppResult<String> {
        Err(not_an_account_read())
    }
    async fn execute(&self, _sql: &str) -> AppResult<StatementOutcome> {
        Err(not_an_account_read())
    }
    async fn list_routines(&self, _schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        Err(not_an_account_read())
    }
    async fn backslash_escapes(&self) -> bool {
        self.browse.backslash_escapes().await
    }
}

/// Users and privileges (spec part B, U5): reads of the server's accounts on the workspace's
/// browse connection, like the metadata, without a connection of their own.
///
/// - Refused with `Invalid` by the workspace's engine before the connection is used at all
///   ([`users_readable`]): SQLite ([`accounts::NO_USERS`]), and every engine but PostgreSQL,
///   MySQL, MariaDB and SQL Server ([`USERS_NOT_SUPPORTED`]), documents and keys included.
/// - Read only: the driver sees the connection through [`AccountReads`], which sends the
///   statements of its engine's `ALL_SQL` and nothing else. An account reaches SQL only as
///   bound parameters (inside the driver); an impossible one is refused first
///   ([`check_account`]).
/// - Bounded: each call of the driver has its time limit (30 s for all its statements, then
///   the statement running is interrupted). Each statement takes the connection alone while
///   it runs (a commit, a page or a count in progress ends first), and is interrupted only
///   by its own cancel ([`Self::users_cancel`], the driver's limit): never by the session's
///   canceller, which would hit whatever else runs on the connection.
/// - Like [`Self::on_browse`], a read that fails because its connection is lost marks it
///   lost and runs once more on the rebuilt connection; after a real loss nothing of a
///   commit on that connection is left to break. A read whose connection stopped being the
///   workspace's while it ran (closed with the workspace, reconnected in place, switched to
///   another database, rebuilt by another call) ends with `ConnectionLost`
///   ([`USERS_CONNECTION_CHANGED`]), or `Cancelled` when that is how it ended: its answer
///   belongs to a connection that is gone, and the read is not moved to the new one.
impl SessionManager {
    /// The accounts and roles of the server (`accounts::list_accounts`).
    pub async fn users_list(&self, workspace_id: &str) -> AppResult<AccountList> {
        self.users_engine(workspace_id)?;
        self.on_browse_accounts(workspace_id, |s| async move {
            accounts::list_accounts(&s).await
        })
        .await
    }

    /// Attributes, role memberships and privileges of `account`
    /// (`accounts::account_detail`); `NotFound` when the server does not show it.
    pub async fn user_detail(
        &self,
        workspace_id: &str,
        account: &AccountRef,
    ) -> AppResult<AccountDetail> {
        self.users_engine(workspace_id)?;
        check_account(account)?;
        self.on_browse_accounts(workspace_id, |s| async move {
            accounts::account_detail(&s, account).await
        })
        .await
    }

    /// Stops the users reads of the workspace in flight: they end with `Cancelled`. The
    /// statement a read runs is interrupted by its own cancel, armed by the driver only
    /// while it holds the browse connection alone, so a page, count or commit of the same
    /// connection is never hit; one still waiting behind them does not start. Re-sent every
    /// [`CANCEL_RESEND_INTERVAL`] until the reads return, for at most [`CANCEL_TIMEOUT`]. `Ok`
    /// also when one still runs then (e.g. still queued behind a commit: the cancel is
    /// recorded, it stops once it gets the connection, #605), and when none runs: a read that starts afterwards is not
    /// stopped. `NotFound` for a workspace that is not open.
    pub async fn users_cancel(&self, workspace_id: &str) -> AppResult<()> {
        if !self.state().workspaces.contains_key(workspace_id) {
            return Err(workspace_not_found(workspace_id));
        }
        let reads = self.users_reads.of(workspace_id);
        for read in &reads {
            read.request_cancel();
        }
        let loops = reads.iter().map(|read| {
            resend_cancel(
                &read.finished,
                move || async move { read.send_cancel().await },
            )
        });
        let outcomes = futures_util::future::join_all(loops).await;
        // At the deadline a read may still be queued behind a long commit: the cancel is
        // recorded (`request_cancel`), the read stops by itself when it gets the
        // connection and never starts its statement. That is not a failure of the cancel
        // (#605): `Ok`, as when the reads had returned. A statement that holds the
        // connection and ignored the cancel is still an error.
        for (read, outcome) in reads.iter().zip(outcomes) {
            if let Err(e) = outcome
                && read.holds_connection()
            {
                return Err(e);
            }
        }
        Ok(())
    }

    /// Users reads of the workspace in flight (tests).
    #[doc(hidden)]
    pub fn users_reads_running(&self, workspace_id: &str) -> usize {
        self.users_reads.of(workspace_id).len()
    }

    /// `Invalid` unless the workspace's engine is one whose accounts are read; from the
    /// workspace's config, without touching its connection.
    fn users_engine(&self, workspace_id: &str) -> AppResult<()> {
        let kind = self
            .state()
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?
            .config
            .kind;
        users_readable(kind)
    }

    /// Whether `browse` is still the workspace's browse connection, with no reconnect in
    /// progress.
    fn still_browse(&self, workspace_id: &str, browse: &dyn Session) -> bool {
        let browse: &dyn SessionBase = browse;
        self.state()
            .workspaces
            .get(workspace_id)
            .is_some_and(|ws| !ws.reconnecting && std::ptr::addr_eq(ws.browse.base(), browse))
    }

    /// The database epoch and the target of the workspace, for [`Self::users_still_on`].
    fn users_place(&self, workspace_id: &str) -> AppResult<(u64, String)> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok((ws.database_epoch, store::target_id(&ws.config)))
    }

    /// `ConnectionLost` ([`USERS_CONNECTION_CHANGED`]) unless the workspace is still on the
    /// database and the target of `place` (the same rule as a grid commit's
    /// [`Workspace::check_tab_place`], with the epoch rather than the name).
    fn users_still_on(&self, workspace_id: &str, place: &(u64, String)) -> AppResult<()> {
        let now = self.users_place(workspace_id).ok();
        if now.as_ref() == Some(place) {
            return Ok(());
        }
        Err(AppError::new(
            ErrorKind::ConnectionLost,
            USERS_CONNECTION_CHANGED,
        ))
    }

    /// Runs `read` (a function of `driver::accounts`) on the browse connection seen through
    /// [`AccountReads`], with the rules of the block's docs.
    async fn on_browse_accounts<T, F, Fut>(&self, workspace_id: &str, read: F) -> AppResult<T>
    where
        F: Fn(AccountReads) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        let end = EndUsersRead::begin(&self.users_reads, workspace_id);
        // Where the read starts: the database (its epoch) and the server account (#605). The
        // retry runs only while the workspace is still there.
        let place = self.users_place(workspace_id)?;
        let mut again = false;
        loop {
            if again {
                self.users_still_on(workspace_id, &place)?;
            }
            let browse = self.browse(workspace_id).await?;
            if again {
                // The rebuilt connection is the workspace's now: it must be the same
                // database and server as the first attempt's (a switch or a reconnect to
                // another target may have landed while it was rebuilt).
                self.users_still_on(workspace_id, &place)?;
            }
            let out = read(AccountReads {
                browse: browse.clone(),
                read: end.read.clone(),
            })
            .await;
            if !self.still_browse(workspace_id, browse.as_ref()) {
                return match out {
                    Err(e) if e.kind == ErrorKind::Cancelled => Err(e),
                    _ => Err(AppError::new(
                        ErrorKind::ConnectionLost,
                        USERS_CONNECTION_CHANGED,
                    )),
                };
            }
            match out {
                Err(e) if e.kind == ErrorKind::ConnectionLost => {
                    self.mark_browse_lost(workspace_id, browse.as_ref());
                    if again {
                        return Err(e);
                    }
                    again = true;
                }
                other => return other,
            }
        }
    }
}

// ---- end of users and privileges ----

/// Windows own their workspaces (see the module note).
impl SessionManager {
    /// Holds the connection for a workspace `owner` is about to open, unless another
    /// window holds it. One lock for the check and the claim.
    fn claim_connection(&self, connection_id: &str, owner: &str) -> AppResult<Opening<'_>> {
        let mut st = self.state();
        if st.held_elsewhere(connection_id, owner) {
            return Err(AppError::new(
                ErrorKind::OpenInOtherWindow,
                OPEN_IN_OTHER_WINDOW,
            ));
        }
        st.claims += 1;
        let claim = st.claims;
        st.opening.insert(
            claim,
            Claim {
                connection_id: connection_id.to_string(),
                owner: owner.to_string(),
                cancel: tokio::sync::watch::channel(false).0,
            },
        );
        Ok(Opening { mgr: self, claim })
    }

    /// Cancels the opens of `connection_id` that the window `owner` has in flight (#608):
    /// each stops where it is and ends with `Cancelled` ([`OPEN_CANCELLED`]), leaving nothing
    /// open: an SSH tunnel being opened or already open is closed, a connection being made is
    /// dropped (its socket closed, its relay listener with it), one already made is closed.
    /// Does not wait for them. An open of another window is never touched; nothing in flight
    /// is a no-op, and so is a workspace already open (its open was over).
    pub fn cancel_open(&self, owner: &str, connection_id: &str) {
        let st = self.state();
        for claim in st.opening.values() {
            if claim.owner == owner && claim.connection_id == connection_id {
                claim.cancel.send_replace(true);
            }
        }
    }

    /// The window (label) that holds the connection: one of its workspaces is open there,
    /// or is being opened there. `None` when no window does.
    pub fn owner_of_connection(&self, connection_id: &str) -> Option<String> {
        self.state()
            .owner_of_connection(connection_id)
            .map(str::to_string)
    }

    /// The open workspaces and SQL sessions a call names: those whose id is a string of
    /// `args`, at any depth, as the window guard reads them (`window_guard::any_string`;
    /// it already refused another window's ids). Kept by `ipc_boundary` for
    /// [`Self::quarantine`] in case the command panics: bounded by what is open, whatever
    /// the size of `args`, and read without holding the state lock.
    pub fn ids_named(&self, args: &serde_json::Value) -> Vec<String> {
        let open: HashSet<String> = {
            let st = self.state();
            st.workspaces.keys().chain(st.sessions.keys()).cloned().collect()
        };
        let Some(longest) = open.iter().map(String::len).max() else {
            return Vec::new();
        };
        let mut named = HashSet::new();
        crate::window_guard::any_string(args, |text| {
            if text.len() <= longest
                && let Some(id) = open.get(text)
            {
                named.insert(id.clone());
            }
            false
        });
        named.into_iter().collect()
    }

    /// After a command panicked (`ipc_boundary`): what it was working on may be left
    /// half-changed (a driver connection in the middle of a reply, a statement whose outcome
    /// is unknown), and nothing of it is trusted again. Of `named` ([`Self::ids_named`]),
    /// every workspace still open gets its browse connection marked lost (the next read
    /// rebuilds it, as after a lost connection), and every SQL session still open is marked
    /// lost at once (every later call on it but a close, a cancel included, is
    /// `ConnectionLost`, [`SESSION_QUARANTINED`]; the page then opens a new one) and is
    /// closed by the returned future (cancel, then close, each bounded), which the caller
    /// runs off the answer path.
    pub fn quarantine(&self, named: &[String]) -> impl Future<Output = ()> + Send + 'static {
        let lost: Vec<Arc<SqlSession>> = {
            let mut st = self.state();
            for id in named {
                if let Some(ws) = st.workspaces.get_mut(id) {
                    ws.browse_lost = true;
                }
            }
            named.iter().filter_map(|id| st.sessions.get(id).cloned()).collect()
        };
        for entry in &lost {
            entry.lost.store(true, SeqCst);
        }
        board_sessions::shut_down(lost)
    }

    /// Every id the window `label` must not use: the open workspaces of the other windows,
    /// their SQL sessions (a query tab's, a diagram's, a board's, a process list's: every
    /// dedicated session registered in the manager follows its workspace) and their running
    /// transfer jobs. Empty while one window holds everything. The workspaces and sessions
    /// are read under one lock; the jobs, kept by `Transfers`, right before it.
    pub fn ids_of_other_windows(&self, label: &str) -> HashSet<String> {
        let jobs = self.transfers.job_workspaces();
        let st = self.state();
        let mut ids: HashSet<String> = st
            .workspaces
            .keys()
            .filter(|id| st.is_foreign(id, label))
            .cloned()
            .collect();
        ids.extend(
            st.sessions
                .iter()
                .filter(|(_, s)| st.is_foreign(&s.workspace_id, label))
                .map(|(id, _)| id.clone()),
        );
        ids.extend(
            jobs.into_iter()
                .filter(|(_, workspace_id)| st.is_foreign(workspace_id, label))
                .map(|(job_id, _)| job_id),
        );
        ids
    }

    /// Closes everything the window `label` holds: called when that window is destroyed,
    /// and when its page loads (a reloaded page knows none of the workspaces the previous
    /// one opened: `lib.rs` `page_started` in two halves, then `window_ready`). Its workspaces leave the map at once, all under one lock, and the
    /// connections it is still opening are closed as soon as they are open
    /// ([`Opening::settle`]); then each workspace is closed like [`Self::close_workspace`]
    /// (transfers, SQL sessions, browse connection, tunnel, each within its bounds), all
    /// at the same time. No workspace of another window is touched. Every close is
    /// attempted; the first error is returned. A label that owns nothing is `Ok`.
    pub async fn close_owned_by(&self, label: &str) -> AppResult<()> {
        let taken = self.take_owned_by(label);
        self.close_taken_window(taken).await
    }

    /// The first half of [`Self::close_owned_by`], synchronous: the window's workspaces
    /// leave the map and its opens in flight lose their claim, at once, so that whatever
    /// opens for that label from now on is not touched by the close. Used where the take
    /// must happen before anything else can run (`lib.rs`: a new page started in the
    /// window, before its scripts). Closed by [`Self::close_taken_window`].
    pub fn take_owned_by(&self, label: &str) -> TakenWindow {
        let mut guard = self.state();
        let st = &mut *guard;
        st.opening.retain(|_, c| c.owner != label);
        let ids: Vec<String> = st
            .workspaces
            .keys()
            .filter(|id| st.owner_of(id) == Some(label))
            .cloned()
            .collect();
        TakenWindow(
            ids.into_iter()
                .filter_map(|id| {
                    let (ws, sessions) = st.take_workspace(&id)?;
                    Some((id, ws, sessions))
                })
                .collect(),
        )
    }

    /// The second half of [`Self::close_owned_by`]: closes what [`Self::take_owned_by`]
    /// took, as `close_owned_by` does.
    pub async fn close_taken_window(&self, taken: TakenWindow) -> AppResult<()> {
        self.close_all(taken.0).await
    }

    /// Closes the taken workspaces at the same time; the first error.
    fn close_all(&self, mut taken: Vec<TakenWorkspace>) -> Closing<'_> {
        Box::pin(async move {
            let Some((id, ws, sessions)) = taken.pop() else {
                return Ok(());
            };
            let (one, others) =
                tokio::join!(self.close_taken(&id, ws, sessions), self.close_all(taken));
            one.and(others)
        })
    }
}

/// A workspace taken out of the map: its id, itself and its SQL sessions.
type TakenWorkspace = (String, Workspace, Vec<Arc<SqlSession>>);

/// The workspaces of a window taken out of the manager ([`SessionManager::take_owned_by`]),
/// to close ([`SessionManager::close_taken_window`]).
#[must_use = "taken workspaces are closed with close_taken_window"]
pub struct TakenWindow(Vec<TakenWorkspace>);

impl TakenWindow {
    /// The window held nothing.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
/// The close of several workspaces ([`SessionManager::close_all`]).
type Closing<'a> = std::pin::Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'a>>;

// ---- Structure editing (plan 2026-12-08-tablemax-structure-editing-01: Task 7 below,
// Task 11 adds the table actions after it).

/// `structure_apply` whose preview, planned on the structure as it is now, is not the one
/// the call says was approved (another statement, another note, no longer all or nothing):
/// the table or the session changed since it was shown. Nothing ran.
pub const STRUCTURE_CHANGED: &str = ddl::STRUCTURE_CHANGED;
/// A `structure_apply` that does not say which preview was approved (#560 gate 3).
pub const STRUCTURE_APPROVAL_MISSING: &str =
    "a structure commit must carry the statements that were approved";
/// `structure_apply` whose connection failed while its statements ran: the commit is
/// neither known applied nor known failed.
pub const STRUCTURE_OUTCOME_UNKNOWN: &str = "the connection was lost during the structure commit: \
     the structure may or may not have changed, reload the table to check";

/// Forgets what the workspace cached about the tables of a structure commit (their
/// metadata, the completion catalogs) when the attempt ends, however it ends: applied,
/// refused, failed, cancelled, outcome unknown, panic or drop.
struct ForgetStructure<'a> {
    mgr: &'a SessionManager,
    workspace_id: &'a str,
    /// The table, and the name a `RenameTable` gives it.
    objects: Vec<ObjectRef>,
    /// A `CASCADE` reached tables nobody named: every cached table of the workspace goes.
    all: bool,
}

impl Drop for ForgetStructure<'_> {
    fn drop(&mut self) {
        for obj in &self.objects {
            self.mgr.invalidate_table_info(self.workspace_id, obj);
        }
        if self.all
            && let Some(ws) = self.mgr.state().workspaces.get_mut(self.workspace_id)
        {
            ws.table_info.clear();
            ws.table_info_gen += 1;
        }
        self.mgr.catalogs.invalidate(self.workspace_id);
        // Closed meanwhile: `close_workspace` forgot its catalogs before this commit ended,
        // and the invalidation above made an entry for it again. (Checked after, not
        // before: a close between a check and the invalidation would leave the entry.)
        if !self.mgr.state().workspaces.contains_key(self.workspace_id) {
            self.mgr.catalogs.forget(self.workspace_id);
        }
    }
}

/// The plan of `ops` on the table as `session` reads it now: the one path of the preview
/// and of the commit, so the SQL shown is written by the code that writes the SQL run.
/// `ops` go to [`ddl::plan`] as they came off the wire (a typed type or default is checked
/// and written byte for byte: nothing here trims or rewrites one). A context of another
/// dialect than the session's is refused ([`ddl::not_available`]).
async fn plan_structure(
    session: &dyn Session,
    obj: &ObjectRef,
    ops: &[AlterOp],
) -> AppResult<(DdlContext, DdlPlan)> {
    plan_ddl(session, obj, DdlRequest::Alter(ops)).await
}

/// What a structure commit asks for: changes of the Structure and Index views, or a table
/// action of the sidebar.
#[derive(Clone, Copy)]
enum DdlRequest<'a> {
    Alter(&'a [AlterOp]),
    Action(&'a ddl::TableAction),
}

/// [`plan_structure`] for either request: the context read now, then the one generator of
/// the request (`ddl::plan` or `ddl::table_action::plan_table_action`).
async fn plan_ddl(
    session: &dyn Session,
    obj: &ObjectRef,
    request: DdlRequest<'_>,
) -> AppResult<(DdlContext, DdlPlan)> {
    let ctx = session.ddl_context(obj).await?;
    if ctx.dialect.dialect() != session.dialect() {
        return Err(ddl::not_available());
    }
    let plan = match request {
        DdlRequest::Alter(ops) => ddl::plan(&ctx, ops)?,
        DdlRequest::Action(action) => ddl::table_action::plan_table_action(&ctx, action)?,
    };
    Ok((ctx, plan))
}

/// The table identity a [`DdlRun`] holds the commit to.
enum Identity<'a> {
    /// A structure commit: the table is read again, nothing to compare.
    Unchecked,
    /// A table action: the tab's identity, `None` when it sent none (refused).
    Required(Option<&'a str>),
}

/// One structure commit for [`SessionManager::run_ddl`].
struct DdlRun<'a> {
    request: DdlRequest<'a>,
    /// How many writes the safe-mode guard counts (one per change, one per table action).
    writes: usize,
    confirmed: bool,
    approved: Option<&'a StructurePreview>,
    /// Where the table tab was opened: database (#725) and target (#768).
    tab: &'a TabPlace,
    /// The table's identity as the tab read it (#791, #790: it carries the server's): required
    /// by a table action, which refuses a table that is not that one and a connection that
    /// reaches another server (`None` is then refused, [`TABLE_NOT_IDENTIFIED`]). Structure
    /// commits re-read the table and name none.
    identity: Identity<'a>,
    /// The tables whose cached metadata goes after the attempt.
    forget: Vec<ObjectRef>,
    /// Forget every cached table of the workspace (a `CASCADE` table action).
    forget_all: bool,
    /// The message of an outcome left open by a failed connection.
    unknown: &'static str,
    /// The refusal of a call without the approved preview it must carry.
    approval_missing: &'static str,
}

/// `table_action_apply` without the preview the user confirmed in the dialog: a truncate or
/// a drop always runs the SQL that was shown, whatever the safe mode.
pub const TABLE_ACTION_APPROVAL_MISSING: &str =
    "a table action must carry the statements that were approved";
/// `table_action_apply` whose statement a cancel interrupted while the link stayed good
/// (MySQL / MariaDB `TRUNCATE`): the table may or may not have been emptied.
pub const TABLE_ACTION_INTERRUPTED: &str = ddl::TRUNCATE_INTERRUPTED;
/// `table_action_apply` interrupted by a failed connection while its statement ran: the
/// table is neither known unchanged nor known truncated or dropped.
pub const TABLE_ACTION_OUTCOME_UNKNOWN: &str = "the connection failed while the table was \
     being truncated or dropped: it may or may not have changed, reload it to check";

impl SessionManager {
    /// The exact SQL a structure commit of `ops` would run now: the table is read from the
    /// database through the browse connection (`Session::ddl_context`, never the
    /// `table_info` cache) and planned by `ddl::plan`. Nothing is executed and nothing is
    /// confirmed: a preview only reads. `Invalid` "change <index>: …" (0-based, in `ops`)
    /// for the first change that does not apply, `Invalid` for the whole list ("nothing to
    /// change", a view) or where the connection does not edit structure. `database`: the
    /// one the table tab was opened on; `Invalid` ([`TAB_ON_OTHER_DATABASE`]) when the
    /// workspace is on another one, before anything is read (see
    /// [`Self::structure_apply_on`]).
    pub async fn structure_preview_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        ops: &[AlterOp],
    ) -> AppResult<StructurePreview> {
        let epoch = self.epoch_on(workspace_id, tab)?;
        let (_, plan) = self
            .on_browse_at(workspace_id, epoch, |b| async move {
                plan_structure(b.as_ref(), obj, ops).await
            })
            .await?;
        Ok(plan.preview())
    }

    /// Tests: [`Self::structure_preview_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn structure_preview(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        ops: &[AlterOp],
    ) -> AppResult<StructurePreview> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.structure_preview_on(workspace_id, &tab, obj, ops)
            .await
    }

    /// Tests: [`Self::structure_apply_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn structure_apply(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        ops: &[AlterOp],
        confirmed: bool,
        approved: Option<&StructurePreview>,
    ) -> AppResult<StructureOutcome> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.structure_apply_on(workspace_id, &tab, obj, ops, confirmed, approved)
            .await
    }

    /// Applies `ops` to the table on the browse connection (the only write path of the
    /// Structure and Index views): the table is read again from the database, planned by
    /// the function the preview uses, and the plan is run by `Session::apply_ddl` (all or
    /// nothing where the plan is transactional, lock waits bounded by
    /// `ddl::ddl_lock_timeout_secs`). A statement the server refuses is an outcome that is
    /// not applied. The contract is the one of [`Self::changes_apply`]:
    ///
    /// - Safe mode: every change is a write, whatever it changes (a commit is never classed
    ///   lighter than its heaviest statement, and every statement of a plan is DDL). Unless
    ///   `confirmed`, a commit the workspace's effective mode wants confirmed is refused
    ///   with `ConfirmationRequired` (message: the change indices, `"0,1"`) before anything
    ///   else: nothing is read, planned or run, and the commit slot is not taken.
    /// - What runs is what was approved: `approved` is the preview the user was shown
    ///   (`structure_preview`, sent back as received). The table is read again here, and a
    ///   plan depends on what is read: the statements (a default, an index that became a
    ///   constraint's, the column order) and also what is said about them (the indexes a
    ///   `DROP COLUMN` takes with it, a sql_mode that truncates silently, all or nothing).
    ///   When the preview of the plan made now differs from `approved` in any field, the
    ///   commit is refused with `Invalid` ([`STRUCTURE_CHANGED`]) and nothing runs: the same
    ///   SQL text with a warning the user never saw is not what was approved. `approved` is
    ///   only compared, never run. Every call must carry it, confirmed or not
    ///   ([`STRUCTURE_APPROVAL_MISSING`], before anything is read: #560 gate 3); the
    ///   Structure view's panel always sends the preview it shows.
    ///   The preview itself rather than a hash of it: it is short, the comparison is exact
    ///   with no encoding to agree on between the two sides, and what is compared is what
    ///   was on screen, not a token standing for it.
    /// - One commit per workspace at a time, row or structure: the slot is the one of
    ///   `changes_apply_on` (`take_commit_slot`), refused with `Invalid`
    ///   ([`COMMIT_ALREADY_RUNNING`]) while either kind runs, leaving the running one (and
    ///   its cancel) alone, ([`RECONNECT_RUNNING`]) while the workspace reconnects and
    ///   ([`SWITCH_RUNNING`]) while it switches database. The slot is freed on every path
    ///   (returned, refused, cancelled, outcome unknown, panic, drop).
    /// - The database: `database` is the one the table tab was opened on. A commit that
    ///   names another one than the workspace's is refused with `Invalid`
    ///   ([`TAB_ON_OTHER_DATABASE`]) before anything else (safe mode question included) and
    ///   again in the step that takes the slot: nothing is read or run (#725).
    /// - The target: `target` is the `WorkspaceInfo.target` the tab was opened on; another
    ///   one than the workspace's is refused with `Invalid` ([`TAB_ON_OTHER_TARGET`]) at the
    ///   same points (#768).
    /// - [`Self::changes_cancel`] interrupts it: the read of the table (which may wait
    ///   behind a lock), or the running statement; a cancel that came before the statements
    ///   stops the commit there, whatever the read answered. The result is `Cancelled`.
    /// - Unknown outcome: when the connection fails while the statements run
    ///   (`ConnectionLost`, `Connection`, `Io`), the error keeps its kind and says that the
    ///   structure may or may not have changed ([`STRUCTURE_OUTCOME_UNKNOWN`]), never that
    ///   the commit failed; the browse connection is rebuilt by the next call and the
    ///   commit is never retried.
    ///
    /// After the attempt, whatever its end, the cached metadata of the table (and of the
    /// name a `RenameTable` gives it) and the workspace's catalogs are dropped. Errors made
    /// here name no table, column or index and hold nothing of the connection's settings.
    pub async fn structure_apply_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        ops: &[AlterOp],
        confirmed: bool,
        approved: Option<&StructurePreview>,
    ) -> AppResult<StructureOutcome> {
        let renamed = ops.iter().filter_map(|op| match op {
            AlterOp::RenameTable { name } => Some(ObjectRef {
                schema: obj.schema.clone(),
                name: name.clone(),
            }),
            _ => None,
        });
        let forget = std::iter::once(obj.clone()).chain(renamed).collect();
        let run = DdlRun {
            request: DdlRequest::Alter(ops),
            writes: ops.len(),
            confirmed,
            approved,
            tab,
            identity: Identity::Unchecked,
            forget,
            forget_all: false,
            unknown: STRUCTURE_OUTCOME_UNKNOWN,
            approval_missing: STRUCTURE_APPROVAL_MISSING,
        };
        self.run_ddl(workspace_id, obj, run).await
    }

    /// The exact SQL that truncating or dropping the table would run now (spec §4 "Vider et
    /// supprimer"; `ddl::table_action`): the table is read from the database through the
    /// browse connection (`Session::ddl_context`: its kind too, so a view is refused
    /// whatever the page calls it) and planned by `plan_table_action`. Nothing is executed.
    /// `Invalid` for a view, a system table, an option the engine does not have, or where
    /// the connection does not edit structure. `database`: the one the table tab (or the
    /// sidebar when the dialog opened) was on; `Invalid` ([`TAB_ON_OTHER_DATABASE`]) when
    /// the workspace is on another one, before anything is read (#725).
    pub async fn table_action_preview_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        action: &ddl::TableAction,
    ) -> AppResult<StructurePreview> {
        let epoch = self.epoch_on(workspace_id, tab)?;
        let (_, plan) = self
            .on_browse_at(workspace_id, epoch, |b| async move {
                plan_ddl(b.as_ref(), obj, DdlRequest::Action(action)).await
            })
            .await?;
        Ok(plan.preview())
    }

    /// Tests: [`Self::table_action_preview_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn table_action_preview(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        action: &ddl::TableAction,
    ) -> AppResult<StructurePreview> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.table_action_preview_on(workspace_id, &tab, obj, action)
            .await
    }

    /// Truncates or drops the table on the browse connection, with the contract of
    /// [`Self::structure_apply`] (one action counts as one write for safe mode, refused
    /// unconfirmed on a protected connection before anything is read; the commit slot;
    /// `changes_cancel`; the table read again and planned by the function the preview
    /// uses; caches and catalogs dropped after the attempt), and two differences:
    ///
    /// - `approved` is required, confirmed or not: the dialog always shows the SQL, and what
    ///   runs is that SQL byte for byte, with the notes shown (`Invalid`
    ///   [`TABLE_ACTION_APPROVAL_MISSING`] before anything is read; [`STRUCTURE_CHANGED`]
    ///   when the plan made now differs in any field, nothing run).
    /// - Unknown outcome ([`TABLE_ACTION_OUTCOME_UNKNOWN`]) when the connection fails while
    ///   the statement runs: never reported as "not changed".
    #[allow(clippy::too_many_arguments)]
    pub async fn table_action_apply_on(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
        obj: &ObjectRef,
        action: &ddl::TableAction,
        confirmed: bool,
        identity: Option<&str>,
        approved: Option<&StructurePreview>,
    ) -> AppResult<StructureOutcome> {
        let run = DdlRun {
            request: DdlRequest::Action(action),
            writes: 1,
            confirmed,
            approved,
            tab,
            identity: Identity::Required(identity),
            forget: vec![obj.clone()],
            forget_all: matches!(
                action,
                ddl::TableAction::Truncate { cascade: true, .. }
                    | ddl::TableAction::Drop { cascade: true }
            ),
            unknown: TABLE_ACTION_OUTCOME_UNKNOWN,
            approval_missing: TABLE_ACTION_APPROVAL_MISSING,
        };
        self.run_ddl(workspace_id, obj, run).await
    }

    /// Tests: [`Self::table_action_apply_on`] on the workspace's current database.
    #[cfg(any(test, feature = "test-hooks"))]
    pub async fn table_action_apply(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        action: &ddl::TableAction,
        confirmed: bool,
        identity: Option<&str>,
        approved: Option<&StructurePreview>,
    ) -> AppResult<StructureOutcome> {
        let tab = self.tab_place_for_tests(workspace_id);
        self.table_action_apply_on(
            workspace_id,
            &tab,
            obj,
            action,
            confirmed,
            identity,
            approved,
        )
        .await
    }

    /// The commit path shared by [`Self::structure_apply`] and [`Self::table_action_apply`]
    /// (documented there).
    async fn run_ddl(
        &self,
        workspace_id: &str,
        obj: &ObjectRef,
        run: DdlRun<'_>,
    ) -> AppResult<StructureOutcome> {
        let DdlRun {
            request,
            writes,
            confirmed,
            approved,
            tab,
            identity,
            forget,
            forget_all,
            unknown,
            approval_missing,
        } = run;
        // Before anything is read: the tab's database and target are the workspace's (#725,
        // #768); checked again by `take_commit_slot` right before the statement.
        let epoch = self.epoch_on(workspace_id, tab)?;
        // Like a row commit (#791, #790): before the safe mode question, the table is read
        // now and must be the one the tab read, on the server it read it on.
        if approved.is_none() {
            return Err(AppError::new(ErrorKind::Invalid, approval_missing));
        }
        let identity = match identity {
            Identity::Unchecked => None,
            Identity::Required(None) => {
                return Err(AppError::new(ErrorKind::Invalid, TABLE_NOT_IDENTIFIED));
            }
            Identity::Required(Some(identity)) => {
                self.check_table_now(workspace_id, epoch, obj, identity)
                    .await?;
                Some(identity)
            }
        };
        if !confirmed {
            let mode = self.workspace_safe_mode(workspace_id).await?;
            let classes = vec![safety::StatementClass::Write; writes];
            let pending = safety::needs_confirmation(mode, &classes);
            if !pending.is_empty() {
                let indices: Vec<String> = pending.iter().map(usize::to_string).collect();
                return Err(AppError::new(
                    ErrorKind::ConfirmationRequired,
                    indices.join(","),
                ));
            }
        }
        let ctl = self.take_commit_slot(workspace_id, tab)?;
        // Only now: the slot holds this call's ctl, so the guard uninstalls only its own.
        let _end = EndApply {
            mgr: self,
            workspace_id,
            ctl: ctl.clone(),
        };
        // Declared after `_end`, so dropped before it: the caches are forgotten before the
        // slot is free for the next commit.
        let _forget = ForgetStructure {
            mgr: self,
            workspace_id,
            objects: forget,
            all: forget_all,
        };
        let browse = self.browse(workspace_id).await?;
        // Before the read: a `ddl_context` stuck behind a lock would otherwise hold the
        // slot with nothing to interrupt it.
        *ctl.canceller.lock().unwrap_or_else(|e| e.into_inner()) = Some(browse.canceller());
        if ctl.cancel_requested.load(SeqCst) {
            return Err(AppError::new(ErrorKind::Cancelled, "commit cancelled"));
        }
        let (ctx, plan) = match plan_ddl(browse.as_ref(), obj, request).await {
            Ok(planned) => planned,
            Err(e) => {
                // Nothing ran: the read failed, or a change no longer applies.
                if e.kind == ErrorKind::ConnectionLost {
                    self.mark_browse_lost(workspace_id, browse.as_ref());
                }
                return Err(e);
            }
        };
        // The table the plan was made from is the one the tab read: the driver's commit
        // compares its own re-read (under the table lock) with this very context.
        if let Some(identity) = identity
            && ctx.info.identity.as_deref() != Some(identity)
        {
            self.invalidate_table_info(workspace_id, obj);
            return Err(match ctx.info.identity.as_deref() {
                Some(live) => dml::identity_mismatch(browse.dialect(), identity, live),
                None => dml::not_the_table_read(browse.dialect()),
            });
        }
        // Everything the user was shown: the statements, their notes, all-or-nothing.
        if approved.is_some_and(|seen| plan.preview() != *seen) {
            return Err(AppError::new(ErrorKind::Invalid, STRUCTURE_CHANGED));
        }
        // A cancel that came during the read, whatever the read answered.
        if ctl.cancel_requested.load(SeqCst) {
            return Err(AppError::new(ErrorKind::Cancelled, "commit cancelled"));
        }
        match browse
            .apply_ddl_cancellable(&ctx, &plan, &ctl.statement)
            .await
        {
            Ok(outcome) => Ok(outcome),
            // A cancel interrupted the statement (MySQL / MariaDB `KILL QUERY`): the outcome
            // is unknown, but the link is good, so the browse connection is not lost.
            Err(e) if e.kind == ErrorKind::Connection && e.message == TABLE_ACTION_INTERRUPTED => {
                Err(e)
            }
            Err(e)
                if matches!(
                    e.kind,
                    ErrorKind::ConnectionLost | ErrorKind::Connection | ErrorKind::Io
                ) =>
            {
                // The driver's message is dropped: it may name the server, and it would
                // read as a failure.
                self.mark_browse_lost(workspace_id, browse.as_ref());
                Err(AppError::new(e.kind, unknown))
            }
            Err(e) => Err(e),
        }
    }

    /// Takes the workspace's commit slot (`applying`) for a commit on the browse
    /// connection, of rows (`changes_apply_on`) or of structure (`structure_apply_on`): the
    /// one place that decides whether a commit may start. The caller wraps the ctl in an
    /// [`EndApply`] at once. `Invalid` ([`COMMIT_ALREADY_RUNNING`]) while a commit of any
    /// kind runs, and ([`RECONNECT_RUNNING`]) while the workspace reconnects: the commit
    /// would go through the tunnel the reconnect is closing and be cut mid-way. Both are
    /// read under the one state lock `reconnect_workspace` takes to read `applying` and set
    /// `reconnecting`, so a commit and a reconnect never overlap. Likewise
    /// ([`SWITCH_RUNNING`]) while the workspace switches database: a commit and a switch
    /// never overlap (#542). And ([`TAB_ON_OTHER_DATABASE`]) when `database`, the one the
    /// commit's tab was opened on, is not the workspace's (#725): read in the same step, so
    /// a switch that ended just before cannot let a commit built for the old database
    /// through; and ([`TAB_ON_OTHER_TARGET`]) when `target` is not the workspace's (#768)
    /// ([`Workspace::check_tab_place`]).
    fn take_commit_slot(
        &self,
        workspace_id: &str,
        tab: &TabPlace,
    ) -> AppResult<Arc<ApplyCtl>> {
        let ctl = Arc::new(ApplyCtl::default());
        let mut st = self.state();
        let ws = st
            .workspaces
            .get_mut(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        if ws.applying.is_some() {
            return Err(AppError::new(ErrorKind::Invalid, COMMIT_ALREADY_RUNNING));
        }
        if ws.reconnecting {
            return Err(AppError::new(ErrorKind::Invalid, RECONNECT_RUNNING));
        }
        // The commit's statements would be built on one database and could run on the
        // other, or reach the new one while the UI still shows the old one (#542).
        if ws.switching {
            return Err(AppError::new(ErrorKind::Invalid, SWITCH_RUNNING));
        }
        // The commit was built for the table of the database its tab shows (#725).
        ws.check_tab_place(tab)?;
        ws.applying = Some(ctl.clone());
        Ok(ctl)
    }
}

/// The table a row commit names (#791): the identity its tab read (`None`: none), or, for
/// the test wrappers only, the one of the metadata the statements are built from.
#[derive(Clone, Copy)]
enum TabTable<'a> {
    Read(Option<&'a str>),
    #[cfg(any(test, feature = "test-hooks"))]
    OfMetadata,
    /// Tests only: no check at all (what the database answers to statements built from
    /// stale metadata).
    #[cfg(any(test, feature = "test-hooks"))]
    Unchecked,
}

/// What one attempt of a row commit sends (`SessionManager::apply_on`): the statements,
/// which of them must touch exactly one row, their probes, and the table check (#791).
#[derive(Clone, Copy)]
struct CommitWork<'a> {
    stmts: &'a [Statement],
    expect_one: &'a [bool],
    probes: &'a [Option<Statement>],
    guard: Option<&'a TableGuard>,
}

/// The check of a row commit's transaction (#791): `None` where the engine names no table
/// identity (`info.identity`); else the identity the tab read (`identity`), which must be
/// the cached metadata's, since the statements are built from it: `Invalid`
/// ([`TABLE_NOT_IDENTIFIED`]) without one, ([`dml::not_the_table_read`]) for another one.
fn table_guard(
    d: Dialect,
    info: &TableInfo,
    identity: Option<&str>,
) -> AppResult<Option<TableGuard>> {
    let Some(read) = info.identity.as_deref() else {
        return Ok(None);
    };
    match identity {
        None => Err(AppError::new(ErrorKind::Invalid, TABLE_NOT_IDENTIFIED)),
        Some(tab) if tab != read => Err(dml::identity_mismatch(d, tab, read)),
        Some(tab) => Ok(Some(TableGuard {
            object: info.object.clone(),
            identity: tab.to_string(),
        })),
    }
}

/// A key delete whose outcome is unknown: cancelled, timed out or cut off after it may
/// have reached the server.
pub const KEY_DELETE_UNKNOWN: &str = "the delete was interrupted (cancelled, timed out or \
     connection lost): the key may or may not be deleted; refresh to see";

/// The database and exact bytes of a key: `object.schema` is `db<n>`, `object.name` the
/// escaped key (`driver::redis::key`).
fn key_of(object: &ObjectRef) -> AppResult<(u32, Vec<u8>)> {
    let schema = object.schema.as_deref().ok_or_else(|| {
        AppError::new(ErrorKind::Invalid, "a key needs its database (db0, db1, …)")
    })?;
    Ok((redis_key::schema_db(schema)?, redis_key::unescape(&object.name)?))
}

fn history_entry(
    connection_id: &str,
    sql: &str,
    result: Result<&StatementOutcome, &AppError>,
) -> NewHistoryEntry {
    let (elapsed_ms, rows, error) = match result {
        Ok(o) => (
            Some(o.elapsed_ms),
            // A command's own count first: rows a PostgreSQL rule returned with it are not
            // the rows it wrote. Otherwise the rows of every set the statement returned
            // (a MySQL CALL may send several): one entry per statement.
            o.rows_affected.or_else(|| {
                o.result.as_ref().map(|r| {
                    std::iter::once(r)
                        .chain(&o.more)
                        .map(|set| set.rows.len() as u64)
                        .sum()
                })
            }),
            None,
        ),
        Err(e) => (None, None, Some(e.message.clone())),
    };
    NewHistoryEntry {
        connection_id: connection_id.to_string(),
        sql: sql.to_string(),
        executed_at: history::now_ms(),
        elapsed_ms,
        rows,
        error,
    }
}

/// History, session and saved queries: thin blocking wrappers over the store and the
/// queries folder.
impl SessionManager {
    /// Writes the batch's history in one transaction on one blocking task, in
    /// statement order, after the batch is over: it never delays a statement, never
    /// fails the batch, and queues at most one task per batch. Errors are dropped (the
    /// SQL text is never logged).
    fn flush_history(&self, entries: Vec<NewHistoryEntry>) {
        if entries.is_empty() {
            return;
        }
        let store = self.store.clone();
        drop(tokio::task::spawn_blocking(move || {
            let _ = history::record_many(&store, entries, true);
        }));
    }

    fn queries_base(&self) -> AppResult<PathBuf> {
        self.queries_dir
            .clone()
            .ok_or_else(|| AppError::new(ErrorKind::Io, "saved queries are unavailable"))
    }

    pub async fn history_list(
        &self,
        connection_id: &str,
        search: Option<String>,
        limit: u32,
    ) -> AppResult<Vec<HistoryEntry>> {
        let (st, id) = (self.store.clone(), connection_id.to_string());
        blocking(move || history::list(&st, &id, search.as_deref(), limit)).await
    }

    pub async fn history_delete(&self, connection_id: &str, id: i64) -> AppResult<()> {
        let (st, conn) = (self.store.clone(), connection_id.to_string());
        blocking(move || history::delete(&st, &conn, id)).await
    }

    pub async fn history_clear(&self, connection_id: &str) -> AppResult<()> {
        let (st, id) = (self.store.clone(), connection_id.to_string());
        blocking(move || history::clear(&st, &id)).await
    }

    pub async fn session_save(&self, json: String) -> AppResult<()> {
        let st = self.store.clone();
        blocking(move || session_state::save_session(&st, &json)).await
    }

    pub async fn session_load(&self) -> AppResult<Option<String>> {
        let st = self.store.clone();
        blocking(move || session_state::load_session(&st)).await
    }

    /// Runs `f` on the connection's saved-queries folder; the connection must exist.
    async fn with_queries<T, F>(&self, connection_id: &str, f: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce(&Path, &str) -> AppResult<T> + Send + 'static,
    {
        let base = self.queries_base()?;
        let (st, id) = (self.store.clone(), connection_id.to_string());
        blocking(move || {
            st.get(&id)?;
            f(&base, &id)
        })
        .await
    }

    pub async fn saved_queries_list(&self, connection_id: &str) -> AppResult<Vec<SavedQuery>> {
        self.with_queries(connection_id, saved_queries::list).await
    }

    pub async fn saved_query_read(&self, connection_id: &str, name: &str) -> AppResult<String> {
        let name = name.to_string();
        self.with_queries(connection_id, move |b, id| {
            saved_queries::read(b, id, &name)
        })
        .await
    }

    pub async fn saved_query_write(
        &self,
        connection_id: &str,
        name: &str,
        sql: &str,
    ) -> AppResult<()> {
        let (name, sql) = (name.to_string(), sql.to_string());
        self.with_queries(connection_id, move |b, id| {
            saved_queries::write(b, id, &name, &sql)
        })
        .await
    }

    pub async fn saved_query_rename(
        &self,
        connection_id: &str,
        from: &str,
        to: &str,
    ) -> AppResult<()> {
        let (from, to) = (from.to_string(), to.to_string());
        self.with_queries(connection_id, move |b, id| {
            saved_queries::rename(b, id, &from, &to)
        })
        .await
    }

    pub async fn saved_query_delete(&self, connection_id: &str, name: &str) -> AppResult<()> {
        let name = name.to_string();
        self.with_queries(connection_id, move |b, id| {
            saved_queries::delete(b, id, &name)
        })
        .await
    }
}

// ---- Recent and favorite queries of document collections (mongo_queries.rs) ----

/// A workspace asked for the queries of a connection it is not open on.
pub const NOT_THIS_CONNECTION: &str = "this workspace is not open on that connection";

impl SessionManager {
    /// Records `q`, whose first page of `obj` just succeeded, as the collection's most
    /// recent query. Best effort and off the response path: one detached blocking task,
    /// so it never delays nor fails the page; an error there is only counted
    /// ([`mongo_queries::note_failure`]), never logged nor shown (the query may hold
    /// values). It writes to the local `app.db` only, never to the server: a read on any
    /// connection records, `prod`-tagged ones included. Not recorded: a read without a
    /// database (`obj.schema`, which every collection of the sidebar has), a workspace
    /// closed meanwhile, and what [`mongo_queries::record`] skips.
    fn record_document_query(&self, workspace_id: &str, obj: &ObjectRef, q: &DocumentQuery) {
        let Some(database) = obj.schema.clone() else {
            return;
        };
        if !mongo_queries::worth_recording(q) {
            return;
        }
        let Some(connection_id) = self
            .state()
            .workspaces
            .get(workspace_id)
            .map(|ws| ws.config.id.clone())
        else {
            return;
        };
        let (store, collection, q) = (self.store.clone(), obj.name.clone(), q.clone());
        drop(tokio::task::spawn_blocking(move || {
            if mongo_queries::record(&store, &connection_id, &database, &collection, &q).is_err()
            {
                mongo_queries::note_failure();
            }
        }));
    }

    /// `Ok` when workspace `workspace_id` is open on connection `connection_id` and reads
    /// documents: a workspace (and so a window, through the command guard) reaches the saved
    /// document queries of its own connection only, and only where documents exist (a
    /// default build opens no MongoDB workspace, so these commands answer nothing there).
    /// `NotFound` for an unknown workspace, `Invalid` ([`NOT_THIS_CONNECTION`]) for another
    /// connection, `Invalid` "not supported by this connection" without documents.
    fn check_workspace_connection(&self, workspace_id: &str, connection_id: &str) -> AppResult<()> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        if ws.config.id != connection_id {
            return Err(AppError::new(ErrorKind::Invalid, NOT_THIS_CONNECTION));
        }
        ws.browse.documents()?;
        Ok(())
    }

    /// The recent and favorite queries of `collection` in `database`, most recently used
    /// first (see [`mongo_queries::list`]).
    pub async fn mongo_queries_list(
        &self,
        workspace_id: &str,
        connection_id: &str,
        database: &str,
        collection: &str,
    ) -> AppResult<Vec<SavedMongoQuery>> {
        self.check_workspace_connection(workspace_id, connection_id)?;
        let (st, id) = (self.store.clone(), connection_id.to_string());
        let (database, collection) = (database.to_string(), collection.to_string());
        blocking(move || mongo_queries::list(&st, &id, &database, &collection)).await
    }

    /// Saves or renames a favorite, or makes it a recent query again with `None` (see
    /// [`mongo_queries::set_favorite`]).
    pub async fn mongo_query_favorite(
        &self,
        workspace_id: &str,
        connection_id: &str,
        id: i64,
        name: Option<String>,
    ) -> AppResult<()> {
        self.check_workspace_connection(workspace_id, connection_id)?;
        let (st, conn) = (self.store.clone(), connection_id.to_string());
        blocking(move || mongo_queries::set_favorite(&st, &conn, id, name.as_deref())).await
    }

    /// Deletes the recent queries of `collection` in `database`; favorites stay.
    pub async fn mongo_queries_clear(
        &self,
        workspace_id: &str,
        connection_id: &str,
        database: &str,
        collection: &str,
    ) -> AppResult<()> {
        self.check_workspace_connection(workspace_id, connection_id)?;
        let (st, id) = (self.store.clone(), connection_id.to_string());
        let (database, collection) = (database.to_string(), collection.to_string());
        blocking(move || mongo_queries::clear(&st, &id, &database, &collection)).await
    }
}

// ---- Metrics boards (storage in boards.rs) ----

impl SessionManager {
    pub async fn boards_list(&self, connection_id: &str) -> AppResult<Vec<BoardSummary>> {
        let (st, id) = (self.store.clone(), connection_id.to_string());
        blocking(move || boards::list(&st, &id)).await
    }

    pub async fn board_get(&self, board_id: &str) -> AppResult<Board> {
        let (st, id) = (self.store.clone(), board_id.to_string());
        blocking(move || boards::get(&st, &id)).await
    }

    /// Validates `board` in the dialect of its saved connection (unknown → `NotFound`,
    /// MongoDB → `Invalid`), then saves it (see [`boards::save`]).
    pub async fn board_save(&self, board: Board) -> AppResult<BoardSaveOutcome> {
        let st = self.store.clone();
        blocking(move || {
            let dialect = st
                .get(&board.connection_id)?
                .kind
                .dialect()
                .ok_or_else(|| AppError::new(ErrorKind::Invalid, boards::NO_SQL_BOARDS))?;
            boards::save(&st, board, dialect)
        })
        .await
    }

    pub async fn board_delete(&self, board_id: &str) -> AppResult<()> {
        let (st, id) = (self.store.clone(), board_id.to_string());
        blocking(move || boards::delete(&st, &id)).await
    }
}

#[cfg(test)]
mod tests {
    /// Windows own their workspaces: `manager/tests/window_owners.rs`.
    mod window_owners;
    /// Users and privileges: `manager/tests/users.rs`.
    mod users;
    /// A command that panics (`ipc_boundary`, #579): `manager/tests/panics.rs`.
    #[cfg(not(windows))]
    mod panics;

    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use async_trait::async_trait;
    use tokio::sync::mpsc;

    use super::*;

    /// #791: the check a row commit makes — none where the engine names no identity; else
    /// the tab's identity, which must be the cached metadata's.
    #[test]
    fn table_guard_wants_the_identity_of_the_metadata() {
        let mut info = TableInfo {
            object: ObjectRef {
                schema: Some("public".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![],
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
            order_key: vec![],
            identity: None,
        };
        assert_eq!(table_guard(Dialect::Postgres, &info, None).unwrap(), None);
        assert_eq!(table_guard(Dialect::Postgres, &info, Some("1")).unwrap(), None);
        info.identity = Some("1".into());
        let e = table_guard(Dialect::Postgres, &info, None).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TABLE_NOT_IDENTIFIED));
        let e = table_guard(Dialect::Postgres, &info, Some("2")).unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::TABLE_REPLACED));
        let e = table_guard(Dialect::Sqlite, &info, Some("2")).unwrap_err();
        assert_eq!(e.message, dml::DATABASE_STRUCTURE_CHANGED);
        assert_eq!(
            table_guard(Dialect::Postgres, &info, Some("1")).unwrap(),
            Some(TableGuard {
                object: info.object.clone(),
                identity: "1".into()
            })
        );
    }
    use crate::driver::query::{FilterOp, Statement};
    use crate::driver::tls::{SslConfig, SslMode};
    use crate::driver::{Canceller, DbObject, ObjectKind, ObjectRef, SortDir};
    use crate::secrets::{MemorySecretStore, SecretKey, SecretKind};
    use crate::store::{
        EnvTag, MongoAuth, MongoSettings, PasswordMode, RedisSettings, SshAuth, SshSettings,
    };
    use crate::value::{CellValue, EXACT_COUNT_THRESHOLD};

    mod board_sessions;
    /// Process List commands, on fake sessions.
    mod process_list;

    const WAIT: Duration = Duration::from_secs(10);
    const INFINITE_CTE: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
                                SELECT count(*) FROM c";

    #[test]
    fn history_counts_a_command_by_its_row_count_even_with_rows() {
        let set = |n: usize| ResultSet {
            columns: vec![crate::driver::ColumnMeta {
                name: "answer".into(),
                type_name: String::new(),
            }],
            rows: vec![vec![CellValue::Int(42)]; n],
            truncated: false,
        };
        let rows = |result: Option<ResultSet>, rows_affected: Option<u64>| {
            history_entry(
                "c",
                "q",
                Ok(&StatementOutcome {
                    result,
                    rows_affected,
                    elapsed_ms: 1,
                    ..Default::default()
                }),
            )
            .rows
        };
        // A PostgreSQL INSERT whose DO ALSO SELECT rule sent one row: 3 rows inserted.
        assert_eq!(rows(Some(set(1)), Some(3)), Some(3));
        assert_eq!(rows(Some(set(2)), None), Some(2));
        assert_eq!(rows(None, Some(5)), Some(5));
        assert_eq!(rows(None, None), None);
        // A MySQL CALL that sent three sets: one entry, the rows of all of them (#36).
        let call = history_entry(
            "c",
            "call p()",
            Ok(&StatementOutcome {
                result: Some(set(2)),
                more: vec![set(3), set(0)],
                ..Default::default()
            }),
        );
        assert_eq!(call.rows, Some(5));
        let failed = history_entry("c", "call p()", Err(&AppError::new(ErrorKind::Query, "boom")));
        assert_eq!((failed.rows, failed.error.as_deref()), (None, Some("boom")));
    }

    struct Fx {
        _dir: tempfile::TempDir,
        db_path: PathBuf,
        secrets: Arc<MemorySecretStore>,
        mgr: Arc<SessionManager>,
    }

    /// A manager with an empty `~/.ssh/config` and a tempdir app `known_hosts`.
    fn manager(dir: &tempfile::TempDir, secrets: Arc<dyn SecretStore>) -> SessionManager {
        let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
        let known_hosts = KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        };
        SessionManager::new(Arc::new(store), secrets, known_hosts)
            .with_ssh_config(SshConfigFile::default())
    }

    fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("data.db");
        let c = rusqlite::Connection::open(&db_path).unwrap();
        c.execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT);
             INSERT INTO items(name) VALUES ('a'), ('b');",
        )
        .unwrap();
        drop(c);
        let secrets = Arc::new(MemorySecretStore::new());
        let mgr = Arc::new(manager(&dir, secrets.clone()));
        Fx {
            _dir: dir,
            db_path,
            secrets,
            mgr,
        }
    }

    fn cfg(kind: DriverKind, mode: PasswordMode) -> ConnectionConfig {
        ConnectionConfig {
            id: String::new(),
            name: "test".into(),
            color: "#888".into(),
            env_tag: EnvTag::Local,
            kind,
            host: "localhost".into(),
            port: 5432,
            user: "u".into(),
            database: None,
            sqlite_path: None,
            password_mode: mode,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        }
    }

    fn sqlite_cfg(fx: &Fx) -> ConnectionConfig {
        let mut c = cfg(DriverKind::Sqlite, PasswordMode::None);
        c.sqlite_path = Some(fx.db_path.to_string_lossy().into_owned());
        c
    }

    async fn sqlite_ws(fx: &Fx) -> WorkspaceInfo {
        let saved = fx
            .mgr
            .save_connection(sqlite_cfg(fx), None, None)
            .await
            .unwrap();
        fx.mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap()
    }

    /// #641: a later connection that connected under the state read before a Reconnect
    /// raised it is refused when it registers, in every registration path (query tab, job,
    /// board), and nothing of it is kept. Deterministic: the session is connected first,
    /// then the state shown is raised, as a Reconnect completing in between would.
    #[tokio::test]
    async fn later_connection_weaker_than_the_state_shown_is_refused_at_registration() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let id = ws.workspace_id.as_str();
        let set_shown = |tls| fx.mgr.state().workspaces.get_mut(id).unwrap().tls = tls;
        let database = fx.mgr.state().workspaces[id].database.clone();
        // A SQLite session is `notApplicable`, which ranks below any TLS.
        let connected = || driver::sqlite::connect_sqlite(&fx.db_path);

        let (query, job, board) = (
            connected().await.unwrap(),
            connected().await.unwrap(),
            connected().await.unwrap(),
        );
        set_shown(TlsState::Unverified);
        let refused = fx.mgr.register_sql_session(id, query).await.unwrap_err();
        assert_eq!(refused.kind, ErrorKind::TlsUnavailable);
        let refused = fx.mgr.keep_job_session(id, job, false).await.err().unwrap();
        assert_eq!(refused.kind, ErrorKind::TlsUnavailable);
        let refused = fx
            .mgr
            .register_board(id, board, database.clone(), false)
            .await
            .unwrap_err();
        assert_eq!(refused.kind, ErrorKind::TlsUnavailable);
        assert!(fx.mgr.state().workspaces[id].sql_sessions.is_empty());

        // At the state shown, each one is kept.
        set_shown(TlsState::NotApplicable);
        fx.mgr
            .register_sql_session(id, connected().await.unwrap())
            .await
            .unwrap();
        assert!(
            fx.mgr
                .keep_job_session(id, connected().await.unwrap(), false)
                .await
                .is_ok()
        );
        fx.mgr
            .register_board(id, connected().await.unwrap(), database, false)
            .await
            .unwrap();
        fx.mgr.close_workspace(id).await.unwrap();
    }

    /// #641: the backstop alone (no pin can help a driver that does not take TLS options):
    /// a later connection weaker than the recorded state is closed and refused.
    #[tokio::test]
    async fn admit_later_refuses_a_session_weaker_than_recorded() {
        let fx = fixture();
        let open = || async {
            AnySession::Sql(driver::sqlite::connect_sqlite(&fx.db_path).await.unwrap())
        };
        for recorded in [TlsState::Unverified, TlsState::VerifiedCa, TlsState::Verified] {
            let refused = admit_later(open().await, recorded).await.err().unwrap();
            assert_eq!(refused.kind, ErrorKind::TlsUnavailable, "{recorded:?}");
        }
        for recorded in [TlsState::NotApplicable, TlsState::Unknown, TlsState::Off] {
            assert!(admit_later(open().await, recorded).await.is_ok(), "{recorded:?}");
        }
    }

    /// #641: the silent browse rebuild goes through the backstop: with a state shown above
    /// what the new connection has, the rebuild is refused and the lost one stays lost.
    #[tokio::test]
    async fn silent_browse_rebuild_weaker_than_shown_is_refused() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let id = ws.workspace_id.as_str();
        {
            let mut st = fx.mgr.state();
            let w = st.workspaces.get_mut(id).unwrap();
            w.tls = TlsState::Unverified;
            w.browse_lost = true;
        }
        let refused = fx.mgr.browse_any(id).await.err().unwrap();
        assert_eq!(refused.kind, ErrorKind::TlsUnavailable);
        assert!(fx.mgr.state().workspaces[id].browse_lost);
        // Back at the state it really has, it rebuilds.
        fx.mgr.state().workspaces.get_mut(id).unwrap().tls = TlsState::NotApplicable;
        fx.mgr.browse_any(id).await.unwrap();
        fx.mgr.close_workspace(id).await.unwrap();
    }

    /// Collects events; `rx` yields a copy of each summary as it is emitted.
    struct Collector {
        events: Arc<Mutex<Vec<String>>>,
        rx: mpsc::UnboundedReceiver<String>,
        tx: mpsc::UnboundedSender<String>,
    }

    fn summary(e: &ExecEvent) -> String {
        match e {
            ExecEvent::StatementStarted { index } => format!("started{index}"),
            ExecEvent::StatementFinished { index, .. } => format!("finished{index}"),
            ExecEvent::StatementFailed { index, error, .. } => {
                format!("failed{index}:{:?}", error.kind)
            }
            ExecEvent::BatchFinished { cancelled } => format!("batch:{cancelled}"),
        }
    }

    impl Collector {
        fn new() -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            Self {
                events: Arc::new(Mutex::new(vec![])),
                rx,
                tx,
            }
        }
        fn sink(&self) -> impl Fn(ExecEvent) + Send + Sync + 'static {
            let events = self.events.clone();
            let tx = self.tx.clone();
            move |e| {
                let s = summary(&e);
                events.lock().unwrap().push(s.clone());
                let _ = tx.send(s);
            }
        }
        async fn wait_for(&mut self, want: &str) {
            tokio::time::timeout(WAIT, async {
                while let Some(s) = self.rx.recv().await {
                    if s == want {
                        return;
                    }
                }
                panic!("event stream ended before {want}");
            })
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {want}"));
        }
        fn all(&self) -> Vec<String> {
            self.events.lock().unwrap().clone()
        }
    }

    fn sql(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[tokio::test]
    async fn open_workspace_and_browse_sqlite() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        assert_eq!(ws.dialect, Some(Dialect::Sqlite));
        assert!(!ws.server_version.is_empty());
        let objs = fx
            .mgr
            .browse(&ws.workspace_id)
            .await
            .unwrap()
            .list_objects(None)
            .await
            .unwrap();
        assert!(objs.iter().any(|o| o.name == "items"), "{objs:?}");
    }

    #[tokio::test]
    async fn lost_browse_is_rebuilt_once_for_concurrent_callers() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let id = ws.workspace_id.clone();
        let first = fx.mgr.browse(&id).await.unwrap();
        first.close().await.unwrap();
        assert!(first.is_lost());
        let calls: Vec<_> = (0..5)
            .map(|_| {
                let (mgr, id) = (fx.mgr.clone(), id.clone());
                tokio::spawn(async move { mgr.browse(&id).await.unwrap() })
            })
            .collect();
        let mut got = Vec::new();
        for c in calls {
            got.push(c.await.unwrap());
        }
        assert!(!Arc::ptr_eq(&got[0], &first));
        assert!(got.iter().all(|b| Arc::ptr_eq(b, &got[0])), "one rebuild per loss");
        let objs = got[0].list_objects(None).await.unwrap();
        assert!(objs.iter().any(|o| o.name == "items"));
    }

    #[tokio::test]
    async fn changes_cancel_without_a_commit_is_a_no_op() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        fx.mgr.changes_cancel(&ws.workspace_id).await.unwrap();
        assert_eq!(
            fx.mgr.changes_cancel("nope").await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    /// A commit that outlives every cancel (#437): each `changes_cancel` is the timed-out
    /// error, never `Ok` while the commit runs: a second press after the first one timed
    /// out re-sends and says it again, and a press made while another re-sends waits for
    /// that loop and gets its outcome (one loop sends for both).
    #[tokio::test]
    async fn changes_cancel_is_an_error_while_the_commit_still_runs() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let sends = Arc::new(AtomicUsize::new(0));
        let ctl = Arc::new(ApplyCtl::default());
        *ctl.canceller.lock().unwrap() =
            Some(Arc::new(CountingCanceller(sends.clone(), Duration::ZERO)));
        fx.mgr.state().workspaces.get_mut(&ws).unwrap().applying = Some(ctl.clone());
        tokio::time::pause();
        let timed_out = |r: AppResult<()>| {
            let e = r.unwrap_err();
            assert_eq!(
                (e.kind, e.message),
                (ErrorKind::Connection, CANCEL_TIMED_OUT.to_string())
            );
        };
        for press in 1..=2 {
            let before = sends.load(SeqCst);
            let start = tokio::time::Instant::now();
            timed_out(fx.mgr.changes_cancel(&ws).await);
            assert!(start.elapsed() >= CANCEL_TIMEOUT, "press {press}");
            let n = sends.load(SeqCst) - before;
            assert!((40..=60).contains(&n), "press {press}: re-sent, got {n}");
        }
        // Two presses at once: one loop sends, both get its outcome.
        let before = sends.load(SeqCst);
        let (a, b) = tokio::join!(fx.mgr.changes_cancel(&ws), fx.mgr.changes_cancel(&ws));
        timed_out(a);
        timed_out(b);
        let n = sends.load(SeqCst) - before;
        assert!((40..=60).contains(&n), "one loop for both, got {n}");
        // The commit ends while two presses wait: both are Ok.
        let ends = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            ctl.finished.store(true, SeqCst);
        };
        let (a, b, ()) = tokio::join!(
            fx.mgr.changes_cancel(&ws),
            fx.mgr.changes_cancel(&ws),
            ends
        );
        a.unwrap();
        b.unwrap();
    }

    /// A canceller the server refuses, counting its tries.
    struct RefusingCanceller(Arc<AtomicUsize>);

    #[async_trait]
    impl Canceller for RefusingCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.0.fetch_add(1, SeqCst);
            Err(AppError::new(ErrorKind::Connection, "server refused the cancel"))
        }
    }

    /// Installs a count `id` that runs until `finished` is set, armed with `canceller`.
    fn fake_running_count(
        fx: &Fx,
        ws: &str,
        id: &str,
        canceller: Arc<dyn Canceller>,
    ) -> Arc<CountCtl> {
        let ctl = Arc::new(CountCtl::default());
        ctl.cancel.arm(canceller).unwrap();
        fx.mgr
            .state()
            .workspaces
            .get_mut(ws)
            .unwrap()
            .counts
            .running
            .insert(id.to_string(), ctl.clone());
        ctl
    }

    /// The four states of a Stop on a slow count (#733): a count that outlives every
    /// cancel is the timed-out error each time (a second press after a timed-out one
    /// re-sends; two presses at once share one loop), a refused cancel carries the
    /// server's reason, and `Ok` only once the count ended.
    #[tokio::test]
    async fn count_cancel_is_an_error_while_the_count_still_runs() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let sends = Arc::new(AtomicUsize::new(0));
        let ctl = fake_running_count(
            &fx,
            &ws,
            "slow",
            Arc::new(CountingCanceller(sends.clone(), Duration::ZERO)),
        );
        tokio::time::pause();
        let timed_out = |r: AppResult<()>| {
            let e = r.unwrap_err();
            assert_eq!(
                (e.kind, e.message),
                (ErrorKind::Connection, CANCEL_TIMED_OUT.to_string())
            );
        };
        for press in 1..=2 {
            let before = sends.load(SeqCst);
            let start = tokio::time::Instant::now();
            timed_out(fx.mgr.table_count_cancel(&ws, "slow").await);
            assert!(start.elapsed() >= CANCEL_TIMEOUT, "press {press}");
            let n = sends.load(SeqCst) - before;
            assert!((40..=60).contains(&n), "press {press}: re-sent, got {n}");
        }
        let before = sends.load(SeqCst);
        let (a, b) = tokio::join!(
            fx.mgr.table_count_cancel(&ws, "slow"),
            fx.mgr.table_count_cancel(&ws, "slow")
        );
        timed_out(a);
        timed_out(b);
        let n = sends.load(SeqCst) - before;
        assert!((40..=60).contains(&n), "one loop for both, got {n}");
        // The count ends while two presses wait: both are Ok.
        let ends = async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            ctl.finished.store(true, SeqCst);
        };
        let (a, b, ()) = tokio::join!(
            fx.mgr.table_count_cancel(&ws, "slow"),
            fx.mgr.table_count_cancel(&ws, "slow"),
            ends
        );
        a.unwrap();
        b.unwrap();
        // A press once it ended is a quiet Ok.
        fx.mgr.table_count_cancel(&ws, "slow").await.unwrap();
    }

    #[tokio::test]
    async fn count_cancel_refused_by_the_server_says_why() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let tries = Arc::new(AtomicUsize::new(0));
        fake_running_count(&fx, &ws, "slow", Arc::new(RefusingCanceller(tries.clone())));
        tokio::time::pause();
        let e = fx.mgr.table_count_cancel(&ws, "slow").await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, "server refused the cancel")
        );
        assert!(tries.load(SeqCst) > 1, "re-sent until the deadline");
    }

    /// A page whose cancel the server never carries out (#946): at the deadline the browse
    /// connection it holds is marked lost (the next call rebuilds it); a page that ends
    /// while the cancel is re-sent leaves it alone, and so does a page on a connection that
    /// is no longer the workspace's.
    #[tokio::test]
    async fn page_cancel_not_confirmed_marks_the_browse_connection_lost() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let browse = fx.mgr.browse(&ws).await.unwrap();
        let page = |id: &str, on: Option<&Arc<dyn Session>>| {
            let ctl = Arc::new(CountCtl::default());
            ctl.cancel
                .arm(Arc::new(CountingCanceller(Arc::new(AtomicUsize::new(0)), Duration::ZERO)))
                .unwrap();
            if let Some(on) = on {
                ctl.set_on(on);
            }
            fx.mgr
                .state()
                .workspaces
                .get_mut(&ws)
                .unwrap()
                .pages
                .running
                .insert(id.to_string(), ctl.clone());
            ctl
        };
        let lost = || fx.mgr.state().workspaces[&ws].browse_lost;
        tokio::time::pause();

        // Ends while the cancel is re-sent: Ok, the connection is kept.
        let ctl = page("ends", Some(&browse));
        let ends = async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            ctl.cancel.disarm().await;
            ctl.finished.store(true, SeqCst);
        };
        let (out, ()) = tokio::join!(fx.mgr.table_page_cancel(&ws, "ends"), ends);
        out.unwrap();
        assert!(!lost());

        // On a connection that is not the workspace's any more: nothing to mark.
        let other: Arc<dyn Session> = Arc::new(StubbornSession {
            delay: Duration::ZERO,
            cancel_delay: Duration::ZERO,
            cancels: Arc::new(AtomicUsize::new(0)),
            running: tokio::sync::Mutex::new(()),
        });
        page("elsewhere", Some(&other));
        let e = fx.mgr.table_page_cancel(&ws, "elsewhere").await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Connection, CANCEL_TIMED_OUT));
        assert!(!lost());

        // Still holding the browse connection at the deadline: marked lost.
        page("stuck", Some(&browse));
        let e = fx.mgr.table_page_cancel(&ws, "stuck").await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Connection, CANCEL_TIMED_OUT));
        assert!(lost());
    }

    /// Page and count ids are apart: a cancel of one kind never reaches the other.
    #[tokio::test]
    async fn page_and_count_ids_are_apart() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let count = fake_running_count(
            &fx,
            &ws,
            "x",
            Arc::new(CountingCanceller(Arc::new(AtomicUsize::new(0)), Duration::ZERO)),
        );
        // No page "x" runs: remembered as a page cancelled early, the count untouched.
        fx.mgr.table_page_cancel(&ws, "x").await.unwrap();
        assert!(!count.cancel.is_requested());
        let refused = |r: AppResult<Arc<CountCtl>>| r.err().expect("refused");
        let e = refused(fx.mgr.begin_read(&ws, IdRead::Page, "x"));
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Cancelled, PAGE_CANCELLED));
        // Forgotten once used.
        assert!(fx.mgr.begin_read(&ws, IdRead::Page, "x").is_ok());
        let e = refused(fx.mgr.begin_read(&ws, IdRead::Page, "x"));
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    /// One commit per workspace: a second one is refused while the first runs, and the
    /// refused call leaves the running commit's ctl in place (still cancellable).
    #[tokio::test]
    async fn second_commit_in_a_workspace_is_refused_and_keeps_the_first() {
        use crate::driver::dml::{EditValue, RowChange, RowKey};
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let running = Arc::new(ApplyCtl::default());
        fx.mgr.state().workspaces.get_mut(&ws).unwrap().applying = Some(running.clone());
        let changes = [RowChange::Update {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
            set: vec![("name".into(), EditValue::Text("z".into()))],
        }];
        let e = fx
            .mgr
            .changes_apply(&ws, &obj(Some("main"), "items"), &changes, true)
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, COMMIT_ALREADY_RUNNING)
        );
        assert_eq!(
            COMMIT_ALREADY_RUNNING,
            "a commit is already running in this workspace"
        );
        let still = fx.mgr.state().workspaces[&ws].applying.clone();
        assert!(still.is_some_and(|c| Arc::ptr_eq(&c, &running)));
        assert!(!running.finished.load(SeqCst));
        // Nothing of the refused commit ran.
        let rows = fx
            .mgr
            .table_page(&ws, &page(obj(Some("main"), "items"), vec![]))
            .await
            .unwrap()
            .rows;
        assert_eq!(rows[0][1], CellValue::Text("a".into()));
        // Once the first ended, the next commit runs.
        fx.mgr.state().workspaces.get_mut(&ws).unwrap().applying = None;
        let o = fx
            .mgr
            .changes_apply(&ws, &obj(Some("main"), "items"), &changes, true)
            .await
            .unwrap();
        assert!(o.applied, "{o:?}");
        assert!(fx.mgr.state().workspaces[&ws].applying.is_none());
    }

    /// Structure preview and commit (plan 2026-12-08-tablemax-structure-editing-01, Task 7)
    /// on a fake PostgreSQL session: no database.
    mod structure {
        use super::*;
        use crate::driver::ddl::postgres::PgContext;
        use crate::driver::ddl::sqlite::SqliteContext;
        use crate::driver::ddl::{
            ColumnDefault, ColumnPatch, DdlNote, DialectContext, NewColumn, NewIndex,
        };
        use crate::driver::meta::{ColumnInfo, IndexInfo};

        const WS: &str = "w-ddl";

        /// What the fake session's `apply_ddl` does.
        #[derive(Clone, Copy)]
        enum Apply {
            Done,
            /// The server refuses the first statement.
            Refused,
            /// The connection drops while the statements run.
            Lost,
            /// The connection fails at COMMIT.
            Interrupted,
            /// A `KILL QUERY` interrupted a MySQL `TRUNCATE`: the link is still good.
            StatementInterrupted,
            /// Waits for its canceller, then `Cancelled`.
            UntilCancelled,
            /// Ignores its canceller; waits for the requested cancel, then `Cancelled`.
            UntilRequested,
            Panics,
        }

        /// A PostgreSQL browse session that serves `ctx` as the structure of every table,
        /// counts its `ddl_context` calls and keeps the statements of each `apply_ddl` call.
        struct DdlSession {
            ctx: Mutex<DdlContext>,
            /// When set, the identity `ddl_context` reports (`table_identity` keeps the
            /// context's): the table replaced between the two reads.
            context_identity: Mutex<Option<String>>,
            /// Held by a test to keep a `ddl_context` call in flight.
            hold: Arc<tokio::sync::Mutex<()>>,
            reads: AtomicUsize,
            applied: Mutex<Vec<Vec<String>>>,
            /// The context each `apply_ddl` call was given.
            planned_on: Mutex<Vec<DdlContext>>,
            apply: Mutex<Apply>,
            /// An `apply_ddl` call is waiting for its cancel.
            waiting: AtomicBool,
            cancels: Arc<AtomicUsize>,
        }

        impl DdlSession {
            fn reads(&self) -> usize {
                self.reads.load(SeqCst)
            }
            fn applied(&self) -> Vec<Vec<String>> {
                self.applied.lock().unwrap().clone()
            }
            fn set(&self, apply: Apply) {
                *self.apply.lock().unwrap() = apply;
            }
            /// Another client changes the table.
            fn change(&self, f: impl FnOnce(&mut DdlContext)) {
                f(&mut self.ctx.lock().unwrap());
            }
        }

        #[async_trait]
        impl SessionBase for DdlSession {
            fn server_version(&self) -> String {
                "ddl".into()
            }
            async fn list_schemas(&self) -> AppResult<Vec<String>> {
                Ok(vec![])
            }
            async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
                Ok(vec![])
            }
            async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
                Ok(RowCount::Exact(0))
            }
            fn canceller(&self) -> Arc<dyn Canceller> {
                Arc::new(CountingCanceller(self.cancels.clone(), Duration::ZERO))
            }
            async fn close(&self) -> AppResult<()> {
                Ok(())
            }
            async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn list_databases(&self) -> AppResult<Vec<String>> {
                Ok(vec![])
            }
        }

        #[async_trait]
        impl Session for DdlSession {
            fn dialect(&self) -> Dialect {
                Dialect::Postgres
            }
            async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
                Err(AppError::new(ErrorKind::Invalid, "ddl"))
            }
            async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
                Ok(vec![])
            }
            async fn table_identity(&self, _: &ObjectRef) -> AppResult<Option<String>> {
                Ok(self.ctx.lock().unwrap().info.identity.clone())
            }
            async fn ddl_context(&self, _: &ObjectRef) -> AppResult<DdlContext> {
                self.reads.fetch_add(1, SeqCst);
                let _hold = self.hold.lock().await;
                let mut ctx = self.ctx.lock().unwrap().clone();
                if let Some(identity) = self.context_identity.lock().unwrap().clone() {
                    ctx.info.identity = Some(identity);
                }
                Ok(ctx)
            }
            async fn apply_ddl_cancellable(
                &self,
                ctx: &DdlContext,
                plan: &DdlPlan,
                cancel: &StatementCancel,
            ) -> AppResult<StructureOutcome> {
                self.applied.lock().unwrap().push(plan.statements.clone());
                self.planned_on.lock().unwrap().push(ctx.clone());
                let apply = *self.apply.lock().unwrap();
                match apply {
                    Apply::Done => Ok(StructureOutcome {
                        applied: true,
                        failed_index: None,
                        error: None,
                        committed: 0,
                    }),
                    Apply::Refused => Ok(StructureOutcome {
                        applied: false,
                        failed_index: Some(0),
                        error: Some(AppError::new(ErrorKind::Query, "permission denied")),
                        committed: 0,
                    }),
                    Apply::Lost => Err(AppError::new(
                        ErrorKind::ConnectionLost,
                        "connection to db.internal.example:5432 failed",
                    )),
                    Apply::Interrupted => Err(AppError::new(
                        ErrorKind::Connection,
                        "COMMIT failed: broken pipe (admin_user@db.internal.example)",
                    )),
                    Apply::StatementInterrupted => Err(AppError::new(
                        ErrorKind::Connection,
                        ddl::TRUNCATE_INTERRUPTED,
                    )),
                    // A backend between two statements: the cancel request does nothing,
                    // only the requested cancel stops the commit.
                    Apply::UntilRequested => {
                        self.waiting.store(true, SeqCst);
                        while !cancel.is_requested() {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        Err(AppError::new(ErrorKind::Cancelled, "commit cancelled"))
                    }
                    Apply::UntilCancelled => {
                        self.waiting.store(true, SeqCst);
                        while self.cancels.load(SeqCst) == 0 {
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        Err(AppError::new(ErrorKind::Cancelled, "query cancelled"))
                    }
                    Apply::Panics => panic!("the fake session panics"),
                }
            }
        }

        fn column(name: &str, type_name: &str, nullable: bool) -> ColumnInfo {
            ColumnInfo {
                name: name.into(),
                type_name: type_name.into(),
                base_type: type_name.into(),
                nullable,
                default: None,
                auto_increment: false,
                generated: false,
                binary: false,
                comment: None,
            }
        }

        fn items() -> ObjectRef {
            obj(Some("public"), "items")
        }

        /// `public.items(id, name, note)`: a primary key and a plain index on `name`.
        fn items_info() -> TableInfo {
            let index = |name: &str, column: &str, primary: bool| IndexInfo {
                name: name.into(),
                columns: vec![column.into()],
                unique: primary,
                primary,
                definition: None,
                owner: None,
            };
            TableInfo {
                object: items(),
                kind: ObjectKind::Table,
                columns: vec![
                    column("id", "integer", false),
                    column("name", "text", false),
                    column("note", "text", true),
                ],
                primary_key: vec!["id".into()],
                indexes: vec![
                    index("items_pkey", "id", true),
                    index("items_name_idx", "name", false),
                ],
                foreign_keys: vec![],
                row_key: Some(vec!["id".into()]),
                has_rowid: false,
                identity: None,
                order_key: Vec::new(),
            }
        }

        /// A workspace (PostgreSQL, tagged local) whose browse connection is a [`DdlSession`].
        fn ddl_workspace(fx: &Fx) -> Arc<DdlSession> {
            let session = Arc::new(DdlSession {
                ctx: Mutex::new(DdlContext {
                    info: TableInfo {
                        identity: Some(TAB_IDENTITY.into()),
                        ..items_info()
                    },
                    dialect: DialectContext::Postgres(PgContext {
                        constraint_indexes: vec!["items_pkey".into()],
                        ..PgContext::default()
                    }),
                }),
                context_identity: Mutex::new(None),
                hold: Arc::default(),
                reads: AtomicUsize::new(0),
                applied: Mutex::new(Vec::new()),
                planned_on: Mutex::new(Vec::new()),
                apply: Mutex::new(Apply::Done),
                waiting: AtomicBool::new(false),
                cancels: Arc::default(),
            });
            insert_stub_workspace(&fx.mgr, WS, session.clone());
            session
        }

        fn configure(fx: &Fx, f: impl FnOnce(&mut ConnectionConfig)) {
            f(&mut fx.mgr.state().workspaces.get_mut(WS).unwrap().config);
        }

        fn prod(fx: &Fx) {
            configure(fx, |c| c.env_tag = EnvTag::Prod);
        }

        fn patch(name: &str, patch: ColumnPatch) -> AlterOp {
            AlterOp::AlterColumn {
                name: name.into(),
                patch,
            }
        }

        /// A comment on `note` and the drop of `items_name_idx`: two statements.
        fn two_ops() -> Vec<AlterOp> {
            vec![
                patch(
                    "note",
                    ColumnPatch {
                        comment: Some("hello".into()),
                        ..Default::default()
                    },
                ),
                AlterOp::DropIndex {
                    name: "items_name_idx".into(),
                },
            ]
        }

        /// The whole preview: what the interface shows and sends back as approved.
        async fn seen(fx: &Fx, ops: &[AlterOp]) -> StructurePreview {
            fx.mgr.structure_preview(WS, &items(), ops).await.unwrap()
        }

        async fn preview(fx: &Fx, ops: &[AlterOp]) -> Vec<String> {
            seen(fx, ops).await.statements
        }

        /// A preview of `statements` without a note, in one transaction: what the fake
        /// PostgreSQL table gives unless a test adds an index to a dropped column.
        fn approval(statements: &[String]) -> StructurePreview {
            StructurePreview {
                statements: statements.to_vec(),
                transactional: true,
                notes: vec![],
            }
        }

        /// The preview the panel would show for `ops` on the fake table as it is now,
        /// planned without a read through the manager (a plan that fails gives a preview
        /// that cannot match: the commit then fails on its own plan first).
        fn planned(s: &DdlSession, ops: &[AlterOp]) -> StructurePreview {
            let ctx = s.ctx.lock().unwrap().clone();
            ddl::plan(&ctx, ops).map_or_else(
                |_| approval(&["-- not plannable".to_string()]),
                |p| p.preview(),
            )
        }

        async fn commit(
            fx: &Fx,
            ops: &[AlterOp],
            confirmed: bool,
            approved: Option<&StructurePreview>,
        ) -> AppResult<StructureOutcome> {
            fx.mgr
                .structure_apply(WS, &items(), ops, confirmed, approved)
                .await
        }

        /// Starts a commit of [`two_ops`] that the test leaves in flight.
        fn start_commit(
            fx: &Fx,
            s: &DdlSession,
        ) -> tokio::task::JoinHandle<AppResult<StructureOutcome>> {
            let mgr = fx.mgr.clone();
            let seen = planned(s, &two_ops());
            tokio::spawn(async move {
                mgr.structure_apply(WS, &items(), &two_ops(), false, Some(&seen))
                    .await
            })
        }

        async fn until(cond: impl Fn() -> bool) {
            tokio::time::timeout(WAIT, async {
                while !cond() {
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            })
            .await
            .expect("the awaited state was reached");
        }

        fn slot_free(fx: &Fx) -> bool {
            fx.mgr.state().workspaces[WS].applying.is_none()
        }

        fn key(name: &str) -> (Option<String>, String) {
            (Some("public".into()), name.into())
        }

        /// Caches the metadata of `names` and the catalog of `public`.
        fn seed_caches(fx: &Fx, names: &[&str]) {
            {
                let mut st = fx.mgr.state();
                let ws = st.workspaces.get_mut(WS).unwrap();
                for name in names {
                    let info = TableInfo {
                        identity: Some(TAB_IDENTITY.into()),
                        ..items_info()
                    };
                    ws.table_info.insert(key(name), Arc::new(info));
                }
            }
            let catalog = Arc::new(Catalog {
                schema: Some("public".into()),
                tables: vec![],
            });
            let generation = fx.mgr.catalogs.generation(WS);
            fx.mgr
                .catalogs
                .put(WS, Some("public"), generation, catalog, || true);
        }

        fn cached(fx: &Fx, name: &str) -> bool {
            fx.mgr.state().workspaces[WS]
                .table_info
                .contains_key(&key(name))
        }

        fn catalog_cached(fx: &Fx) -> bool {
            fx.mgr.catalogs.get(WS, Some("public")).is_some()
        }

        #[tokio::test]
        async fn unconfirmed_structure_commit_on_prod_is_refused_before_reading() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            prod(&fx);
            seed_caches(&fx, &["items"]);
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::ConfirmationRequired, "0,1")
            );
            // Saying which statements were seen does not stand for the confirmation.
            let seen = vec!["DROP INDEX x".to_string()];
            let e = commit(&fx, &two_ops(), false, Some(&approval(&seen)))
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
            // Nothing was read, run, taken or forgotten.
            assert_eq!(s.reads(), 0);
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
            assert!(cached(&fx, "items") && catalog_cached(&fx));
            // Confirmed, with the statements of the preview: they run.
            let shown = preview(&fx, &two_ops()).await;
            let o = commit(&fx, &two_ops(), true, Some(&approval(&shown)))
                .await
                .unwrap();
            assert!(o.applied, "{o:?}");
            assert_eq!(s.applied(), vec![shown]);
        }

        /// #725: a structure tab opened on database `a` while the workspace is on `b` (it
        /// switched since): its preview and its commit are refused before anything is read,
        /// confirmed or not, on a protected connection or not; nothing is run. The same
        /// commit naming `b` runs.
        #[tokio::test]
        async fn a_structure_commit_for_another_database_is_refused_before_reading() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let shown = preview(&fx, &two_ops()).await;
            let reads = s.reads();
            {
                let mut st = fx.mgr.state();
                let ws = st.workspaces.get_mut(WS).unwrap();
                ws.opened_database = Some("a".into());
                ws.database = Some("b".into());
            }
            let refused = |r: AppResult<()>, what: &str| {
                let e = r.expect_err(what);
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, TAB_ON_OTHER_DATABASE),
                    "{what}"
                );
            };
            let (table, ops, approved) = (items(), two_ops(), approval(&shown));
            let target = target_of(&fx.mgr, WS);
            let target = Some(target.as_str());
            for tab in [Some("a"), None] {
                let p = fx
                    .mgr
                    .structure_preview_on(WS, &TabPlace::new(tab, target), &table, &ops)
                    .await;
                refused(p.map(drop), "preview");
                for (confirmed, tag) in [(true, EnvTag::Local), (false, EnvTag::Prod)] {
                    configure(&fx, |c| c.env_tag = tag);
                    let c = fx
                        .mgr
                        .structure_apply_on(WS, &TabPlace::new(tab, target), &table, &ops, confirmed, Some(&approved))
                        .await;
                    refused(c.map(drop), "commit");
                }
            }
            assert_eq!(s.reads(), reads, "nothing was read");
            assert!(s.applied().is_empty(), "nothing was run");
            assert!(slot_free(&fx));
            configure(&fx, |c| c.env_tag = EnvTag::Local);
            let o = fx
                .mgr
                .structure_apply_on(
                    WS,
                    &TabPlace::new(Some("b"), target),
                    &items(),
                    &two_ops(),
                    true,
                    Some(&approval(&shown)),
                )
                .await
                .unwrap();
            assert!(o.applied, "{o:?}");
            assert_eq!(s.applied(), vec![shown]);
        }

        /// A structure change is never lighter than a write, whatever it changes, and no
        /// statement of its plan is anything else; the mode decides as for `changes_apply`.
        #[tokio::test]
        async fn every_structure_change_is_confirmed_as_a_write() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            prod(&fx);
            let ops = vec![
                patch(
                    "note",
                    ColumnPatch {
                        comment: Some("only a comment".into()),
                        ..Default::default()
                    },
                ),
                AlterOp::AddIndex {
                    index: NewIndex {
                        name: "items_note_idx".into(),
                        columns: vec!["note".into()],
                        unique: false,
                    },
                },
                AlterOp::RenameTable {
                    name: "items2".into(),
                },
            ];
            let e = commit(&fx, &ops, false, Some(&planned(&s, &ops))).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::ConfirmationRequired, "0,1,2")
            );
            let shown = preview(&fx, &ops).await;
            assert!(!shown.is_empty());
            for sql in &shown {
                assert_eq!(
                    safety::classify(Dialect::Postgres, sql),
                    safety::StatementClass::Write,
                    "{sql}"
                );
            }
            // Confirm-all, on any environment.
            configure(&fx, |c| {
                c.env_tag = EnvTag::Local;
                c.safe_mode = Some(SafeMode::ConfirmAll);
            });
            let e = commit(&fx, &ops, false, Some(&planned(&s, &ops))).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::ConfirmationRequired, "0,1,2")
            );
            assert!(s.applied().is_empty());
            // Safe mode switched off for the connection: no confirmation, as for row commits.
            configure(&fx, |c| {
                c.env_tag = EnvTag::Prod;
                c.safe_mode = Some(SafeMode::Off);
            });
            let o = commit(&fx, &ops, false, Some(&planned(&s, &ops))).await.unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![shown]);
        }

        /// What runs is what was approved: the table is read again at the commit, and when
        /// the statements planned on it are not the approved ones, nothing runs.
        #[tokio::test]
        async fn a_table_changed_since_the_preview_is_refused_and_nothing_runs() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            prod(&fx);
            // A third index, dropped too: the drops follow the table's index order.
            s.change(|ctx| {
                let mut note = ctx.info.indexes[1].clone();
                note.name = "items_note_idx".into();
                note.columns = vec!["note".into()];
                ctx.info.indexes.push(note);
            });
            let mut ops = two_ops();
            ops.push(AlterOp::DropIndex {
                name: "items_note_idx".into(),
            });
            let shown = preview(&fx, &ops).await;
            // Meanwhile another client re-created the indexes in the other order: same
            // changes, other SQL. (A constraint taking an index is refused outright, #639.)
            s.change(|ctx| ctx.info.indexes.swap(1, 2));
            seed_caches(&fx, &["items"]);
            let e = commit(&fx, &ops, true, Some(&approval(&shown)))
                .await
                .unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED)
            );
            assert_eq!(
                STRUCTURE_CHANGED,
                "the table changed since this commit was reviewed: review the changes again"
            );
            assert!(s.applied().is_empty(), "nothing ran");
            assert!(slot_free(&fx));
            // The interface reads the table again: nothing cached about it is kept.
            assert!(!cached(&fx, "items") && !catalog_cached(&fx));
            // Any difference counts: fewer, more, reordered, padded, none.
            let now = preview(&fx, &ops).await;
            assert_eq!(now.len(), 3);
            assert_ne!(now, shown);
            let wrong: Vec<Vec<String>> = vec![
                now[..1].to_vec(),
                [now.clone(), vec!["DROP TABLE \"public\".\"items\"".into()]].concat(),
                now.iter().rev().cloned().collect(),
                now.iter().map(|sql| format!("{sql} ")).collect(),
                vec![],
            ];
            for approved in &wrong {
                let e = commit(&fx, &ops, true, Some(&approval(approved)))
                    .await
                    .unwrap_err();
                assert_eq!(e.message, STRUCTURE_CHANGED, "{approved:?}");
            }
            assert!(
                s.applied().is_empty(),
                "the approved list is compared, never run"
            );
            // The statements of the table as it is now, approved: exactly those run.
            let o = commit(&fx, &ops, true, Some(&approval(&now)))
                .await
                .unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![now]);
        }

        /// The plan also follows the column order, and a call that needs no confirmation is
        /// held to the statements it says were seen.
        #[tokio::test]
        async fn a_reordered_table_is_refused_without_safe_mode_too() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let nullable = |on: bool| ColumnPatch {
                nullable: Some(on),
                ..Default::default()
            };
            let ops = vec![
                patch("name", nullable(true)),
                patch("note", nullable(false)),
            ];
            let shown = preview(&fx, &ops).await;
            s.change(|ctx| ctx.info.columns.swap(1, 2));
            let e = commit(&fx, &ops, false, Some(&approval(&shown)))
                .await
                .unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED)
            );
            assert!(s.applied().is_empty());
            // Without the preview that was seen, nothing runs (#560 gate 3); with the
            // preview of the table as it is now, the commit runs it.
            let e = commit(&fx, &ops, false, None).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_APPROVAL_MISSING)
            );
            assert!(s.applied().is_empty());
            let now = seen(&fx, &ops).await;
            let o = commit(&fx, &ops, false, Some(&now)).await.unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![now.statements]);
        }

        #[tokio::test]
        async fn a_commit_without_its_statements_is_refused_before_reading() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            // Confirmed or not, on any environment (#560 gate 3: no call runs a plan that
            // was not shown).
            for (tag, confirmed) in [
                (EnvTag::Local, true),
                (EnvTag::Prod, true),
                (EnvTag::Local, false),
                (EnvTag::Prod, false),
            ] {
                configure(&fx, |c| c.env_tag = tag);
                let e = commit(&fx, &two_ops(), confirmed, None).await.unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, STRUCTURE_APPROVAL_MISSING)
                );
            }
            assert_eq!(s.reads(), 0);
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
        }

        #[tokio::test]
        async fn structure_commit_shares_the_commit_slot() {
            use crate::driver::dml::{EditValue, RowChange, RowKey};
            let fx = fixture();
            let s = ddl_workspace(&fx);
            // A row commit holds the slot: the structure commit is refused and reads nothing.
            let running = Arc::new(ApplyCtl::default());
            fx.mgr.state().workspaces.get_mut(WS).unwrap().applying = Some(running.clone());
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, COMMIT_ALREADY_RUNNING)
            );
            assert_eq!(s.reads(), 0);
            let still = fx.mgr.state().workspaces[WS].applying.clone();
            assert!(still.is_some_and(|c| Arc::ptr_eq(&c, &running)));
            assert!(!running.finished.load(SeqCst));
            fx.mgr.state().workspaces.get_mut(WS).unwrap().applying = None;
            // A structure commit holds it: a row commit and a second structure commit are
            // refused, and the running one stays cancellable.
            s.set(Apply::UntilCancelled);
            let task = start_commit(&fx, &s);
            until(|| s.waiting.load(SeqCst)).await;
            let changes = [RowChange::Update {
                key: RowKey(vec![("id".into(), CellValue::Int(1))]),
                set: vec![("name".into(), EditValue::Text("z".into()))],
            }];
            let e = fx
                .mgr
                .changes_apply(WS, &items(), &changes, true)
                .await
                .unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, COMMIT_ALREADY_RUNNING)
            );
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!(e.message, COMMIT_ALREADY_RUNNING);
            assert_eq!(
                s.applied().len(),
                1,
                "only the first commit reached the session"
            );
            assert!(!slot_free(&fx));
            fx.mgr.changes_cancel(WS).await.unwrap();
            assert_eq!(task.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            assert!(slot_free(&fx));
        }

        /// Gate 2 of #560: the Cancel reaches the driver as a requested cancel too, which it
        /// checks between two statements (where a cancel request to the server does nothing).
        #[tokio::test]
        async fn changes_cancel_is_requested_for_the_driver_between_statements() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            s.set(Apply::UntilRequested);
            let task = start_commit(&fx, &s);
            until(|| s.waiting.load(SeqCst)).await;
            fx.mgr.changes_cancel(WS).await.unwrap();
            let e = task.await.unwrap().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            assert!(slot_free(&fx));
        }

        #[tokio::test]
        async fn changes_cancel_stops_a_structure_commit() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            s.set(Apply::UntilCancelled);
            let task = start_commit(&fx, &s);
            until(|| s.waiting.load(SeqCst)).await;
            fx.mgr.changes_cancel(WS).await.unwrap();
            let e = task.await.unwrap().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            assert!(s.cancels.load(SeqCst) >= 1);
            assert!(slot_free(&fx));
        }

        /// A cancel while the table is still being read reaches the connection (a read stuck
        /// behind a lock must not hold the commit slot), and the commit stops before any
        /// statement whatever the read then answers.
        #[tokio::test]
        async fn cancel_during_the_read_reaches_the_connection_and_runs_nothing() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let reading = s.hold.clone().lock_owned().await;
            let task = start_commit(&fx, &s);
            until(|| s.reads() == 1).await;
            let cancel = {
                let mgr = fx.mgr.clone();
                tokio::spawn(async move { mgr.changes_cancel(WS).await })
            };
            until(|| s.cancels.load(SeqCst) >= 1).await;
            // This fake read ignores its cancel and answers: the commit still stops.
            drop(reading);
            let e = task.await.unwrap().unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Cancelled, "commit cancelled")
            );
            cancel.await.unwrap().unwrap();
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
        }

        /// Commits and a reconnect never overlap: while the workspace reconnects, a structure
        /// commit (and a row commit, through the same check) is refused before anything.
        #[tokio::test]
        async fn structure_commit_is_refused_while_the_workspace_reconnects() {
            use crate::driver::dml::{EditValue, RowChange, RowKey};
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let reconnecting = |on: bool| {
                fx.mgr.state().workspaces.get_mut(WS).unwrap().reconnecting = on;
            };
            reconnecting(true);
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, RECONNECT_RUNNING)
            );
            let changes = [RowChange::Update {
                key: RowKey(vec![("id".into(), CellValue::Int(1))]),
                set: vec![("name".into(), EditValue::Text("z".into()))],
            }];
            let e = fx
                .mgr
                .changes_apply(WS, &items(), &changes, true)
                .await
                .unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, RECONNECT_RUNNING)
            );
            assert_eq!(s.reads(), 0);
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
            // The reconnect over, the workspace commits again.
            reconnecting(false);
            let o = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap();
            assert!(o.applied);
        }

        /// The approval covers everything the user was shown, not only the SQL text: a
        /// warning that appeared since (here an index the `DROP COLUMN` now takes with it,
        /// for the same statement) or a lost all-or-nothing guarantee refuses the commit.
        #[tokio::test]
        async fn a_warning_that_appeared_since_the_preview_is_refused() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            prod(&fx);
            let ops = vec![AlterOp::DropColumn {
                name: "note".into(),
            }];
            let shown = seen(&fx, &ops).await;
            assert!(shown.notes.is_empty() && shown.transactional);
            // Meanwhile another client indexes the column.
            s.change(|ctx| {
                ctx.info.indexes.push(IndexInfo {
                    name: "items_note_idx".into(),
                    columns: vec!["note".into()],
                    unique: false,
                    primary: false,
                    definition: None,
                    owner: None,
                })
            });
            let now = seen(&fx, &ops).await;
            assert_eq!(now.statements, shown.statements, "the same SQL text");
            assert_eq!(
                now.notes,
                vec![DdlNote::IndexesAffected {
                    names: vec!["items_note_idx".into()]
                }]
            );
            let e = commit(&fx, &ops, true, Some(&shown)).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, STRUCTURE_CHANGED)
            );
            let not_atomic = StructurePreview {
                transactional: false,
                ..now.clone()
            };
            let e = commit(&fx, &ops, true, Some(&not_atomic))
                .await
                .unwrap_err();
            assert_eq!(e.message, STRUCTURE_CHANGED);
            assert!(s.applied().is_empty(), "nothing ran");
            assert!(slot_free(&fx));
            // Shown with its warning and approved: it runs.
            let o = commit(&fx, &ops, true, Some(&now)).await.unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![now.statements]);
        }

        /// A workspace closed while its commit runs is forgotten for good: the end of the
        /// commit does not make a catalog entry for it again.
        #[tokio::test]
        async fn a_workspace_closed_during_the_commit_leaves_no_catalog_entry() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            s.set(Apply::UntilCancelled);
            let task = start_commit(&fx, &s);
            until(|| s.waiting.load(SeqCst)).await;
            fx.mgr.close_workspace(WS).await.unwrap();
            assert_eq!(task.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            assert_eq!(fx.mgr.catalogs.generation(WS), 0);
            assert!(fx.mgr.catalogs.get(WS, Some("public")).is_none());
        }

        #[tokio::test]
        async fn preview_and_apply_share_one_plan() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let p = fx
                .mgr
                .structure_preview(WS, &items(), &two_ops())
                .await
                .unwrap();
            assert_eq!(p.statements.len(), 2);
            assert!(p.transactional);
            // A preview reads the table (never a cache) and runs nothing.
            assert_eq!(s.reads(), 1);
            assert!(s.applied().is_empty());
            let again = preview(&fx, &two_ops()).await;
            assert_eq!(again, p.statements);
            assert_eq!(s.reads(), 2);
            let o = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap();
            assert!(o.applied);
            // The commit read the table again and ran the statements of the preview, handing
            // the driver the context they were written from.
            assert_eq!(s.reads(), 3);
            assert_eq!(s.applied(), vec![p.statements]);
            let read = s.ctx.lock().unwrap().clone();
            assert_eq!(*s.planned_on.lock().unwrap(), vec![read]);
        }

        /// A typed type or default reaches the statements as typed: nothing between the wire
        /// type and the plan trims or rewrites it, so what `ddl::fragment` checked is what runs.
        #[tokio::test]
        async fn typed_fragments_reach_the_statements_byte_for_byte() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let add = |type_name: &str, default: &str| {
                vec![AlterOp::AddColumn {
                    column: NewColumn {
                        name: "price".into(),
                        type_name: type_name.into(),
                        nullable: false,
                        default: ColumnDefault::Expression(default.into()),
                        comment: None,
                    },
                }]
            };
            let (type_name, default) = ("numeric(12,  2)", "'  a  B '");
            let ops = add(type_name, default);
            let shown = preview(&fx, &ops).await;
            assert!(
                shown
                    .iter()
                    .any(|sql| sql.contains(type_name) && sql.contains(default)),
                "{shown:?}"
            );
            let o = commit(&fx, &ops, false, Some(&approval(&shown)))
                .await
                .unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![shown]);
            // A padded fragment is refused as it is, not trimmed into an accepted one.
            for ops in [add(" integer", "0"), add("integer", "0 ")] {
                let e = commit(&fx, &ops, false, Some(&planned(&s, &ops))).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert!(e.message.starts_with("change 0: "), "{}", e.message);
            }
            assert_eq!(s.applied().len(), 1);
        }

        #[tokio::test]
        async fn caches_dropped_after_success_and_failure() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let rename = vec![AlterOp::RenameTable {
                name: "items2".into(),
            }];
            let seed = || seed_caches(&fx, &["items", "items2", "other"]);
            let dropped =
                || !cached(&fx, "items") && !cached(&fx, "items2") && !catalog_cached(&fx);
            // A preview leaves the caches alone.
            seed();
            assert_eq!(preview(&fx, &rename).await.len(), 1);
            assert!(cached(&fx, "items") && cached(&fx, "items2") && catalog_cached(&fx));
            // Applied: the old and the new name are forgotten, and the catalogs.
            let o = commit(&fx, &rename, false, Some(&planned(&s, &rename))).await.unwrap();
            assert!(o.applied);
            assert!(dropped());
            assert!(cached(&fx, "other"), "other tables keep their metadata");
            // Refused by the server: the outcome says which statement, and the same is forgotten.
            s.set(Apply::Refused);
            seed();
            let o = commit(&fx, &rename, false, Some(&planned(&s, &rename))).await.unwrap();
            assert!(!o.applied);
            assert_eq!((o.failed_index, o.committed), (Some(0), 0));
            assert_eq!(o.error.map(|e| e.kind), Some(ErrorKind::Query));
            assert!(dropped());
            // A change that no longer applies: the cached table is stale too.
            seed();
            let gone = vec![AlterOp::DropColumn {
                name: "gone".into(),
            }];
            let e = commit(&fx, &gone, false, Some(&planned(&s, &gone))).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert!(!cached(&fx, "items") && !catalog_cached(&fx));
            assert!(slot_free(&fx));
        }

        #[tokio::test]
        async fn plan_refusal_keeps_its_change_index() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let mut ops = two_ops();
            ops.push(AlterOp::DropColumn {
                name: "gone".into(),
            });
            let shown = fx
                .mgr
                .structure_preview(WS, &items(), &ops)
                .await
                .unwrap_err();
            assert_eq!(shown.kind, ErrorKind::Invalid);
            assert!(shown.message.starts_with("change 2: "), "{}", shown.message);
            let e = commit(&fx, &ops, false, Some(&planned(&s, &ops))).await.unwrap_err();
            assert_eq!((e.kind, &e.message), (ErrorKind::Invalid, &shown.message));
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
            // A name in a refusal stays quoted and cut (`ddl::validate`), whatever was sent.
            let long = vec![AlterOp::DropColumn {
                name: format!("{}\u{202e}", "x".repeat(5000)),
            }];
            let e = commit(&fx, &long, false, Some(&planned(&s, &long))).await.unwrap_err();
            assert!(e.message.starts_with("change 0: "));
            assert!(e.message.chars().count() < 150, "{}", e.message.len());
        }

        #[tokio::test]
        async fn lost_connection_marks_browse_lost() {
            for (apply, kind) in [
                (Apply::Lost, ErrorKind::ConnectionLost),
                (Apply::Interrupted, ErrorKind::Connection),
            ] {
                let fx = fixture();
                let s = ddl_workspace(&fx);
                s.set(apply);
                seed_caches(&fx, &["items"]);
                let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
                // Neither applied nor failed: the structure may or may not have changed.
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (kind, STRUCTURE_OUTCOME_UNKNOWN)
                );
                assert!(e.message.contains("may or may not have changed"));
                assert!(!e.message.contains("fail"), "{}", e.message);
                assert!(!e.message.contains("db.internal"), "{}", e.message);
                assert!(fx.mgr.state().workspaces[WS].browse_lost);
                assert_eq!(s.applied().len(), 1, "a commit is never retried");
                assert!(slot_free(&fx));
                assert!(!cached(&fx, "items") && !catalog_cached(&fx));
            }
        }

        // ---- Table actions (Task 11): truncate and drop through the same path.

        /// The identity the fake table carries and the tab "read".
        const TAB_IDENTITY: &str = "srv/1";
        const DROP: ddl::TableAction = ddl::TableAction::Drop { cascade: false };
        const TRUNCATE_CASCADE: ddl::TableAction = ddl::TableAction::Truncate {
            cascade: true,
            restart_identity: false,
        };

        async fn action_seen(fx: &Fx, action: &ddl::TableAction) -> StructurePreview {
            fx.mgr
                .table_action_preview(WS, &items(), action)
                .await
                .unwrap()
        }

        async fn act(
            fx: &Fx,
            action: &ddl::TableAction,
            confirmed: bool,
            approved: Option<&StructurePreview>,
        ) -> AppResult<StructureOutcome> {
            fx.mgr
                .table_action_apply(WS, &items(), action, confirmed, Some(TAB_IDENTITY), approved)
                .await
        }

        #[tokio::test]
        async fn table_action_on_prod_needs_confirmation() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            prod(&fx);
            seed_caches(&fx, &["items"]);
            // The statements the dialog showed, without the confirmation: refused before
            // anything is read, run, taken or forgotten.
            let shown = StructurePreview {
                statements: vec!["DROP TABLE \"public\".\"items\"".into()],
                transactional: true,
                notes: vec![],
            };
            let e = act(&fx, &DROP, false, Some(&shown)).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::ConfirmationRequired, "0")
            );
            assert_eq!(s.reads(), 0);
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
            assert!(cached(&fx, "items") && catalog_cached(&fx));
            // Confirmed: the shown statement runs, and the table's caches go.
            assert_eq!(action_seen(&fx, &DROP).await, shown);
            let o = act(&fx, &DROP, true, Some(&shown)).await.unwrap();
            assert!(o.applied, "{o:?}");
            assert_eq!(s.applied(), vec![shown.statements.clone()]);
            assert!(!cached(&fx, "items") && !catalog_cached(&fx));
            assert!(slot_free(&fx));
        }

        /// #791 / #790 for table actions: a table that is not the one the tab read (dropped
        /// and created again), another server, or no identity at all is refused before the
        /// safe mode question, with the grid commit's messages; nothing is read, run or
        /// forgotten. The plan made from the context is checked too.
        #[tokio::test]
        async fn table_action_refuses_another_table_or_server() {
            for action in [DROP, TRUNCATE_CASCADE] {
                let fx = fixture();
                let s = ddl_workspace(&fx);
                prod(&fx);
                seed_caches(&fx, &["items"]);
                let seen = action_seen(&fx, &action).await;
                let run = |identity: Option<&'static str>, confirmed: bool| {
                    let (fx, action, seen) = (&fx, &action, &seen);
                    async move {
                        fx.mgr
                            .table_action_apply(WS, &items(), action, confirmed, identity, Some(seen))
                            .await
                    }
                };
                for confirmed in [false, true] {
                    // Recreated: same server, other table part.
                    let e = run(Some("srv/0"), confirmed).await.unwrap_err();
                    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::TABLE_REPLACED));
                    // Another server.
                    let e = run(Some("other/1"), confirmed).await.unwrap_err();
                    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::SERVER_CHANGED));
                    // Not identified.
                    let e = run(None, confirmed).await.unwrap_err();
                    assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TABLE_NOT_IDENTIFIED));
                }
                assert_eq!(s.reads(), 1, "only the preview read the table");
                assert!(s.applied().is_empty());
                assert!(slot_free(&fx));
                // The refusal drops the table's cached metadata, like a refused row commit.
                assert!(!cached(&fx, "items"));
                // The table the tab read, confirmed: runs.
                let o = run(Some(TAB_IDENTITY), true).await.unwrap();
                assert!(o.applied, "{o:?}");
                assert_eq!(s.applied().len(), 1);
            }
        }

        /// The table replaced between the identity check and the context read: the plan is
        /// made from the new table, refused, nothing run.
        #[tokio::test]
        async fn table_action_refuses_a_context_of_another_table() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let seen = action_seen(&fx, &DROP).await;
            // `table_identity` answers the tab's identity, `ddl_context` another one.
            *s.context_identity.lock().unwrap() = Some("srv/2".into());
            let e = act(&fx, &DROP, true, Some(&seen)).await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, dml::TABLE_REPLACED));
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
        }

        /// A CASCADE reaches tables the preview does not name (their foreign keys, child
        /// tables go too): the whole metadata cache of the workspace is forgotten; without
        /// CASCADE only the table's own entry.
        #[tokio::test]
        async fn cascade_table_action_forgets_every_cached_table() {
            let drop_cascade = ddl::TableAction::Drop { cascade: true };
            for action in [TRUNCATE_CASCADE, drop_cascade] {
                let fx = fixture();
                let _s = ddl_workspace(&fx);
                seed_caches(&fx, &["items", "orders"]);
                let seen = action_seen(&fx, &action).await;
                let o = act(&fx, &action, true, Some(&seen)).await.unwrap();
                assert!(o.applied, "{o:?}");
                assert!(!cached(&fx, "items") && !cached(&fx, "orders"), "{action:?}");
                assert!(!catalog_cached(&fx));
            }
            for action in [DROP, ddl::TableAction::Truncate { cascade: false, restart_identity: false }] {
                let fx = fixture();
                let _s = ddl_workspace(&fx);
                seed_caches(&fx, &["items", "orders"]);
                let seen = action_seen(&fx, &action).await;
                let o = act(&fx, &action, true, Some(&seen)).await.unwrap();
                assert!(o.applied, "{o:?}");
                assert!(!cached(&fx, "items") && cached(&fx, "orders"), "{action:?}");
            }
        }

        /// The dialog always shows the SQL: a table action without the preview it showed is
        /// refused whatever the safe mode, and one whose plan is no longer that preview
        /// (here: a note dropped, so the same SQL said less) runs nothing.
        #[tokio::test]
        async fn table_action_runs_exactly_the_approved_preview() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            for confirmed in [false, true] {
                let e = act(&fx, &DROP, confirmed, None).await.unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, TABLE_ACTION_APPROVAL_MISSING)
                );
            }
            assert_eq!(s.reads(), 0);
            let seen = action_seen(&fx, &TRUNCATE_CASCADE).await;
            assert_eq!(
                seen.statements,
                ["TRUNCATE TABLE \"public\".\"items\" CASCADE"]
            );
            assert!(seen.notes.contains(&DdlNote::Cascade));
            // The same SQL approved without its CASCADE note, or another action's SQL.
            let mut silent = seen.clone();
            silent.notes.retain(|n| *n != DdlNote::Cascade);
            let drop_seen = action_seen(&fx, &DROP).await;
            for approved in [&silent, &drop_seen] {
                let e = act(&fx, &TRUNCATE_CASCADE, true, Some(approved))
                    .await
                    .unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, STRUCTURE_CHANGED)
                );
            }
            assert!(s.applied().is_empty());
            let o = act(&fx, &TRUNCATE_CASCADE, false, Some(&seen)).await.unwrap();
            assert!(o.applied);
            assert_eq!(s.applied(), vec![seen.statements]);
        }

        /// The kind is the one the database reports at apply time, not the page's word.
        #[tokio::test]
        async fn table_action_on_a_view_is_refused_and_nothing_runs() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let seen = action_seen(&fx, &DROP).await;
            // Meanwhile the table became a view of the same name.
            s.change(|ctx| ctx.info.kind = ObjectKind::View);
            for e in [
                fx.mgr
                    .table_action_preview(WS, &items(), &DROP)
                    .await
                    .unwrap_err(),
                act(&fx, &DROP, true, Some(&seen)).await.unwrap_err(),
            ] {
                assert_eq!(e.kind, ErrorKind::Invalid);
                assert!(e.message.contains("is a view"), "{}", e.message);
            }
            assert!(s.applied().is_empty());
        }

        #[tokio::test]
        async fn table_action_outcome_unknown_when_the_connection_fails() {
            for (apply, kind) in [
                (Apply::Lost, ErrorKind::ConnectionLost),
                (Apply::Interrupted, ErrorKind::Connection),
            ] {
                let fx = fixture();
                let s = ddl_workspace(&fx);
                let seen = action_seen(&fx, &DROP).await;
                s.set(apply);
                let e = act(&fx, &DROP, false, Some(&seen)).await.unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (kind, TABLE_ACTION_OUTCOME_UNKNOWN)
                );
                assert!(!e.message.contains("db.internal"), "{}", e.message);
                assert!(fx.mgr.state().workspaces[WS].browse_lost);
                assert_eq!(s.applied().len(), 1, "never retried");
                // A refusal of the server is an outcome: known unchanged.
                let fx = fixture();
                let s = ddl_workspace(&fx);
                s.set(Apply::Refused);
                let o = act(&fx, &DROP, false, Some(&seen)).await.unwrap();
                assert!(!o.applied && o.failed_index == Some(0) && o.error.is_some());
            }
        }

        /// A cancel that interrupted a MySQL `TRUNCATE` is an unknown outcome in its own
        /// words (not "the connection failed"), and the browse connection stays usable.
        #[tokio::test]
        async fn interrupted_truncate_is_unknown_but_the_connection_is_not_lost() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let plain = ddl::TableAction::Truncate {
                cascade: false,
                restart_identity: false,
            };
            let seen = action_seen(&fx, &plain).await;
            s.set(Apply::StatementInterrupted);
            let e = act(&fx, &plain, true, Some(&seen)).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Connection, TABLE_ACTION_INTERRUPTED)
            );
            assert!(e.message.contains("may or may not"), "{}", e.message);
            assert!(!e.message.contains("connection failed"), "{}", e.message);
            assert!(!fx.mgr.state().workspaces[WS].browse_lost);
            assert!(slot_free(&fx));
        }

        #[tokio::test]
        async fn table_action_shares_the_commit_slot_and_its_cancel() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            let seen = action_seen(&fx, &DROP).await;
            s.set(Apply::UntilCancelled);
            let mgr = fx.mgr.clone();
            let approved = seen.clone();
            let task = tokio::spawn(async move {
                mgr.table_action_apply(WS, &items(), &DROP, false, Some(TAB_IDENTITY), Some(&approved))
                    .await
            });
            until(|| s.waiting.load(SeqCst)).await;
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!(e.message, COMMIT_ALREADY_RUNNING);
            let e = act(&fx, &DROP, false, Some(&seen)).await.unwrap_err();
            assert_eq!(e.message, COMMIT_ALREADY_RUNNING);
            fx.mgr.changes_cancel(WS).await.unwrap();
            assert_eq!(task.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            assert!(slot_free(&fx));
            assert_eq!(s.applied().len(), 1);
        }

        #[tokio::test]
        async fn slot_is_freed_when_the_session_panics() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            s.set(Apply::Panics);
            seed_caches(&fx, &["items"]);
            let joined = start_commit(&fx, &s).await;
            assert!(joined.unwrap_err().is_panic());
            assert!(slot_free(&fx));
            assert!(!cached(&fx, "items") && !catalog_cached(&fx));
            // The workspace commits again, rows or structure.
            s.set(Apply::Done);
            let o = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap();
            assert!(o.applied);
        }

        /// A driver that does not edit structure (the trait's defaults), and a context that
        /// is not of the session's dialect: refused before any statement.
        #[tokio::test]
        async fn connection_without_structure_editing_is_refused_before_any_statement() {
            let fx = fixture();
            let unavailable = ddl::not_available().message;
            meta_workspace(&fx, "w-meta");
            let e = fx
                .mgr
                .structure_preview("w-meta", &items(), &two_ops())
                .await
                .unwrap_err();
            assert_eq!((e.kind, &e.message), (ErrorKind::Invalid, &unavailable));
            let e = fx
                .mgr
                .structure_apply("w-meta", &items(), &two_ops(), false, Some(&approval(&["-".into()])))
                .await
                .unwrap_err();
            assert_eq!((e.kind, &e.message), (ErrorKind::Invalid, &unavailable));
            assert!(fx.mgr.state().workspaces["w-meta"].applying.is_none());
            let s = ddl_workspace(&fx);
            s.change(|ctx| ctx.dialect = DialectContext::Sqlite(SqliteContext::default()));
            let e = fx
                .mgr
                .structure_preview(WS, &items(), &two_ops())
                .await
                .unwrap_err();
            assert_eq!(e.message, unavailable);
            let e = commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err();
            assert_eq!((e.kind, &e.message), (ErrorKind::Invalid, &unavailable));
            assert!(s.applied().is_empty());
            assert!(slot_free(&fx));
            assert_eq!(
                fx.mgr
                    .structure_apply("nope", &items(), &two_ops(), false, None)
                    .await
                    .unwrap_err()
                    .kind,
                ErrorKind::NotFound
            );
        }

        /// The errors the manager makes itself name no table, column or index and hold
        /// nothing of the connection's settings. Mirror of their JSON:
        /// `src/lib/types.shape.test.ts` ("structure commit refusals").
        #[tokio::test]
        async fn structure_refusals_name_nothing_and_keep_their_wire_shape() {
            let fx = fixture();
            let s = ddl_workspace(&fx);
            configure(&fx, |c| {
                c.host = "db.internal.example".into();
                c.user = "admin_user".into();
                c.database = Some("payroll".into());
            });
            let shown = preview(&fx, &two_ops()).await;
            let mut made = vec![
                commit(&fx, &two_ops(), true, None).await.unwrap_err(),
                commit(&fx, &two_ops(), true, Some(&approval(&shown[..1])))
                    .await
                    .unwrap_err(),
            ];
            s.set(Apply::Lost);
            made.push(commit(&fx, &two_ops(), false, Some(&planned(&s, &two_ops()))).await.unwrap_err());
            for e in &made {
                for secret in ["items", "note", "db.internal", "admin_user", "payroll"] {
                    assert!(!e.message.contains(secret), "{}", e.message);
                }
                assert!(e.host.is_none());
            }
            assert_eq!(
                serde_json::to_string(&made[1]).unwrap(),
                r#"{"kind":"invalid","message":"the table changed since this commit was reviewed: review the changes again"}"#
            );
            assert_eq!(
                serde_json::to_string(&made[2]).unwrap(),
                r#"{"kind":"connectionLost","message":"the connection was lost during the structure commit: the structure may or may not have changed, reload the table to check"}"#
            );
        }
    }

    #[tokio::test]
    async fn ask_mode_without_password_is_auth_error() {
        let fx = fixture();
        // A non-local host: reaching the driver would yield a Connection error instead.
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Ask);
        c.host = "203.0.113.7".into();
        let saved = fx.mgr.save_connection(c.clone(), None, None).await.unwrap();
        let err = fx
            .mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "password required");
        let err = fx
            .mgr
            .test_connection(&c, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
    }

    #[tokio::test]
    async fn execute_batch_stops_at_error() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let c = Collector::new();
        fx.mgr
            .execute_batch(
                &sid,
                sql(&["select 1", "select * from nope", "select 2"]),
                false,
                c.sink(),
            )
            .await
            .unwrap();
        assert_eq!(
            c.all(),
            [
                "started0",
                "finished0",
                "started1",
                "failed1:Query",
                "batch:false"
            ]
        );
    }

    #[tokio::test]
    async fn sql_sessions_are_isolated() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let a = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let b = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        assert_ne!(a, b);
        let ca = Collector::new();
        fx.mgr
            .execute_batch(&a, sql(&["create temp table t(x)"]), false, ca.sink())
            .await
            .unwrap();
        assert_eq!(ca.all(), ["started0", "finished0", "batch:false"]);
        let cb = Collector::new();
        fx.mgr
            .execute_batch(&b, sql(&["select * from t"]), false, cb.sink())
            .await
            .unwrap();
        assert_eq!(cb.all(), ["started0", "failed0:Query", "batch:false"]);
    }

    #[tokio::test]
    async fn cancel_marks_batch_cancelled() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch = tokio::spawn(async move {
            mgr.execute_batch(&s, sql(&[INFINITE_CTE, "select 2"]), false, sink)
                .await
        });
        c.wait_for("started0").await;
        tokio::time::timeout(WAIT, fx.mgr.cancel(&sid))
            .await
            .expect("cancel timed out")
            .unwrap();
        tokio::time::timeout(WAIT, batch)
            .await
            .expect("batch did not stop")
            .unwrap()
            .unwrap();
        assert_eq!(c.all(), ["started0", "failed0:Cancelled", "batch:true"]);
        // The session stays usable after a cancel.
        let c2 = Collector::new();
        fx.mgr
            .execute_batch(&sid, sql(&["select 1"]), false, c2.sink())
            .await
            .unwrap();
        assert_eq!(c2.all(), ["started0", "finished0", "batch:false"]);
    }

    #[tokio::test]
    async fn concurrent_batch_on_same_session_is_rejected() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch = tokio::spawn(async move {
            mgr.execute_batch(&s, sql(&[INFINITE_CTE]), false, sink)
                .await
        });
        c.wait_for("started0").await;
        let err = fx
            .mgr
            .execute_batch(&sid, sql(&["select 1"]), false, |_| {})
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "a query is already running");
        tokio::time::timeout(WAIT, fx.mgr.cancel(&sid))
            .await
            .expect("cancel timed out")
            .unwrap();
        tokio::time::timeout(WAIT, batch)
            .await
            .expect("batch did not stop")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn close_workspace_closes_its_sql_sessions() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
        let err = fx
            .mgr
            .execute_batch(&sid, sql(&["select 1"]), false, |_| {})
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert_eq!(
            fx.mgr.browse(&ws.workspace_id).await.err().unwrap().kind,
            ErrorKind::NotFound
        );
        assert_eq!(
            fx.mgr
                .open_sql_session(&ws.workspace_id)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
    }

    /// Reconnect (#123): same workspace id, new browse connection, SQL sessions closed (a
    /// query tab opens a new one at its next run), table metadata dropped.
    #[tokio::test]
    async fn reconnect_workspace_reopens_its_connections_in_place() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let id = ws.workspace_id.as_str();
        let before = fx.mgr.browse(id).await.unwrap();
        let sid = fx.mgr.open_sql_session(id).await.unwrap();
        fx.mgr
            .table_info(id, &obj(Some("main"), "items"))
            .await
            .unwrap();

        let info = fx.mgr.reconnect_workspace(id).await.unwrap();
        assert_eq!(info.workspace_id, ws.workspace_id);
        assert_eq!(info.connection_id, ws.connection_id);
        assert_eq!(info.dialect, Some(Dialect::Sqlite));
        assert_eq!(info.capabilities, ws.capabilities);
        assert!(!info.server_version.is_empty());

        assert!(before.is_lost(), "the old browse connection is closed");
        let after = fx.mgr.browse(id).await.unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        let objs = after.list_objects(None).await.unwrap();
        assert!(objs.iter().any(|o| o.name == "items"), "{objs:?}");
        let err = fx
            .mgr
            .execute_batch(&sid, sql(&["select 1"]), false, |_| {})
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        {
            let st = fx.mgr.state();
            assert!(st.workspaces[id].sql_sessions.is_empty());
            assert!(st.workspaces[id].table_info.is_empty());
            assert!(!st.sessions.contains_key(&sid));
        }
        let fresh = fx.mgr.open_sql_session(id).await.unwrap();
        let c = Collector::new();
        fx.mgr
            .execute_batch(&fresh, sql(&["select 1"]), false, c.sink())
            .await
            .unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
        assert_eq!(
            fx.mgr.reconnect_workspace("nope").await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    /// The session's transport comes from its driver (#612), at the open and again at a
    /// reconnect: a SQLite file has none.
    #[tokio::test]
    async fn open_and_reconnect_report_the_session_security() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let none = SessionSecurity {
            tls: crate::driver::tls::TlsState::NotApplicable,
            ssh_tunnel: false,
        };
        assert_eq!(ws.security, none);
        let again = fx.mgr.reconnect_workspace(&ws.workspace_id).await.unwrap();
        assert_eq!(again.security, none);
    }

    /// A batch running when the workspace reconnects is cancelled first, not left behind.
    #[tokio::test]
    async fn reconnect_workspace_cancels_a_running_batch_first() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch = tokio::spawn(async move {
            mgr.execute_batch(&s, sql(&[INFINITE_CTE, "select 2"]), false, sink)
                .await
        });
        c.wait_for("started0").await;
        tokio::time::timeout(WAIT, fx.mgr.reconnect_workspace(&ws.workspace_id))
            .await
            .expect("reconnect timed out")
            .unwrap();
        tokio::time::timeout(WAIT, batch)
            .await
            .expect("batch did not stop")
            .unwrap()
            .unwrap();
        assert_eq!(c.all(), ["started0", "failed0:Cancelled", "batch:true"]);
    }

    /// A grid commit's outcome must never become unknown because of a reconnect: refused,
    /// and nothing is closed.
    #[tokio::test]
    async fn reconnect_workspace_is_refused_while_a_commit_runs() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let before = fx.mgr.browse(&ws).await.unwrap();
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let running = Arc::new(ApplyCtl::default());
        fx.mgr.state().workspaces.get_mut(&ws).unwrap().applying = Some(running.clone());
        let e = fx.mgr.reconnect_workspace(&ws).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_DURING_COMMIT)
        );
        assert!(!before.is_lost());
        assert!(Arc::ptr_eq(&before, &fx.mgr.browse(&ws).await.unwrap()));
        let c = Collector::new();
        fx.mgr
            .execute_batch(&sid, sql(&["select 1"]), false, c.sink())
            .await
            .unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
    }

    /// The guard holds both ways: while a reconnect runs (kept busy here by a statement that
    /// ignores cancellation), a grid commit is refused and writes nothing, and so are a
    /// second reconnect and a new SQL session. Once it ends, all of them work again.
    #[tokio::test]
    async fn a_commit_during_a_reconnect_is_refused_and_writes_nothing() {
        use crate::driver::dml::{EditValue, RowChange, RowKey};
        let fx = fixture();
        let (sid, _) = stubborn_session(&fx, Duration::from_millis(1500)).await;
        let ws = fx.mgr.state().workspaces.keys().next().unwrap().clone();
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["slow"]), false, sink).await });
        c.wait_for("started0").await;
        let reconnect = {
            let (mgr, ws) = (fx.mgr.clone(), ws.clone());
            tokio::spawn(async move { mgr.reconnect_workspace(&ws).await })
        };
        tokio::time::timeout(WAIT, async {
            while !fx.mgr.state().workspaces[&ws].reconnecting {
                tokio::time::sleep(POLL).await;
            }
        })
        .await
        .expect("the reconnect started");

        let items = obj(Some("main"), "items");
        let changes = [RowChange::Update {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
            set: vec![("name".into(), EditValue::Text("z".into()))],
        }];
        let e = fx
            .mgr
            .changes_apply(&ws, &items, &changes, true)
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_RUNNING)
        );
        assert!(fx.mgr.state().workspaces[&ws].applying.is_none());
        let e = fx.mgr.reconnect_workspace(&ws).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_RUNNING)
        );
        let e = fx.mgr.open_sql_session(&ws).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_RUNNING)
        );
        assert!(fx.mgr.state().workspaces[&ws].sql_sessions.is_empty());
        // Nor a transfer job's connection.
        let e = fx.mgr.open_job_session(&ws).await.err().unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, RECONNECT_RUNNING)
        );

        tokio::time::timeout(WAIT, reconnect)
            .await
            .expect("reconnect timed out")
            .unwrap()
            .unwrap();
        tokio::time::timeout(WAIT, batch)
            .await
            .expect("batch did not stop")
            .unwrap()
            .unwrap();
        assert!(!fx.mgr.state().workspaces[&ws].reconnecting);
        // Nothing of the refused commit was written.
        let rows = fx
            .mgr
            .table_page(&ws, &page(items.clone(), vec![]))
            .await
            .unwrap()
            .rows;
        assert_eq!(rows[0][1], CellValue::Text("a".into()));
        // After the reconnect: a commit runs again.
        let o = fx
            .mgr
            .changes_apply(&ws, &items, &changes, true)
            .await
            .unwrap();
        assert!(o.applied, "{o:?}");
    }

    /// A reconnect closes the workspace's SQL sessions all at once, as a close does: two
    /// stuck ones cost one cancel bound and one close bound, not one each. (The stub's
    /// rebuild is refused at once, a Redis connection with a TLS mode Redis does not
    /// offer, so the time measured is the close phase.)
    #[tokio::test(start_paused = true)]
    async fn reconnect_closes_its_sessions_concurrently() {
        let fx = fixture();
        let stuck = || Arc::new(StubbornSession::new(HOUR, Duration::ZERO, Arc::default()));
        insert_stub_workspace(&fx.mgr, "w-stub", stuck());
        fx.mgr.state().workspaces.get_mut("w-stub").unwrap().config = refused_redis_cfg();
        let mut sids = Vec::new();
        for _ in 0..2 {
            let sid = fx
                .mgr
                .register_sql_session("w-stub", stuck())
                .await
                .unwrap();
            let mut c = Collector::new();
            let sink = c.sink();
            let (mgr, s) = (fx.mgr.clone(), sid.clone());
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a"]), false, sink).await });
            c.wait_for("started0").await;
            sids.push(sid);
        }
        let start = Instant::now();
        let e = fx.mgr.reconnect_workspace("w-stub").await.unwrap_err();
        let took = start.elapsed();
        assert!(took <= CANCEL_TIMEOUT + CLOSE_TIMEOUT + SLACK, "{took:?}");
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        for sid in sids {
            assert_eq!(
                fx.mgr.cancel(&sid).await.unwrap_err().kind,
                ErrorKind::NotFound
            );
        }
    }

    /// A key-value (Redis) workspace takes the same path: when its connection is refused
    /// the reconnect is refused cleanly, the workspace left open as after a lost connection
    /// (flag cleared, the next attempt gets the same answer) and closable.
    #[tokio::test]
    async fn a_redis_workspace_reconnect_is_refused_cleanly() {
        let fx = fixture();
        meta_workspace(&fx, "r1");
        fx.mgr.state().workspaces.get_mut("r1").unwrap().config = refused_redis_cfg();
        let e = fx.mgr.reconnect_workspace("r1").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        {
            let st = fx.mgr.state();
            assert!(!st.workspaces["r1"].reconnecting);
            assert!(st.workspaces["r1"].browse_lost);
        }
        let again = fx.mgr.reconnect_workspace("r1").await.unwrap_err();
        assert_eq!(again.message, e.message);
        fx.mgr.close_workspace("r1").await.unwrap();
    }

    /// The workspace's transfer jobs go through the connections a reconnect closes: they
    /// are cancelled first, as on a close; another workspace's job keeps running.
    #[tokio::test]
    async fn reconnect_workspace_cancels_its_transfers() {
        use crate::transfer::jobs::JobKind;
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let other = sqlite_ws(&fx).await;
        let transfers = fx.mgr.transfers();
        let mine = transfers.begin(&ws.workspace_id, JobKind::Import).unwrap();
        let theirs = transfers
            .begin(&other.workspace_id, JobKind::Export)
            .unwrap();
        let mine_job = Arc::clone(&mine);
        // The job ends once it sees its cancel, as a running import would.
        let runner = tokio::spawn(async move {
            while !mine.is_cancelled() {
                tokio::time::sleep(POLL).await;
            }
            drop(mine);
        });
        fx.mgr.reconnect_workspace(&ws.workspace_id).await.unwrap();
        assert!(mine_job.is_cancelled());
        assert!(mine_job.is_finished(), "the reconnect waited for the job");
        assert!(
            !theirs.is_cancelled(),
            "another workspace's job keeps running"
        );
        runner.await.unwrap();
    }

    /// A failed reconnect clears its flag too: the next one is not refused as running.
    #[tokio::test]
    async fn a_failed_reconnect_does_not_block_the_next_one() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        // A SQLite file that is gone: the rebuild fails (NotFound).
        let gone = fx._dir.path().join("gone.db");
        fx.mgr
            .state()
            .workspaces
            .get_mut(&ws)
            .unwrap()
            .config
            .sqlite_path = Some(gone.to_string_lossy().into_owned());
        assert!(fx.mgr.reconnect_workspace(&ws).await.is_err());
        assert!(!fx.mgr.state().workspaces[&ws].reconnecting);
        let e = fx.mgr.reconnect_workspace(&ws).await.unwrap_err();
        assert_ne!(e.message, RECONNECT_RUNNING);
    }

    /// The workspace keeps the config it was opened with, so its safe mode: a loosening
    /// saved since waits for the next open (Ruling R16), a reconnect is not one.
    #[tokio::test]
    async fn reconnect_workspace_keeps_the_opened_safe_mode() {
        let fx = fixture();
        let mut prod = sqlite_cfg(&fx);
        prod.env_tag = EnvTag::Prod;
        let saved = fx.mgr.save_connection(prod, None, None).await.unwrap();
        let ws = fx
            .mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap();
        let mut loosened = saved.clone();
        loosened.env_tag = EnvTag::Local;
        fx.mgr.save_connection(loosened, None, None).await.unwrap();

        fx.mgr.reconnect_workspace(&ws.workspace_id).await.unwrap();
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let e = fx
            .mgr
            .execute_batch(&sid, sql(&["UPDATE items SET name = 'z'"]), false, |_| {})
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConfirmationRequired, "0")
        );
    }

    #[tokio::test]
    async fn close_sql_session_removes_only_that_session() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let a = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let b = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        fx.mgr.close_sql_session(&a).await.unwrap();
        assert_eq!(
            fx.mgr
                .execute_batch(&a, sql(&["select 1"]), false, |_| {})
                .await
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
        fx.mgr
            .execute_batch(&b, sql(&["select 1"]), false, |_| {})
            .await
            .unwrap();
        assert_eq!(
            fx.mgr.close_sql_session(&a).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
        fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
    }

    #[tokio::test]
    async fn cancel_on_idle_session_is_ok() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let sid = fx.mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        fx.mgr.cancel(&sid).await.unwrap();
        // An idle cancel must not leak into the next batch.
        let c = Collector::new();
        fx.mgr
            .execute_batch(&sid, sql(&["select 1"]), false, c.sink())
            .await
            .unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
        assert_eq!(
            fx.mgr.cancel("nope").await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn a_host_holding_a_url_is_never_tested_saved_or_listed_with_its_password() {
        let fx = fixture();
        let mut c = sqlite_cfg(&fx);
        c.kind = DriverKind::Postgres;
        c.sqlite_path = None;
        c.host = "postgres://app:fixture-pass@db.example.com/shop".into();
        c.password_mode = PasswordMode::Keyring;
        for err in [
            fx.mgr.test_connection(&c, None, None, None).await.unwrap_err(),
            fx.mgr.save_connection(c.clone(), None, None).await.unwrap_err(),
        ] {
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert!(!err.message.contains("fixture") && !err.message.contains("example"));
        }
        // One saved by an earlier build is repaired by the first listing (#483).
        c.id = "old".into();
        fx.mgr.store.upsert(&c).unwrap();
        let listed = fx.mgr.list_connections().await.unwrap();
        assert_eq!(listed[0].host, "db.example.com");
        assert!(!format!("{listed:?}").contains("fixture"));
        let key = SecretKey::new("old", SecretKind::DbPassword);
        assert_eq!(fx.secrets.get(&key).unwrap().as_deref(), Some("fixture-pass"));
    }

    #[tokio::test]
    async fn two_windows_listing_at_once_both_get_repaired_connections_and_one_notice() {
        let fx = fixture();
        let mut c = sqlite_cfg(&fx);
        c.kind = DriverKind::Postgres;
        c.sqlite_path = None;
        c.id = "old".into();
        c.name = "Prod".into();
        c.host = "app:fixture-pass@db.example.com".into();
        c.password_mode = PasswordMode::Keyring;
        fx.mgr.store.upsert(&c).unwrap();
        let (a, b) = tokio::join!(fx.mgr.list_connections(), fx.mgr.list_connections());
        for listed in [a.unwrap(), b.unwrap()] {
            assert_eq!(listed[0].host, "db.example.com");
            assert!(!format!("{listed:?}").contains("fixture"));
        }
        let (n1, n2) = tokio::join!(fx.mgr.repair_notice(), fx.mgr.repair_notice());
        let mut names: Vec<_> = [n1.unwrap(), n2.unwrap()].into_iter().flat_map(|n| n.repaired).collect();
        names.sort();
        assert_eq!(names, ["Prod"], "one window gets it, once");
    }

    #[tokio::test]
    async fn a_connection_rebuilt_by_the_repair_is_not_opened_before_it_is_saved() {
        let fx = fixture();
        let mut c = sqlite_cfg(&fx);
        c.kind = DriverKind::Postgres;
        c.sqlite_path = None;
        (c.id, c.host, c.port, c.user) = ("old".into(), "app".into(), 1234, String::new());
        c.database = Some("fixture-db@db.example.com/shop".into());
        c.password_mode = PasswordMode::Keyring;
        fx.mgr.store.upsert(&c).unwrap();
        fx.mgr.list_connections().await.unwrap();
        let err = fx.mgr.open_workspace("old", None, None, None).await.unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Invalid, store::REBUILT_CHECK));
    }

    #[tokio::test]
    async fn test_connection_works_for_unsaved_config() {
        let fx = fixture();
        let c = sqlite_cfg(&fx);
        assert!(c.id.is_empty());
        let v = fx.mgr.test_connection(&c, None, None, None).await.unwrap();
        assert!(!v.is_empty());
    }

    #[tokio::test]
    async fn unknown_ids_are_not_found() {
        let fx = fixture();
        assert_eq!(
            fx.mgr
                .open_workspace("nope", None, None, None)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
        assert_eq!(
            fx.mgr.close_workspace("nope").await.unwrap_err().kind,
            ErrorKind::NotFound
        );
        assert_eq!(
            fx.mgr.browse("nope").await.err().unwrap().kind,
            ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn password_resolution_rules() {
        let fx = fixture();
        let k = fx
            .mgr
            .save_connection(
                cfg(DriverKind::Postgres, PasswordMode::Keyring),
                Some("from-keyring".into()),
                None,
            )
            .await
            .unwrap();
        let r = |c: ConnectionConfig, p: Option<&str>| {
            let mgr = fx.mgr.clone();
            let p = p.map(String::from);
            async move { mgr.resolve_password(&c, p).await }
        };
        assert_eq!(
            r(k.clone(), None).await.unwrap().as_deref(),
            Some("from-keyring")
        );
        assert_eq!(
            r(k.clone(), Some("arg")).await.unwrap().as_deref(),
            Some("arg")
        );
        // An unsaved config owns no stored password: it is required, as on Connect (#597).
        let mut unsaved = k.clone();
        unsaved.id = String::new();
        assert_eq!(
            r(unsaved, None).await.unwrap_err().message,
            "password required"
        );
        // An id the store does not know (deleted connection) owns no stored password.
        let mut gone = k.clone();
        gone.id = "c-deleted".into();
        fx.secrets
            .set(
                &SecretKey::new("c-deleted", SecretKind::DbPassword),
                "stale",
            )
            .unwrap();
        let err = r(gone, None).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Auth, "password required")
        );
        let none = cfg(DriverKind::Postgres, PasswordMode::None);
        assert_eq!(r(none, Some("arg")).await.unwrap(), None);
        let ask = cfg(DriverKind::Postgres, PasswordMode::Ask);
        assert_eq!(
            r(ask.clone(), Some("typed")).await.unwrap().as_deref(),
            Some("typed")
        );
        assert_eq!(r(ask, None).await.unwrap_err().kind, ErrorKind::Auth);
    }

    #[test]
    fn exec_event_serde_shape() {
        let j = |e: ExecEvent| serde_json::to_value(e).unwrap();
        assert_eq!(
            j(ExecEvent::StatementStarted { index: 2 }),
            serde_json::json!({"event": "statementStarted", "data": {"index": 2}})
        );
        assert_eq!(
            j(ExecEvent::BatchFinished { cancelled: true }),
            serde_json::json!({"event": "batchFinished", "data": {"cancelled": true}})
        );
        let failed = j(ExecEvent::StatementFailed {
            index: 0,
            error: AppError::new(ErrorKind::Cancelled, "query cancelled"),
            received: None,
        });
        assert_eq!(failed["event"], "statementFailed");
        assert_eq!(failed["data"]["error"]["kind"], "cancelled");
        assert!(failed["data"].get("received").is_none(), "{failed}");
        // A procedure that failed after a SELECT: the set it sent comes with the error (#36).
        let set = ResultSet {
            columns: vec![],
            rows: vec![],
            truncated: false,
        };
        let failed = j(ExecEvent::StatementFailed {
            index: 1,
            error: AppError::new(ErrorKind::Query, "boom"),
            received: Some(StatementOutcome {
                result: Some(set.clone()),
                more: vec![set],
                elapsed_ms: 2,
                ..Default::default()
            }),
        });
        assert_eq!(
            failed["data"]["received"],
            serde_json::json!({"result": {"columns": [], "rows": [], "truncated": false},
                "rowsAffected": null, "elapsedMs": 2,
                "more": [{"columns": [], "rows": [], "truncated": false}]})
        );
        let fin = j(ExecEvent::StatementFinished {
            index: 1,
            outcome: StatementOutcome {
                result: None,
                rows_affected: Some(3),
                elapsed_ms: 4,
                ..Default::default()
            },
        });
        assert_eq!(fin["data"]["outcome"]["rowsAffected"], 3);
        let info = serde_json::to_value(WorkspaceInfo {
            workspace_id: "w".into(),
            connection_id: "c".into(),
            dialect: Some(Dialect::Sqlite),
            // The driver's capabilities: `diagrams` true here, while a real workspace
            // says false without the experimental flag (`workspace_capabilities`).
            capabilities: driver::capabilities(DriverKind::Sqlite),
            server_version: "3".into(),
            database: None,
            security: SessionSecurity {
                tls: crate::driver::tls::TlsState::NotApplicable,
                ssh_tunnel: false,
            },
            target: "t".into(),
        })
        .unwrap();
        assert_eq!(
            info,
            serde_json::json!({"workspaceId": "w", "connectionId": "c", "dialect": "sqlite", "serverVersion": "3", "database": null,
                "security": {"tls": "notApplicable", "sshTunnel": false}, "target": "t",
                "capabilities": {"keyValue": false, "sqlEditor": true, "gridEditing": true, "routines": true, "ddl": true,
                    "foreignKeys": true, "documents": false, "databaseSwitch": false,
                    "throughput": false, "boards": false, "diagrams": true,
                    "structureEditing": driver::structure_editing_ready(DriverKind::Sqlite),
                    "users": false, "processes": false, "backup": false}})
        );
        let rate = Throughput {
            read_per_sec: 1200,
            written_per_sec: 34,
        };
        assert_eq!(
            serde_json::to_value(Some(rate)).unwrap(),
            serde_json::json!({"readPerSec": 1200, "writtenPerSec": 34})
        );
        assert_eq!(
            serde_json::to_value(None::<Throughput>).unwrap(),
            serde_json::Value::Null
        );
    }

    /// A session whose statements ignore cancellation and take `delay` to complete. Like
    /// MySQL's, its close waits for the statement in flight (`running`).
    struct StubbornSession {
        delay: Duration,
        cancel_delay: Duration,
        cancels: Arc<AtomicUsize>,
        running: tokio::sync::Mutex<()>,
    }

    impl StubbornSession {
        fn new(delay: Duration, cancel_delay: Duration, cancels: Arc<AtomicUsize>) -> Self {
            Self {
                delay,
                cancel_delay,
                cancels,
                running: tokio::sync::Mutex::new(()),
            }
        }
    }

    /// Counts cancels; each takes `.1` to complete (a slow KILL over a new connection).
    struct CountingCanceller(Arc<AtomicUsize>, Duration);

    #[async_trait]
    impl Canceller for CountingCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.1).await;
            Ok(())
        }
    }

    #[async_trait]
    impl SessionBase for StubbornSession {
        fn server_version(&self) -> String {
            "stub".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(CountingCanceller(self.cancels.clone(), self.cancel_delay))
        }
        async fn close(&self) -> AppResult<()> {
            let _ = self.running.lock().await;
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl Session for StubbornSession {
        fn dialect(&self) -> Dialect {
            Dialect::Sqlite
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            let _running = self.running.lock().await;
            tokio::time::sleep(self.delay).await;
            Ok(StatementOutcome {
                result: None,
                rows_affected: Some(0),
                elapsed_ms: 0,
                ..Default::default()
            })
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Ok(vec![])
        }
    }

    /// Document reads through the manager (`documents_*`), on a stub document session.
    mod documents {
        use tokio::sync::Notify;

        use super::*;

        /// A document session whose pages take `hold`. A cancel of a collection's reads
        /// ends them at once with a driver error when the session `obeys`, and is only
        /// counted otherwise.
        struct SlowDocuments {
            hold: Duration,
            obeys: bool,
            started: Arc<AtomicUsize>,
            cancels: Arc<AtomicUsize>,
            signals: Mutex<HashMap<String, Arc<Notify>>>,
        }

        impl SlowDocuments {
            fn signal(&self, obj: &ObjectRef) -> Arc<Notify> {
                self.signals
                    .lock()
                    .unwrap()
                    .entry(format!("{:?}/{}", obj.schema, obj.name))
                    .or_default()
                    .clone()
            }
        }

        struct ScopedCanceller(Arc<AtomicUsize>, Option<Arc<Notify>>);

        #[async_trait]
        impl Canceller for ScopedCanceller {
            async fn cancel(&self) -> AppResult<()> {
                self.0.fetch_add(1, Ordering::SeqCst);
                if let Some(signal) = &self.1 {
                    signal.notify_waiters();
                }
                Ok(())
            }
        }

        fn empty_page() -> DocumentPage {
            DocumentPage {
                columns: vec!["_id".into()],
                rows: Vec::new(),
                docs: Vec::new(),
                ids: Vec::new(),
                truncated: false,
                columns_capped: false,
            }
        }

        #[async_trait]
        impl SessionBase for SlowDocuments {
            fn server_version(&self) -> String {
                "stub".into()
            }
            async fn list_schemas(&self) -> AppResult<Vec<String>> {
                Ok(vec![])
            }
            async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
                Ok(vec![])
            }
            async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
                Ok(RowCount::Exact(0))
            }
            fn canceller(&self) -> Arc<dyn Canceller> {
                Arc::new(ScopedCanceller(self.cancels.clone(), None))
            }
            async fn close(&self) -> AppResult<()> {
                Ok(())
            }
            async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
                Err(AppError::new(ErrorKind::Invalid, "stub"))
            }
            async fn list_databases(&self) -> AppResult<Vec<String>> {
                Ok(vec![])
            }
        }

        #[async_trait]
        impl DocumentSession for SlowDocuments {
            async fn find_page(
                &self,
                obj: &ObjectRef,
                _: &DocumentQuery,
                _: u64,
                _: u32,
                _: &[String],
            ) -> AppResult<DocumentPage> {
                let signal = self.signal(obj);
                let interrupted = signal.notified();
                self.started.fetch_add(1, Ordering::SeqCst);
                tokio::select! {
                    // Not `Cancelled`: the manager is the one that says so.
                    _ = interrupted => Err(AppError::new(ErrorKind::Query, "operation was interrupted")),
                    _ = tokio::time::sleep(self.hold) => Ok(empty_page()),
                }
            }

            async fn collection_info(&self, obj: &ObjectRef) -> AppResult<CollectionInfo> {
                let signal = self.signal(obj);
                let interrupted = signal.notified();
                self.started.fetch_add(1, Ordering::SeqCst);
                tokio::select! {
                    _ = interrupted => Err(AppError::new(ErrorKind::Query, "operation was interrupted")),
                    _ = tokio::time::sleep(self.hold) => Err(AppError::new(ErrorKind::NotFound, "done")),
                }
            }

            async fn database_stats(&self, db: &str) -> AppResult<Option<DbStats>> {
                let signal = self.signal(&database_scope(db));
                let interrupted = signal.notified();
                self.started.fetch_add(1, Ordering::SeqCst);
                tokio::select! {
                    _ = interrupted => Err(AppError::new(ErrorKind::Query, "operation was interrupted")),
                    _ = tokio::time::sleep(self.hold) => Ok(None),
                }
            }

            fn reads_canceller(&self, obj: &ObjectRef) -> Arc<dyn Canceller> {
                let signal = self.obeys.then(|| self.signal(obj));
                Arc::new(ScopedCanceller(self.cancels.clone(), signal))
            }
        }

        struct Stub {
            started: Arc<AtomicUsize>,
            cancels: Arc<AtomicUsize>,
        }

        fn insert(fx: &Fx, id: &str, hold: Duration, obeys: bool) -> Stub {
            let stub = Stub {
                started: Arc::default(),
                cancels: Arc::default(),
            };
            let session = SlowDocuments {
                hold,
                obeys,
                started: stub.started.clone(),
                cancels: stub.cancels.clone(),
                signals: Mutex::default(),
            };
            fx.mgr.state().workspaces.insert(
                id.into(),
                Workspace {
                    config: cfg(DriverKind::MongoDb, PasswordMode::None),
                    browse: AnySession::Documents(Arc::new(session)),
                    ..counted_stub(Arc::default(), false)
                },
            );
            stub
        }

        fn coll(name: &str) -> ObjectRef {
            ObjectRef {
                schema: Some("db".into()),
                name: name.into(),
            }
        }

        fn page_of(
            fx: &Fx,
            ws: &'static str,
            name: &'static str,
        ) -> tokio::task::JoinHandle<AppResult<DocumentPage>> {
            let mgr = fx.mgr.clone();
            tokio::spawn(async move {
                mgr.documents_page(ws, &coll(name), &DocumentQuery::default(), 0, 10, &[])
                    .await
            })
        }

        async fn wait_started(stub: &Stub, n: usize) {
            while stub.started.load(Ordering::SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        #[tokio::test(start_paused = true)]
        async fn documents_cancel_stops_the_reads_of_one_collection() {
            let fx = fixture();
            let stub = insert(&fx, "w", Duration::from_secs(600), true);
            // Nothing in flight, or an unknown workspace: a no-op.
            fx.mgr.documents_cancel("w", &coll("a")).await.unwrap();
            fx.mgr.documents_cancel("nope", &coll("a")).await.unwrap();
            assert_eq!(stub.cancels.load(Ordering::SeqCst), 0);

            let (a1, a2, b) = (
                page_of(&fx, "w", "a"),
                page_of(&fx, "w", "a"),
                page_of(&fx, "w", "b"),
            );
            wait_started(&stub, 3).await;
            let start = tokio::time::Instant::now();
            fx.mgr.documents_cancel("w", &coll("a")).await.unwrap();
            assert!(
                start.elapsed() < Duration::from_secs(1),
                "{:?}",
                start.elapsed()
            );
            // Both reads of `a` ended, as `Cancelled` whatever the driver's own error.
            for read in [a1, a2] {
                let e = read.await.unwrap().unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Cancelled, "query cancelled")
                );
            }
            // The read of `b` was left alone.
            assert!(!b.is_finished());
            fx.mgr.documents_cancel("w", &coll("b")).await.unwrap();
            assert_eq!(b.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            // Nothing is remembered, and the next read is not hit by the old cancels.
            assert!(fx.mgr.doc_reads.lock().is_empty());
            let again = page_of(&fx, "w", "a");
            assert_eq!(again.await.unwrap().unwrap(), empty_page());
            assert!(fx.mgr.doc_reads.lock().is_empty());
        }

        #[tokio::test(start_paused = true)]
        async fn documents_cancel_is_an_error_while_the_read_still_runs() {
            let fx = fixture();
            let stub = insert(&fx, "w", Duration::from_secs(60), false);
            let read = page_of(&fx, "w", "a");
            wait_started(&stub, 1).await;
            let start = tokio::time::Instant::now();
            // Every cancel was sent fine, but the read still runs: not a success.
            let err = fx.mgr.documents_cancel("w", &coll("a")).await.unwrap_err();
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::Connection, CANCEL_TIMED_OUT)
            );
            let took = start.elapsed();
            assert!(
                took >= Duration::from_secs(5) && took < Duration::from_secs(6),
                "{took:?}"
            );
            let n = stub.cancels.load(Ordering::SeqCst);
            assert!(
                (40..=60).contains(&n),
                "~one cancel per 100 ms for 5 s, got {n}"
            );
            // A read asked after that cancel is not one of its targets.
            let late = page_of(&fx, "w", "a");
            // The read that ignored its cancel ends on its own, with its result.
            assert_eq!(read.await.unwrap().unwrap(), empty_page());
            assert_eq!(late.await.unwrap().unwrap(), empty_page());
            assert!(fx.mgr.doc_reads.lock().is_empty());
        }

        /// A cancel asked before the read reached its session: the read never starts.
        #[tokio::test(start_paused = true)]
        async fn a_read_cancelled_before_it_starts_never_runs() {
            let fx = fixture();
            let stub = insert(&fx, "w", Duration::from_secs(60), false);
            // A cancel loop on a read that ignores it keeps the collection busy for 5 s...
            let first = page_of(&fx, "w", "a");
            wait_started(&stub, 1).await;
            let mgr = fx.mgr.clone();
            let loop1 = tokio::spawn(async move { mgr.documents_cancel("w", &coll("a")).await });
            tokio::time::sleep(Duration::from_millis(50)).await;
            // ...so this read waits for it, and a second cancel finds it waiting.
            let waiting = page_of(&fx, "w", "a");
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(stub.started.load(Ordering::SeqCst), 1);
            let mgr = fx.mgr.clone();
            let loop2 = tokio::spawn(async move { mgr.documents_cancel("w", &coll("a")).await });
            let e = waiting.await.unwrap().unwrap_err();
            assert_eq!(e.kind, ErrorKind::Cancelled);
            assert_eq!(
                stub.started.load(Ordering::SeqCst),
                1,
                "it never reached the session"
            );
            assert!(loop1.await.unwrap().is_err());
            assert!(loop2.await.unwrap().is_err(), "the first read still runs");
            assert_eq!(first.await.unwrap().unwrap(), empty_page());
        }

        /// The structure of a collection is one of its reads (closing its tab cancels it);
        /// a database's statistics have their own scope, apart from every collection.
        #[tokio::test(start_paused = true)]
        async fn structure_reads_stop_with_their_collection_or_database() {
            let fx = fixture();
            let stub = insert(&fx, "w", Duration::from_secs(600), true);
            let mgr = fx.mgr.clone();
            let info = tokio::spawn(async move { mgr.collection_info("w", &coll("a")).await });
            let mgr = fx.mgr.clone();
            let stats = tokio::spawn(async move { mgr.database_stats("w", "db").await });
            let page = page_of(&fx, "w", "b");
            wait_started(&stub, 3).await;
            fx.mgr.documents_cancel("w", &coll("a")).await.unwrap();
            let e = info.await.unwrap().unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Cancelled, "query cancelled")
            );
            assert!(!stats.is_finished() && !page.is_finished());
            fx.mgr
                .documents_cancel("w", &database_scope("db"))
                .await
                .unwrap();
            assert_eq!(
                stats.await.unwrap().unwrap_err().kind,
                ErrorKind::Cancelled
            );
            assert!(
                !page.is_finished(),
                "a collection's reads are not the database's"
            );
            fx.mgr.documents_cancel("w", &coll("b")).await.unwrap();
            assert_eq!(page.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            assert!(fx.mgr.doc_reads.lock().is_empty());
            assert_eq!(database_scope("db").name, "", "no collection has this name");
        }

        #[tokio::test]
        async fn document_reads_need_a_document_session() {
            let fx = fixture();
            // A SQL workspace: no document read exists there, whatever is asked.
            insert_catalog_workspace(&fx, "sql");
            let (ws, obj, q) = ("sql", coll("items"), DocumentQuery::default());
            let errors = [
                fx.mgr.documents_page(ws, &obj, &q, 0, 10, &[]).await.err(),
                fx.mgr.documents_count(ws, &obj, &q, 10).await.err(),
                fx.mgr.documents_fields(ws, &obj).await.err(),
                fx.mgr
                    .document_get(ws, &obj, "1", DocFormat::Shell)
                    .await
                    .err(),
                fx.mgr.collection_info(ws, &obj).await.err(),
                fx.mgr.database_stats(ws, "db").await.err(),
            ];
            for e in errors {
                let e = e.expect("refused");
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, "not supported by this connection")
                );
            }
            let e = fx
                .mgr
                .documents_page("nope", &obj, &q, 0, 10, &[])
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound);
            assert!(fx.mgr.doc_reads.lock().is_empty());
            // A document session without these reads (the trait's defaults) says so too.
            let stub = insert(&fx, "w", Duration::ZERO, true);
            let e = fx.mgr.documents_fields("w", &coll("a")).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(stub.started.load(Ordering::SeqCst), 0);
        }

        // ---- Recent and favorite queries (mongo_queries.rs) ----

        /// [`insert`] on the saved, `prod`-tagged connection `connection_id`.
        fn insert_on(fx: &Fx, ws: &str, connection_id: &str, hold: Duration) -> Stub {
            let stub = insert(fx, ws, hold, true);
            let mut c = cfg(DriverKind::MongoDb, PasswordMode::None);
            c.id = connection_id.into();
            c.env_tag = EnvTag::Prod;
            fx.mgr.store.upsert(&c).unwrap();
            fx.mgr.state().workspaces.get_mut(ws).unwrap().config = c;
            stub
        }

        fn query(filter: &str) -> DocumentQuery {
            DocumentQuery {
                filter: filter.into(),
                ..Default::default()
            }
        }

        /// The queries stored for `collection` of `db` once there are `n` (recording is
        /// detached from the page).
        async fn recorded(fx: &Fx, conn: &str, collection: &str, n: usize) -> Vec<SavedMongoQuery> {
            for _ in 0..1000 {
                let all = mongo_queries::list(&fx.mgr.store, conn, "db", collection).unwrap();
                if all.len() >= n {
                    return all;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{n} queries not recorded");
        }

        #[tokio::test]
        async fn a_first_page_that_succeeds_records_its_query() {
            let fx = fixture();
            insert_on(&fx, "w", "c1", Duration::ZERO);
            let page = |q: DocumentQuery, offset: u64, obj: ObjectRef| {
                let mgr = fx.mgr.clone();
                async move { mgr.documents_page("w", &obj, &q, offset, 10, &[]).await }
            };
            // A later page, the empty bar (a new tab, Reset), a read without a database:
            // nothing.
            page(query("{later: 1}"), 10, coll("a")).await.unwrap();
            page(DocumentQuery::default(), 0, coll("a")).await.unwrap();
            let no_db = ObjectRef {
                schema: None,
                name: "a".into(),
            };
            page(query("{no_db: 1}"), 0, no_db).await.unwrap();
            // The first page of a query typed by the user, on a prod-tagged connection: the
            // query as typed, in the local app.db only.
            let typed = DocumentQuery {
                filter: " {email: 'ann@example.com'} ".into(),
                sort: "{at: -1}".into(),
                limit: Some(5),
                ..Default::default()
            };
            page(typed.clone(), 0, coll("a")).await.unwrap();
            let all = recorded(&fx, "c1", "a", 1).await;
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].query, typed);
            assert_eq!(all[0].favorite_name, None);
            assert_eq!(
                fx.mgr.mongo_queries_list("w", "c1", "db", "a").await.unwrap(),
                all
            );
            // Run again: moved up, not added.
            page(query("{n: 1}"), 0, coll("a")).await.unwrap();
            recorded(&fx, "c1", "a", 2).await;
            page(typed.clone(), 0, coll("a")).await.unwrap();
            for _ in 0..1000 {
                let all = mongo_queries::list(&fx.mgr.store, "c1", "db", "a").unwrap();
                if all[0].query == typed {
                    assert_eq!(all.len(), 2);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("not moved up");
        }

        #[tokio::test]
        async fn a_failed_or_cancelled_page_records_nothing() {
            let fx = fixture();
            // Cancelled.
            let slow = insert_on(&fx, "slow", "c1", Duration::from_secs(600));
            let mgr = fx.mgr.clone();
            let read = tokio::spawn(async move {
                mgr.documents_page("slow", &coll("a"), &query("{cancelled: 1}"), 0, 10, &[])
                    .await
            });
            wait_started(&slow, 1).await;
            fx.mgr.documents_cancel("slow", &coll("a")).await.unwrap();
            assert_eq!(read.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);
            // Failed (a connection without document reads).
            insert_catalog_workspace(&fx, "sql");
            fx.mgr.state().workspaces.get_mut("sql").unwrap().config.id = "c1".into();
            let e = fx
                .mgr
                .documents_page("sql", &coll("a"), &query("{failed: 1}"), 0, 10, &[])
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            // A page that succeeds afterwards is the only one recorded.
            insert_on(&fx, "fast", "c1", Duration::ZERO);
            fx.mgr
                .documents_page("fast", &coll("a"), &query("{ok: 1}"), 0, 10, &[])
                .await
                .unwrap();
            let all = recorded(&fx, "c1", "a", 1).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let all_later = mongo_queries::list(&fx.mgr.store, "c1", "db", "a").unwrap();
            assert_eq!(all, all_later);
            assert_eq!(all.len(), 1);
            assert_eq!(all[0].query.filter, "{ok: 1}");
        }

        #[tokio::test]
        async fn recording_never_delays_or_fails_the_page() {
            let fx = fixture();
            insert_on(&fx, "w", "c1", Duration::ZERO);
            // app.db busy (held by another thread): the page answers anyway.
            let (locked_tx, locked_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let store = fx.mgr.store.clone();
            let holder = std::thread::spawn(move || {
                store.with_conn(|_| {
                    locked_tx.send(()).unwrap();
                    let _ = release_rx.recv();
                    Ok(())
                })
            });
            locked_rx.recv().unwrap();
            let page = tokio::time::timeout(
                Duration::from_secs(10),
                fx.mgr
                    .documents_page("w", &coll("a"), &query("{busy: 1}"), 0, 10, &[]),
            )
            .await
            .expect("the page does not wait for app.db");
            assert_eq!(page.unwrap(), empty_page());
            release_tx.send(()).unwrap();
            holder.join().unwrap().unwrap();
            assert_eq!(recorded(&fx, "c1", "a", 1).await[0].query.filter, "{busy: 1}");
            // Recording fails (the table is gone): the page still succeeds, the failure is
            // only counted.
            let before = mongo_queries::record_failures();
            fx.mgr
                .store
                .with_conn(|c| {
                    c.execute_batch("DROP TABLE mongo_queries")
                        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
                })
                .unwrap();
            let page = fx
                .mgr
                .documents_page("w", &coll("a"), &query("{lost: 1}"), 0, 10, &[])
                .await;
            assert_eq!(page.unwrap(), empty_page());
            for _ in 0..1000 {
                if mongo_queries::record_failures() > before {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the failure was not counted");
        }

        #[tokio::test]
        async fn a_workspace_reaches_only_its_connection_queries() {
            let fx = fixture();
            insert_on(&fx, "wa", "ca", Duration::ZERO);
            insert_on(&fx, "wb", "cb", Duration::ZERO);
            let store = &fx.mgr.store;
            mongo_queries::record(store, "ca", "db", "coll", &query("{a: 1}")).unwrap();
            mongo_queries::record(store, "cb", "db", "coll", &query("{b: 'secret'}")).unwrap();
            let b_id = mongo_queries::list(store, "cb", "db", "coll").unwrap()[0].id;
            let m = &fx.mgr;
            // The workspace of A asking for B's queries, by B's id: refused.
            let refusals = [
                m.mongo_queries_list("wa", "cb", "db", "coll").await.err(),
                m.mongo_query_favorite("wa", "cb", b_id, Some("Mine".into()))
                    .await
                    .err(),
                m.mongo_queries_clear("wa", "cb", "db", "coll").await.err(),
            ];
            for e in refusals {
                let e = e.expect("refused");
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, NOT_THIS_CONNECTION)
                );
            }
            // Through its own connection, a query id of B: not found.
            let e = m
                .mongo_query_favorite("wa", "ca", b_id, Some("Mine".into()))
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound);
            // An unknown workspace.
            let e = m
                .mongo_queries_list("nope", "ca", "db", "coll")
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound);
            // A workspace without documents (SQL), even on that connection: refused.
            insert_catalog_workspace(&fx, "sql");
            fx.mgr.state().workspaces.get_mut("sql").unwrap().config.id = "ca".into();
            let a_id = mongo_queries::list(store, "ca", "db", "coll").unwrap()[0].id;
            let refusals = [
                m.mongo_queries_list("sql", "ca", "db", "coll").await.err(),
                m.mongo_query_favorite("sql", "ca", a_id, Some("A".into()))
                    .await
                    .err(),
                m.mongo_queries_clear("sql", "ca", "db", "coll").await.err(),
            ];
            for e in refusals {
                let e = e.expect("refused");
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, "not supported by this connection")
                );
            }
            // Its own: listed, favorite, cleared; B's are untouched.
            let mine = m.mongo_queries_list("wa", "ca", "db", "coll").await.unwrap();
            assert_eq!(mine.len(), 1);
            assert_eq!(mine[0].query.filter, "{a: 1}");
            m.mongo_query_favorite("wa", "ca", mine[0].id, Some("A".into()))
                .await
                .unwrap();
            m.mongo_queries_clear("wa", "ca", "db", "coll").await.unwrap();
            let mine = m.mongo_queries_list("wa", "ca", "db", "coll").await.unwrap();
            assert_eq!(mine[0].favorite_name.as_deref(), Some("A"));
            let theirs = m.mongo_queries_list("wb", "cb", "db", "coll").await.unwrap();
            assert_eq!(theirs.len(), 1);
            assert_eq!(
                (theirs[0].query.filter.as_str(), theirs[0].favorite_name.clone()),
                ("{b: 'secret'}", None)
            );
        }
    }

    /// A browse session that counts `catalog` calls and answers with the call number
    /// as the schema name, so a cached answer is told from a fresh one.
    struct CatalogSession(Arc<AtomicUsize>);

    #[async_trait]
    impl SessionBase for CatalogSession {
        fn server_version(&self) -> String {
            "stub".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(CountingCanceller(Arc::default(), Duration::ZERO))
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
            let n = self.0.fetch_add(1, Ordering::SeqCst) + 1;
            // A fetch is never instant: a concurrent request gets to run meanwhile.
            tokio::task::yield_now().await;
            if schema == Some("fail") && n == 1 {
                return Err(AppError::new(ErrorKind::Query, "stub failure"));
            }
            Ok(Catalog {
                schema: Some(format!("{}#{n}", schema.unwrap_or("-"))),
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl Session for CatalogSession {
        fn dialect(&self) -> Dialect {
            Dialect::Sqlite
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Ok(vec![])
        }
    }

    fn insert_catalog_workspace(fx: &Fx, id: &str) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        fx.mgr.state().workspaces.insert(
            id.into(),
            Workspace {
                config: cfg(DriverKind::Postgres, PasswordMode::None),
                held_password: None,
                held_ssh_secret: None,
                tunnel: Default::default(),
                browse: AnySession::Sql(Arc::new(CatalogSession(calls.clone()))),
                browse_tunnel: None,
                browse_lost: false,
                sql_sessions: Vec::new(),
                table_info: HashMap::new(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Counts::default(),
                pages: Counts::default(),
                database: None,
                opened_database: None,
                traffic: Default::default(),
                measured: false,
                rate: Default::default(),
                tls: Default::default(),
            },
        );
        calls
    }

    #[tokio::test]
    async fn catalog_is_cached_per_workspace_and_schema() {
        let fx = fixture();
        let calls = insert_catalog_workspace(&fx, "w1");
        let other = insert_catalog_workspace(&fx, "w2");
        let get = |ws: &'static str, schema: Option<&'static str>, refresh| {
            let mgr = &fx.mgr;
            async move {
                mgr.catalog(ws, schema, refresh)
                    .await
                    .unwrap()
                    .schema
                    .clone()
            }
        };
        assert_eq!(get("w1", Some("a"), false).await.as_deref(), Some("a#1"));
        assert_eq!(get("w1", Some("a"), false).await.as_deref(), Some("a#1"));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "second read is cached");
        // Another schema, another workspace: their own entries.
        assert_eq!(get("w1", Some("b"), false).await.as_deref(), Some("b#2"));
        assert_eq!(get("w2", Some("a"), false).await.as_deref(), Some("a#1"));
        assert_eq!(other.load(Ordering::SeqCst), 1);
        // refresh forces a fetch and refills the cache.
        assert_eq!(get("w1", Some("a"), true).await.as_deref(), Some("a#3"));
        assert_eq!(get("w1", Some("a"), false).await.as_deref(), Some("a#3"));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        // Closing drops the workspace's entries; the other keeps its own.
        fx.mgr.close_workspace("w1").await.unwrap();
        assert_eq!(
            fx.mgr
                .catalog("w1", Some("a"), false)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
        assert!(fx.mgr.catalogs.get("w1", Some("a")).is_none());
        assert!(fx.mgr.catalogs.get("w2", Some("a")).is_some());
    }

    #[tokio::test]
    async fn concurrent_catalog_misses_fetch_once() {
        let fx = fixture();
        let calls = insert_catalog_workspace(&fx, "w1");
        let (a, b) = tokio::join!(
            fx.mgr.catalog("w1", Some("a"), false),
            fx.mgr.catalog("w1", Some("a"), false)
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!(a.schema.as_deref(), Some("a#1"));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the second miss joins the first"
        );
        // Both get the cached catalog itself, not a copy.
        assert!(Arc::ptr_eq(&a, &b));
        let hit = fx.mgr.catalog("w1", Some("a"), false).await.unwrap();
        assert!(Arc::ptr_eq(&a, &hit));
        // Other keys are fetched for themselves.
        let (a, b) = tokio::join!(
            fx.mgr.catalog("w1", Some("b"), false),
            fx.mgr.catalog("w1", Some("c"), false)
        );
        assert_eq!(a.unwrap().schema.as_deref(), Some("b#2"));
        assert_eq!(b.unwrap().schema.as_deref(), Some("c#3"));
        // A refresh never reuses another request's answer: it fetches again.
        let (a, b) = tokio::join!(
            fx.mgr.catalog("w1", Some("a"), true),
            fx.mgr.catalog("w1", Some("a"), true)
        );
        assert_eq!(a.unwrap().schema.as_deref(), Some("a#4"));
        assert_eq!(b.unwrap().schema.as_deref(), Some("a#5"));
    }

    #[tokio::test]
    async fn a_failed_or_dropped_catalog_fetch_releases_its_key() {
        let fx = fixture();
        let calls = insert_catalog_workspace(&fx, "w1");
        // The first fetch fails: the miss waiting for it fetches for itself.
        let (a, b) = tokio::join!(
            fx.mgr.catalog("w1", Some("fail"), false),
            fx.mgr.catalog("w1", Some("fail"), false)
        );
        assert_eq!(a.unwrap_err().kind, ErrorKind::Query);
        assert_eq!(b.unwrap().schema.as_deref(), Some("fail#2"));
        // A fetch dropped halfway (its caller went away) lets the waiting one fetch.
        let waiting = fx.mgr.catalog("w1", Some("x"), false);
        tokio::pin!(waiting);
        let dropped = fx.mgr.catalog("w1", Some("x"), false);
        tokio::select! {
            biased;
            _ = dropped => unreachable!("still fetching"),
            _ = &mut waiting => unreachable!("waits for the other fetch"),
            () = std::future::ready(()) => {}
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "the dropped fetch had started"
        );
        assert_eq!(waiting.await.unwrap().schema.as_deref(), Some("x#4"));
    }

    #[tokio::test(start_paused = true)]
    async fn catalog_expires_after_the_ttl() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecretStore::new());
        let mgr =
            Arc::new(manager(&dir, secrets.clone()).with_catalog_ttl(Duration::from_millis(30)));
        let fx = Fx {
            db_path: dir.path().join("none.db"),
            _dir: dir,
            secrets,
            mgr,
        };
        let calls = insert_catalog_workspace(&fx, "w1");
        fx.mgr.catalog("w1", None, false).await.unwrap();
        fx.mgr.catalog("w1", None, false).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        tokio::time::advance(Duration::from_millis(29)).await;
        fx.mgr.catalog("w1", None, false).await.unwrap();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "still fresh just before the TTL"
        );
        tokio::time::advance(Duration::from_millis(1)).await;
        fx.mgr.catalog("w1", None, false).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn blank_database_names_are_invalid() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        for name in ["", " ", "\t \n"] {
            let e = fx.mgr.switch_database("w1", name).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{name:?}: {}", e.message);
            assert_eq!(e.message, "database name is empty");
            let e = fx
                .mgr
                .open_sql_session_on("w1", Some(name))
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{name:?}: {}", e.message);
        }
    }

    /// #542: a switch never overlaps a commit, a reconnect or another switch; refused
    /// before anything connects, it leaves no flag behind.
    #[tokio::test]
    async fn a_switch_is_refused_while_a_commit_a_reconnect_or_a_switch_runs() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        type Flip = fn(&mut Workspace, bool);
        let set = |flip: Flip, on: bool| flip(fx.mgr.state().workspaces.get_mut("w1").unwrap(), on);
        let cases: [(Flip, &str); 3] = [
            (
                |ws, on| ws.applying = on.then(Arc::default),
                RECONNECT_DURING_COMMIT,
            ),
            (|ws, on| ws.reconnecting = on, RECONNECT_RUNNING),
            (|ws, on| ws.switching = on, SWITCH_RUNNING),
        ];
        for (flip, message) in cases {
            set(flip, true);
            let e = fx.mgr.switch_database("w1", "other").await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, message));
            set(flip, false);
            let st = fx.mgr.state();
            assert!(!st.workspaces["w1"].switching, "{message}");
            assert_eq!(st.workspaces["w1"].database_epoch, 0, "{message}");
        }
    }

    /// #542: while the workspace switches database, a commit (rows or structure: one slot)
    /// and a reconnect are refused.
    #[tokio::test]
    async fn commits_and_reconnects_are_refused_while_the_database_switches() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        fx.mgr.state().workspaces.get_mut("w1").unwrap().switching = true;
        let e = fx.mgr.take_commit_slot("w1", &TabPlace::new(None, None)).err().unwrap();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, SWITCH_RUNNING)
        );
        let e = fx.mgr.reconnect_workspace("w1").await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, SWITCH_RUNNING)
        );
        let st = fx.mgr.state();
        let ws = &st.workspaces["w1"];
        assert!(ws.applying.is_none() && !ws.reconnecting && ws.switching);
    }

    /// #725: the commit slot is taken only for a tab of the workspace's current database
    /// (the one it opened on, then the one it switched to), checked in the step that takes
    /// it; a tab that names none is refused once the workspace knows its database.
    #[test]
    fn the_commit_slot_is_refused_for_a_tab_of_another_database() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        fx.mgr
            .state()
            .workspaces
            .get_mut("w1")
            .unwrap()
            .opened_database = Some("a".into());
        let target = target_of(&fx.mgr, "w1");
        let target = Some(target.as_str());
        let refused = |tab: Option<&str>| {
            let e = fx
                .mgr
                .take_commit_slot("w1", &TabPlace::new(tab, target))
                .err()
                .expect("refused");
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, TAB_ON_OTHER_DATABASE),
                "{tab:?}"
            );
            assert!(fx.mgr.state().workspaces["w1"].applying.is_none());
        };
        let taken = |tab: Option<&str>| {
            fx.mgr.take_commit_slot("w1", &TabPlace::new(tab, target)).expect("taken");
            fx.mgr.state().workspaces.get_mut("w1").unwrap().applying = None;
        };
        refused(Some("b"));
        refused(None);
        taken(Some("a"));
        swap_to_other_database(&fx, "w1");
        refused(Some("a"));
        refused(None);
        taken(Some("other"));
        // Where the connection never switches database, the tab's is not compared.
        fx.mgr.state().workspaces.get_mut("w1").unwrap().config.kind = DriverKind::MySql;
        let target = target_of(&fx.mgr, "w1");
        for tab in [Some("a"), Some("b"), None] {
            fx.mgr
                .take_commit_slot("w1", &TabPlace::new(tab, Some(&target)))
                .expect("taken");
            fx.mgr.state().workspaces.get_mut("w1").unwrap().applying = None;
        }
    }

    /// #725: a row commit or preview of a tab opened on another database than the
    /// workspace's is refused before anything is read, and before the safe mode question of
    /// a protected connection: nothing is built for the same-named table of the database the
    /// workspace switched to.
    #[tokio::test]
    async fn a_row_commit_for_another_database_is_refused_before_anything_is_read() {
        let fx = fixture();
        let calls = insert_catalog_workspace(&fx, "w1");
        fx.mgr.state().workspaces.get_mut("w1").unwrap().config.env_tag = EnvTag::Prod;
        swap_to_other_database(&fx, "w1");
        let items = obj(Some("public"), "items");
        let change = RowChange::Delete {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
        };
        let target = target_of(&fx.mgr, "w1");
        let target = Some(target.as_str());
        for tab in [None, Some("a")] {
            for confirmed in [false, true] {
                let e = fx
                    .mgr
                    .changes_apply_on(
                        "w1",
                        &TabPlace::new(tab, target),
                        &items,
                        std::slice::from_ref(&change),
                        confirmed,
                        None,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, TAB_ON_OTHER_DATABASE),
                    "{tab:?} {confirmed}"
                );
            }
            let e = fx
                .mgr
                .changes_preview_on("w1", &TabPlace::new(tab, target), &items, std::slice::from_ref(&change))
                .await
                .unwrap_err();
            assert_eq!(e.message, TAB_ON_OTHER_DATABASE, "{tab:?}");
        }
        assert_eq!(calls.load(SeqCst), 0, "nothing was read");
        assert!(fx.mgr.state().workspaces["w1"].applying.is_none());
        // The tab of the database switched to gets as far as the safe mode question.
        let e = fx
            .mgr
            .changes_apply_on("w1", &TabPlace::new(Some("other"), target), &items, &[change], false, None)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
    }

    /// The `WorkspaceInfo.target` a tab of workspace `id` records when it opens (#768).
    fn target_of(mgr: &SessionManager, id: &str) -> String {
        crate::store::target_id(&mgr.state().workspaces[id].config)
    }

    /// #768: the commit slot is taken only for a tab opened on the workspace's target, on
    /// every engine and whatever the database: a tab whose target is another one (the
    /// saved connection was edited to another server and the workspace opened again) or
    /// none is refused in the step that takes it. The target is the config's: TLS
    /// settings, the name or the tag do not change it.
    #[test]
    fn the_commit_slot_is_refused_for_a_tab_of_another_target() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        let before = target_of(&fx.mgr, "w1");
        let edit = |f: fn(&mut ConnectionConfig)| {
            f(&mut fx.mgr.state().workspaces.get_mut("w1").unwrap().config)
        };
        edit(|c| c.port = c.port.wrapping_add(1));
        let now = target_of(&fx.mgr, "w1");
        assert_ne!(before, now);
        for kind in [DriverKind::Postgres, DriverKind::MySql, DriverKind::MariaDb] {
            fx.mgr.state().workspaces.get_mut("w1").unwrap().config.kind = kind;
            let now = target_of(&fx.mgr, "w1");
            let database = fx.mgr.state().workspaces["w1"]
                .current_database()
                .map(str::to_string);
            for target in [Some(before.as_str()), None] {
                let e = fx
                    .mgr
                    .take_commit_slot("w1", &TabPlace::new(database.as_deref(), target))
                    .err()
                    .expect("refused");
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, TAB_ON_OTHER_TARGET),
                    "{kind:?} {target:?}"
                );
                assert!(fx.mgr.state().workspaces["w1"].applying.is_none());
            }
            fx.mgr
                .take_commit_slot("w1", &TabPlace::new(database.as_deref(), Some(&now)))
                .expect("taken");
            fx.mgr.state().workspaces.get_mut("w1").unwrap().applying = None;
        }
        edit(|c| {
            c.kind = DriverKind::Sqlite;
            c.sqlite_path = Some("/tmp/a.db".into());
        });
        let a = target_of(&fx.mgr, "w1");
        edit(|c| c.sqlite_path = Some("/tmp/b.db".into()));
        let e = fx.mgr.take_commit_slot("w1", &TabPlace::new(None, Some(&a))).err().unwrap();
        assert_eq!(e.message, TAB_ON_OTHER_TARGET);
        // Same target: TLS, name and tag do not count.
        let b = target_of(&fx.mgr, "w1");
        edit(|c| {
            c.ssl.mode = crate::driver::tls::SslMode::VerifyFull;
            c.name = "renamed".into();
            c.env_tag = EnvTag::Prod;
        });
        fx.mgr.take_commit_slot("w1", &TabPlace::new(None, Some(&b))).expect("taken");
    }

    /// #768: a row or structure commit or preview of a tab opened on another target than the
    /// workspace's is refused before anything is read, and before the safe mode question of
    /// a protected connection, whatever database it names.
    #[tokio::test]
    async fn a_commit_for_another_target_is_refused_before_anything_is_read() {
        let fx = fixture();
        let calls = insert_catalog_workspace(&fx, "w1");
        let other = {
            let mut c = fx.mgr.state().workspaces["w1"].config.clone();
            c.host = "elsewhere.example.com".into();
            crate::store::target_id(&c)
        };
        fx.mgr.state().workspaces.get_mut("w1").unwrap().config.env_tag = EnvTag::Prod;
        let database = fx.mgr.state().workspaces["w1"]
            .current_database()
            .map(str::to_string);
        let database = database.as_deref();
        let items = obj(Some("public"), "items");
        let change = RowChange::Delete {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
        };
        let ops = [AlterOp::DropColumn { name: "x".into() }];
        for target in [Some(other.as_str()), None] {
            let mut answers = Vec::new();
            for confirmed in [false, true] {
                answers.push(
                    fx.mgr
                        .changes_apply_on(
                            "w1",
                            &TabPlace::new(database, target),
                            &items,
                            std::slice::from_ref(&change),
                            confirmed,
                            None,
                        )
                        .await
                        .map(drop),
                );
                answers.push(
                    fx.mgr
                        .structure_apply_on("w1", &TabPlace::new(database, target), &items, &ops, confirmed, None)
                        .await
                        .map(drop),
                );
            }
            answers.push(
                fx.mgr
                    .changes_preview_on("w1", &TabPlace::new(database, target), &items, std::slice::from_ref(&change))
                    .await
                    .map(drop),
            );
            answers.push(
                fx.mgr
                    .structure_preview_on("w1", &TabPlace::new(database, target), &items, &ops)
                    .await
                    .map(drop),
            );
            for (i, a) in answers.into_iter().enumerate() {
                let e = a.expect_err("refused");
                assert_eq!(
                    (e.kind, e.message.as_str()),
                    (ErrorKind::Invalid, TAB_ON_OTHER_TARGET),
                    "{target:?} call {i}"
                );
            }
        }
        assert_eq!(calls.load(SeqCst), 0, "nothing was read");
        assert!(fx.mgr.state().workspaces["w1"].applying.is_none());
        // The tab of the workspace's target gets as far as the safe mode question.
        let target = target_of(&fx.mgr, "w1");
        let e = fx
            .mgr
            .changes_apply_on("w1", &TabPlace::new(database, Some(&target)), &items, &[change], false, None)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
    }

    /// Simulates what `switch_database` does to the workspace in its swap step.
    fn swap_to_other_database(fx: &Fx, id: &str) {
        let mut st = fx.mgr.state();
        let ws = st.workspaces.get_mut(id).unwrap();
        ws.browse = AnySession::Sql(Arc::new(CatalogSession(Arc::default())));
        ws.database = Some("other".into());
        ws.database_epoch += 1;
    }

    /// #542: a read on the browse connection that was in flight when the database changed
    /// is dropped, whatever it answered; when the old connection was closed under it, it is
    /// not run again on the new one.
    #[tokio::test]
    async fn a_browse_read_is_answered_only_from_the_database_it_started_on() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        for lost in [false, true] {
            let calls = AtomicUsize::new(0);
            let out = fx
                .mgr
                .on_browse_any("w1", |_| {
                    let n = calls.fetch_add(1, SeqCst);
                    if n == 0 {
                        swap_to_other_database(&fx, "w1");
                    }
                    async move {
                        if lost && n == 0 {
                            Err(AppError::new(ErrorKind::ConnectionLost, "closed"))
                        } else {
                            Ok(n)
                        }
                    }
                })
                .await;
            let e = out.expect_err("answered from the other database");
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Cancelled, DATABASE_CHANGED_DURING_READ),
                "lost: {lost}"
            );
            assert_eq!(calls.load(SeqCst), 1, "lost: {lost}");
        }
        // A read that starts after the switch reads the new database.
        assert_eq!(
            fx.mgr
                .on_browse_any("w1", |_| async { Ok(7) })
                .await
                .unwrap(),
            7
        );
    }

    /// The retry of a lost read still happens when the connection was rebuilt on the same
    /// database (another caller rebuilt it meanwhile).
    #[tokio::test]
    async fn a_lost_read_is_retried_when_the_database_did_not_change() {
        let fx = fixture();
        insert_catalog_workspace(&fx, "w1");
        let calls = AtomicUsize::new(0);
        let out = fx
            .mgr
            .on_browse_any("w1", |_| {
                let n = calls.fetch_add(1, SeqCst);
                if n == 0 {
                    let mut st = fx.mgr.state();
                    st.workspaces.get_mut("w1").unwrap().browse =
                        AnySession::Sql(Arc::new(CatalogSession(Arc::default())));
                }
                async move {
                    if n == 0 {
                        Err(AppError::new(ErrorKind::ConnectionLost, "closed"))
                    } else {
                        Ok(n)
                    }
                }
            })
            .await;
        assert_eq!(out.unwrap(), 1);
    }

    #[tokio::test]
    async fn sqlite_workspace_reports_its_database_and_refuses_to_switch() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        assert_eq!(ws.database, None);
        let e = fx
            .mgr
            .switch_database(&ws.workspace_id, "other")
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, "this connection does not switch database; use the schema instead");
        assert_eq!(
            fx.mgr.databases_list(&ws.workspace_id).await.unwrap(),
            ["main"]
        );
        assert!(
            fx.mgr
                .routines_list(&ws.workspace_id, None)
                .await
                .unwrap()
                .is_empty()
        );
        let cat = fx.mgr.catalog(&ws.workspace_id, None, false).await.unwrap();
        assert_eq!(cat.schema.as_deref(), Some("main"));
        // A SQL session on an explicit database: only where the connection switches.
        let e = fx
            .mgr
            .open_sql_session_on(&ws.workspace_id, Some("other"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(e.message, "this connection does not switch database; use the schema instead");
        assert!(
            fx.mgr
                .open_sql_session_on(&ws.workspace_id, None)
                .await
                .is_ok()
        );
    }

    async fn stubborn_session(fx: &Fx, delay: Duration) -> (String, Arc<AtomicUsize>) {
        stubborn_session_with(fx, delay, Duration::ZERO).await
    }

    async fn stubborn_session_with(
        fx: &Fx,
        delay: Duration,
        cancel_delay: Duration,
    ) -> (String, Arc<AtomicUsize>) {
        let ws = sqlite_ws(fx).await;
        let cancels = Arc::new(AtomicUsize::new(0));
        let session: Arc<dyn Session> =
            Arc::new(StubbornSession::new(delay, cancel_delay, cancels.clone()));
        let sid = fx
            .mgr
            .register_sql_session(&ws.workspace_id, session)
            .await
            .unwrap();
        (sid, cancels)
    }

    #[tokio::test]
    async fn close_workspace_cancels_the_browse_query_first() {
        let fx = fixture();
        let cancels = Arc::new(AtomicUsize::new(0));
        let browse: Arc<dyn Session> = Arc::new(StubbornSession::new(
            Duration::ZERO,
            Duration::ZERO,
            cancels.clone(),
        ));
        insert_stub_workspace(&fx.mgr, "w-stub", browse);
        fx.mgr.close_workspace("w-stub").await.unwrap();
        assert_eq!(cancels.load(Ordering::SeqCst), 1);
    }

    /// A workspace (PostgreSQL, no secrets, no tunnel) whose browse connection is `browse`.
    fn insert_stub_workspace(mgr: &SessionManager, id: &str, browse: Arc<dyn Session>) {
        mgr.state().workspaces.insert(
            id.into(),
            Workspace {
                config: cfg(DriverKind::Postgres, PasswordMode::None),
                held_password: None,
                held_ssh_secret: None,
                tunnel: Default::default(),
                browse: AnySession::Sql(browse),
                browse_tunnel: None,
                browse_lost: false,
                sql_sessions: Vec::new(),
                table_info: HashMap::new(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Counts::default(),
                pages: Counts::default(),
                database: None,
                opened_database: None,
                traffic: Default::default(),
                measured: false,
                rate: Default::default(),
                tls: Default::default(),
            },
        );
    }

    /// A statement that runs for an hour and ignores its cancel.
    const HOUR: Duration = Duration::from_secs(3600);
    /// Virtual-time margin over a bound (poll steps).
    const SLACK: Duration = Duration::from_millis(100);

    /// Starts `session.execute` (an hour long): the session is busy until it returns.
    async fn busy(session: &Arc<StubbornSession>) -> tokio::task::JoinHandle<()> {
        let s = session.clone();
        let task = tokio::spawn(async move {
            let _ = s.execute("a").await;
        });
        while session.running.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
        task
    }

    /// A statement that ignores its cancel must not hold up closing its session (MySQL's
    /// close waits for the statement in flight): the close gives up waiting after its
    /// bound and the session is gone at once.
    #[tokio::test(start_paused = true)]
    async fn close_sql_session_is_bounded_when_the_statement_ignores_cancel() {
        let fx = fixture();
        let (sid, cancels) = stubborn_session(&fx, HOUR).await;
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let _batch =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a"]), false, sink).await });
        c.wait_for("started0").await;
        let start = Instant::now();
        fx.mgr.close_sql_session(&sid).await.unwrap();
        let took = start.elapsed();
        assert!(
            took >= CANCEL_TIMEOUT && took <= CANCEL_TIMEOUT + CLOSE_TIMEOUT + SLACK,
            "{took:?}"
        );
        assert!(cancels.load(Ordering::SeqCst) > 0);
        assert_eq!(
            fx.mgr.cancel(&sid).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    /// Closing a workspace stops its connections all at once: with three of them stuck
    /// (two SQL sessions and the browse connection), it takes one cancel bound and one
    /// close bound, not one per connection.
    #[tokio::test(start_paused = true)]
    async fn close_workspace_closes_its_connections_concurrently() {
        let fx = fixture();
        let stuck = || Arc::new(StubbornSession::new(HOUR, Duration::ZERO, Arc::default()));
        let browse = stuck();
        insert_stub_workspace(&fx.mgr, "w-stub", browse.clone());
        let mut batches = Vec::new();
        for _ in 0..2 {
            let sid = fx
                .mgr
                .register_sql_session("w-stub", stuck())
                .await
                .unwrap();
            let mut c = Collector::new();
            let sink = c.sink();
            let (mgr, s) = (fx.mgr.clone(), sid.clone());
            batches.push(tokio::spawn(async move {
                mgr.execute_batch(&s, sql(&["a"]), false, sink).await
            }));
            c.wait_for("started0").await;
        }
        let _browse_query = busy(&browse).await;
        let start = Instant::now();
        fx.mgr.close_workspace("w-stub").await.unwrap();
        let took = start.elapsed();
        assert!(took <= CANCEL_TIMEOUT + CLOSE_TIMEOUT + SLACK, "{took:?}");
        assert_eq!(
            fx.mgr.browse("w-stub").await.err().unwrap().kind,
            ErrorKind::NotFound
        );
    }

    /// A connection opened for a workspace closed meanwhile is closed without waiting
    /// past the close bound for a statement that holds it.
    #[tokio::test(start_paused = true)]
    async fn connection_for_a_closed_workspace_is_closed_within_the_bound() {
        let fx = fixture();
        let session = Arc::new(StubbornSession::new(HOUR, Duration::ZERO, Arc::default()));
        let _query = busy(&session).await;
        let start = Instant::now();
        let err = fx
            .mgr
            .register_sql_session("closed", session)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert!(
            start.elapsed() <= CLOSE_TIMEOUT + SLACK,
            "{:?}",
            start.elapsed()
        );
    }

    /// The end of a browse rebuild (`browse_any`), both ways, with the connection to close
    /// held by a statement: the workspace closed while the fresh connection was being
    /// opened (fresh closed, NotFound), and the normal swap (old closed, fresh returned).
    /// Each returns within the close bound.
    #[tokio::test(start_paused = true)]
    async fn browse_rebuild_closes_within_the_bound_both_ways() {
        let stuck = || Arc::new(StubbornSession::new(HOUR, Duration::ZERO, Arc::default()));

        let fresh = stuck();
        let _query = busy(&fresh).await;
        let start = Instant::now();
        let err = settle_browse_swap("closed", None, AnySession::Sql(fresh))
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, ErrorKind::NotFound);
        assert!(
            start.elapsed() <= CLOSE_TIMEOUT + SLACK,
            "{:?}",
            start.elapsed()
        );

        let (old, fresh) = (stuck(), stuck());
        let _query = busy(&old).await;
        let start = Instant::now();
        let fresh: Arc<dyn Session> = fresh;
        let got = settle_browse_swap(
            "w",
            Some(AnySession::Sql(old)),
            AnySession::Sql(fresh.clone()),
        )
        .await
        .unwrap();
        assert!(Arc::ptr_eq(got.sql().unwrap(), &fresh));
        assert!(
            start.elapsed() <= CLOSE_TIMEOUT + SLACK,
            "{:?}",
            start.elapsed()
        );
    }

    #[tokio::test]
    async fn job_session_is_dedicated() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let wid = ws.workspace_id.clone();
        let browse = fx.mgr.browse(&wid).await.unwrap();
        // A long read holds the browse connection (one SQLite connection runs one call
        // at a time).
        let busy = {
            let browse = browse.clone();
            tokio::spawn(async move { browse.execute(INFINITE_CTE).await })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(200), browse.execute("SELECT 1"))
                .await
                .is_err(),
            "the browse connection is busy"
        );
        let job = fx.mgr.open_job_session(&wid).await.unwrap();
        let out = tokio::time::timeout(WAIT, job.execute("SELECT count(*) FROM items"))
            .await
            .expect("the job connection answers while the browse connection is busy")
            .unwrap();
        assert_eq!(out.result.unwrap().rows, vec![vec![CellValue::Int(2)]]);
        // Not a query tab: closing the workspace does not know it, the job closes it.
        assert!(fx.mgr.state().sessions.is_empty());
        assert!(fx.mgr.state().workspaces[&wid].sql_sessions.is_empty());
        job.close().await.unwrap();
        browse.canceller().cancel().await.unwrap();
        assert_eq!(busy.await.unwrap().unwrap_err().kind, ErrorKind::Cancelled);

        let err = fx.mgr.open_job_session("unknown").await.err().unwrap();
        assert_eq!(err.kind, ErrorKind::NotFound);
        // A connection without SQL is refused before anything connects.
        fx.mgr.state().workspaces.insert(
            "w-docs".into(),
            Workspace {
                config: cfg(DriverKind::MongoDb, PasswordMode::None),
                held_password: None,
                held_ssh_secret: None,
                tunnel: Default::default(),
                browse: AnySession::Sql(browse),
                browse_tunnel: None,
                browse_lost: false,
                sql_sessions: Vec::new(),
                table_info: HashMap::new(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Counts::default(),
                pages: Counts::default(),
                database: None,
                opened_database: None,
                traffic: Default::default(),
                measured: false,
                rate: Default::default(),
                tls: Default::default(),
            },
        );
        let err = fx.mgr.open_job_session("w-docs").await.err().unwrap();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, "not supported by this connection")
        );
    }

    #[tokio::test]
    async fn job_session_racing_a_close_is_closed() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        // Another program holds the database: opening the job's connection waits for it
        // (busy timeout) while the workspace is closed.
        let locker = rusqlite::Connection::open(&fx.db_path).unwrap();
        locker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let opening = {
            let (mgr, wid) = (fx.mgr.clone(), ws.workspace_id.clone());
            tokio::spawn(async move { mgr.open_job_session(&wid).await })
        };
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!opening.is_finished(), "the connection waits for the lock");
        fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
        locker.execute_batch("ROLLBACK").unwrap();
        let err = tokio::time::timeout(WAIT, opening)
            .await
            .expect("the open ends once the lock is released")
            .unwrap()
            .err()
            .expect("no connection for a job of a closed workspace");
        assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
    }

    #[tokio::test]
    async fn close_workspace_cancels_its_transfers() {
        use crate::transfer::jobs::JobKind;
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let other = sqlite_ws(&fx).await;
        let transfers = fx.mgr.transfers();
        let mine = transfers.begin(&ws.workspace_id, JobKind::Export).unwrap();
        let theirs = transfers.begin(&other.workspace_id, JobKind::Import).unwrap();
        let (mine_job, theirs_job) = (Arc::clone(&mine), Arc::clone(&theirs));
        let cancels = Arc::new(AtomicUsize::new(0));
        mine.set_canceller(Arc::new(CountingCanceller(cancels.clone(), Duration::ZERO)));
        // The job ends once its driver cancel arrived, as a running export would.
        let runner = {
            let cancels = cancels.clone();
            tokio::spawn(async move {
                while cancels.load(Ordering::SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                drop(mine);
            })
        };
        fx.mgr.close_workspace(&ws.workspace_id).await.unwrap();
        assert!(mine_job.is_cancelled());
        assert!(mine_job.is_finished(), "the close waited for the job");
        assert!(cancels.load(Ordering::SeqCst) >= 1);
        assert!(!theirs_job.is_cancelled(), "another workspace's job keeps running");
        runner.await.unwrap();
        drop(theirs);
        fx.mgr.close_workspace(&other.workspace_id).await.unwrap();
    }

    /// Serves a one-column table and counts `table_info` calls; `missing` is NotFound.
    /// Each `table_info` call waits for `.1` (tests hold it to keep a read in flight).
    struct MetaSession(Arc<AtomicUsize>, Arc<tokio::sync::Mutex<()>>);

    #[async_trait]
    impl SessionBase for MetaSession {
        fn server_version(&self) -> String {
            "meta".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(CountingCanceller(Arc::default(), Duration::ZERO))
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl Session for MetaSession {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "meta"))
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "meta"))
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "meta"))
        }
        async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
            self.0.fetch_add(1, Ordering::SeqCst);
            let _hold = self.1.lock().await;
            if obj.name == "missing" {
                return Err(AppError::new(ErrorKind::NotFound, "missing"));
            }
            Ok(TableInfo {
                object: obj.clone(),
                kind: ObjectKind::Table,
                columns: vec![],
                primary_key: vec![],
                indexes: vec![],
                foreign_keys: vec![],
                row_key: None,
                has_rowid: false,
                identity: None,
                order_key: Vec::new(),
            })
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            Ok(String::new())
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "meta"))
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Ok(vec![])
        }
    }

    /// A workspace whose browse connection is a [`MetaSession`]; returns its call count.
    fn meta_workspace(fx: &Fx, id: &str) -> Arc<AtomicUsize> {
        meta_workspace_held(fx, id, Arc::default())
    }

    fn meta_workspace_held(
        fx: &Fx,
        id: &str,
        hold: Arc<tokio::sync::Mutex<()>>,
    ) -> Arc<AtomicUsize> {
        let calls = Arc::new(AtomicUsize::new(0));
        fx.mgr.state().workspaces.insert(
            id.into(),
            Workspace {
                config: cfg(DriverKind::Postgres, PasswordMode::None),
                held_password: None,
                held_ssh_secret: None,
                tunnel: Default::default(),
                browse: AnySession::Sql(Arc::new(MetaSession(calls.clone(), hold))),
                browse_tunnel: None,
                browse_lost: false,
                sql_sessions: Vec::new(),
                table_info: HashMap::new(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Counts::default(),
                pages: Counts::default(),
                database: None,
                opened_database: None,
                traffic: Default::default(),
                measured: false,
                rate: Default::default(),
                tls: Default::default(),
            },
        );
        calls
    }

    fn obj(schema: Option<&str>, name: &str) -> ObjectRef {
        ObjectRef {
            schema: schema.map(Into::into),
            name: name.into(),
        }
    }

    fn page(object: ObjectRef, filters: Vec<Filter>) -> PageRequest {
        PageRequest {
            object,
            limit: 300,
            offset: 0,
            sort: None,
            filters,
            combine: FilterCombine::And,
        }
    }

    fn filter(col: Option<&str>, op: FilterOp, values: &[&str]) -> Filter {
        Filter {
            column: col.map(Into::into),
            op,
            values: values.iter().map(|v| v.to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn filters_preview_sql_is_the_where_of_the_page() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let a_or_b = vec![
            filter(Some("name"), FilterOp::Eq, &["a-secret"]),
            filter(Some("name"), FilterOp::Contains, &["b-secret"]),
        ];
        let w = fx
            .mgr
            .filters_preview_sql(&ws, &items, &a_or_b, FilterCombine::Or)
            .await
            .unwrap();
        assert_eq!(
            w.sql,
            r#"WHERE ("name" = ?) OR ("name" LIKE '%' || ? || '%' ESCAPE '!')"#
        );
        assert!(!w.sql.contains("secret"));
        // For display only: the values written as SQLite literals.
        assert_eq!(
            w.display,
            r#"WHERE ("name" = 'a-secret') OR ("name" LIKE '%b-secret%' ESCAPE '!')"#
        );
        let none = fx
            .mgr
            .filters_preview_sql(&ws, &items, &[], FilterCombine::And)
            .await
            .unwrap();
        assert_eq!((none.sql.as_str(), none.display.as_str()), ("", ""));
        let bad = vec![filter(Some("nope"), FilterOp::Eq, &["1"])];
        assert_eq!(
            fx.mgr
                .filters_preview_sql(&ws, &items, &bad, FilterCombine::And)
                .await
                .unwrap_err()
                .kind,
            ErrorKind::Invalid
        );
    }

    /// A filter SQLite takes seconds to evaluate (a recursive count to a billion).
    fn slow_filter() -> Filter {
        filter(
            None,
            FilterOp::Raw,
            &["(WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
               WHERE x < 1000000000) SELECT count(*) FROM c) > 0"],
        )
    }

    /// The ctl of count `id`, once its statement runs on the browse connection.
    async fn running_count(fx: &Fx, ws: &str, id: &str) -> Arc<CountCtl> {
        tokio::time::timeout(WAIT, async {
            loop {
                let ctl = fx.mgr.state().workspaces[ws].counts.running.get(id).cloned();
                if let Some(ctl) = ctl.filter(|c| c.cancel.is_armed()) {
                    return ctl;
                }
                tokio::time::sleep(POLL).await;
            }
        })
        .await
        .expect("the count never started")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_cancel_stops_a_running_count_and_the_browse_connection_stays_usable() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let slow = vec![slow_filter()];
        let count = {
            let (mgr, ws, items) = (fx.mgr.clone(), ws.clone(), items.clone());
            tokio::spawn(async move {
                mgr.table_count_with_id(&ws, &items, &slow, FilterCombine::And, 10, Some("c1"))
                    .await
            })
        };
        running_count(&fx, &ws, "c1").await;
        let started = Instant::now();
        tokio::time::timeout(WAIT, fx.mgr.table_count_cancel(&ws, "c1"))
            .await
            .expect("cancel timed out")
            .unwrap();
        let res = tokio::time::timeout(WAIT, count).await.unwrap().unwrap();
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < CANCEL_TIMEOUT);
        assert!(fx.mgr.state().workspaces[&ws].counts.running.is_empty());
        // The browse connection goes on: a page, then counts with and without filters.
        let rows = fx.mgr.table_page(&ws, &page(items.clone(), vec![])).await;
        assert_eq!(rows.unwrap().rows.len(), 2);
        let only_b = vec![filter(Some("name"), FilterOp::Eq, &["b"])];
        let n = fx
            .mgr
            .table_count_with_id(&ws, &items, &only_b, FilterCombine::And, 10, Some("c2"))
            .await;
        assert_eq!(n.unwrap(), RowCount::Exact(1));
        let n = fx
            .mgr
            .table_count_with_id(&ws, &items, &[], FilterCombine::And, 10, Some("c3"))
            .await;
        assert_eq!(n.unwrap(), RowCount::Exact(2));
        assert!(fx.mgr.state().workspaces[&ws].counts.running.is_empty());
        // A cancel once it ended is a no-op.
        fx.mgr.table_count_cancel(&ws, "c2").await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_cancel_that_overtakes_its_count_stops_it_at_once() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let slow = vec![slow_filter()];
        // The cancel command arrives first: the count never runs its statement.
        fx.mgr.table_count_cancel(&ws, "early").await.unwrap();
        let started = Instant::now();
        let e = fx
            .mgr
            .table_count_with_id(&ws, &items, &slow, FilterCombine::And, 10, Some("early"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(1));
        // Used once: the same id counts normally afterwards.
        let n = fx
            .mgr
            .table_count_with_id(&ws, &items, &[], FilterCombine::And, 10, Some("early"))
            .await;
        assert_eq!(n.unwrap(), RowCount::Exact(2));
        // Only the latest early cancels are kept.
        for i in 0..=EARLY_CANCELS_KEPT {
            fx.mgr.table_count_cancel(&ws, &format!("e{i}")).await.unwrap();
        }
        let counts = |id: &str| {
            let (mgr, ws, items) = (fx.mgr.clone(), ws.clone(), items.clone());
            let id = id.to_string();
            async move {
                mgr.table_count_with_id(&ws, &items, &[], FilterCombine::And, 10, Some(&id))
                    .await
            }
        };
        assert_eq!(counts("e0").await.unwrap(), RowCount::Exact(2));
        let last = format!("e{EARLY_CANCELS_KEPT}");
        assert_eq!(counts(&last).await.unwrap_err().kind, ErrorKind::Cancelled);
        assert_eq!(
            fx.mgr.table_count_cancel("nope", "x").await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancel_still_unfinished_at_its_deadline_is_an_error() {
        let sends = AtomicUsize::new(0);
        let e = resend_cancel(&AtomicBool::new(false), || async {
            sends.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection);
        assert!(e.message.contains("still running"), "{}", e.message);
        assert!(sends.load(Ordering::SeqCst) > 1, "re-sent until the deadline");
        // Finished: Ok, nothing sent.
        let none = resend_cancel(&AtomicBool::new(true), || async {
            Err(AppError::new(ErrorKind::Invalid, "nothing runs: never sent"))
        })
        .await;
        assert!(none.is_ok());
    }

    /// Every cancel loop of the manager (`resend_cancel`; `request_cancel` runs the same
    /// [`resend_until`]): a re-send cut by the deadline is no answer of the driver (#646,
    /// the rule of #645). Each send takes 150 ms, so one is in flight at the 5 s deadline.
    #[tokio::test(start_paused = true)]
    async fn a_resend_cut_by_the_deadline_keeps_the_accurate_message() {
        const TAKES: Duration = Duration::from_millis(150);
        assert!(!CANCEL_TIMEOUT.as_millis().is_multiple_of(TAKES.as_millis()));
        let sends = AtomicUsize::new(0);
        let started = Instant::now();
        let e = resend_cancel(&AtomicBool::new(false), || async {
            sends.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(TAKES).await;
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(started.elapsed(), CANCEL_TIMEOUT);
        assert!(sends.load(Ordering::SeqCst) > 1);
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, CANCEL_TIMED_OUT)
        );
        // Every send refused, the last one cut: the refusal is what is reported.
        let e = resend_cancel(&AtomicBool::new(false), || async {
            tokio::time::sleep(TAKES).await;
            Err(AppError::new(ErrorKind::Connection, "refused"))
        })
        .await
        .unwrap_err();
        assert_eq!(e.message, "refused");
        // The first send never answered: the request itself timed out.
        let sends = AtomicUsize::new(0);
        let e = resend_cancel(&AtomicBool::new(false), || async {
            sends.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(2 * CANCEL_TIMEOUT).await;
            Ok(())
        })
        .await
        .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, CANCEL_REQUEST_TIMED_OUT)
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn count_ids_are_unique_while_running() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let slow = vec![slow_filter()];
        let count = {
            let (mgr, ws, items, slow) = (fx.mgr.clone(), ws.clone(), items.clone(), slow.clone());
            tokio::spawn(async move {
                mgr.table_count_with_id(&ws, &items, &slow, FilterCombine::And, 10, Some("dup"))
                    .await
            })
        };
        running_count(&fx, &ws, "dup").await;
        let e = fx
            .mgr
            .table_count_with_id(&ws, &items, &[], FilterCombine::And, 10, Some("dup"))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        // The refused one left the running count (and its cancel) alone.
        fx.mgr.table_count_cancel(&ws, "dup").await.unwrap();
        let res = tokio::time::timeout(WAIT, count).await.unwrap().unwrap();
        assert_eq!(res.unwrap_err().kind, ErrorKind::Cancelled);
    }

    #[tokio::test]
    async fn table_page_and_count_apply_filters() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let all = fx
            .mgr
            .table_page(&ws, &page(items.clone(), vec![]))
            .await
            .unwrap();
        assert_eq!(all.rows.len(), 2);
        let mut sorted = page(items.clone(), vec![]);
        sorted.sort = Some(("name".into(), SortDir::Desc));
        let rows = fx.mgr.table_page(&ws, &sorted).await.unwrap().rows;
        assert_eq!(rows[0][1], CellValue::Text("b".into()));

        let only_b = vec![filter(Some("name"), FilterOp::Eq, &["b"])];
        let rs = fx
            .mgr
            .table_page(&ws, &page(items.clone(), only_b.clone()))
            .await
            .unwrap();
        assert_eq!(
            rs.rows,
            vec![vec![CellValue::Int(2), CellValue::Text("b".into())]]
        );

        assert_eq!(
            fx.mgr
                .table_count(&ws, &items, &[], FilterCombine::And, EXACT_COUNT_THRESHOLD)
                .await
                .unwrap(),
            RowCount::Exact(2)
        );
        assert_eq!(
            fx.mgr
                .table_count(
                    &ws,
                    &items,
                    &only_b,
                    FilterCombine::And,
                    EXACT_COUNT_THRESHOLD
                )
                .await
                .unwrap(),
            RowCount::Exact(1)
        );
        // OR widens: a row matching either filter counts once, the page lists both.
        let a_or_b = vec![
            filter(Some("name"), FilterOp::Eq, &["a"]),
            filter(Some("name"), FilterOp::Eq, &["b"]),
        ];
        let mut either = page(items.clone(), a_or_b.clone());
        either.combine = FilterCombine::Or;
        assert_eq!(fx.mgr.table_page(&ws, &either).await.unwrap().rows.len(), 2);
        assert_eq!(
            fx.mgr
                .table_count(
                    &ws,
                    &items,
                    &a_or_b,
                    FilterCombine::Or,
                    EXACT_COUNT_THRESHOLD
                )
                .await
                .unwrap(),
            RowCount::Exact(2)
        );
        assert_eq!(
            fx.mgr
                .table_count(
                    &ws,
                    &items,
                    &a_or_b,
                    FilterCombine::And,
                    EXACT_COUNT_THRESHOLD
                )
                .await
                .unwrap(),
            RowCount::Exact(0)
        );
        // The exact count threshold is the caller's (the user setting): with filters, the
        // count stops one past it ("at least" the threshold). SQLite counts unfiltered
        // tables exactly whatever the threshold.
        let both = vec![filter(Some("name"), FilterOp::Gte, &["a"])];
        assert_eq!(
            fx.mgr
                .table_count(&ws, &items, &both, FilterCombine::And, 1)
                .await
                .unwrap(),
            RowCount::Estimate(1)
        );
        assert_eq!(
            fx.mgr
                .table_count(&ws, &items, &both, FilterCombine::And, 2)
                .await
                .unwrap(),
            RowCount::Exact(2)
        );
        assert_eq!(
            fx.mgr
                .table_count(&ws, &items, &[], FilterCombine::And, 1)
                .await
                .unwrap(),
            RowCount::Exact(2)
        );
        let none = vec![filter(None, FilterOp::Contains, &["zz"])];
        assert_eq!(
            fx.mgr
                .table_count(
                    &ws,
                    &items,
                    &none,
                    FilterCombine::And,
                    EXACT_COUNT_THRESHOLD
                )
                .await
                .unwrap(),
            RowCount::Exact(0)
        );

        let bad = vec![filter(Some("nope"), FilterOp::Eq, &["1"])];
        let e = fx
            .mgr
            .table_page(&ws, &page(items.clone(), bad.clone()))
            .await;
        assert_eq!(e.unwrap_err().kind, ErrorKind::Invalid);
        let e = fx
            .mgr
            .table_count(&ws, &items, &bad, FilterCombine::And, EXACT_COUNT_THRESHOLD)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = fx
            .mgr
            .table_page(&ws, &page(obj(Some("main"), "missing"), vec![]))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn table_info_is_cached_per_workspace_and_object() {
        let fx = fixture();
        let calls = meta_workspace(&fx, "w1");
        let a = obj(Some("public"), "a");
        let first = fx.mgr.table_info("w1", &a).await.unwrap();
        let again = fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.object, a);

        // Another object (or the same name in another schema) is another entry.
        fx.mgr.table_info("w1", &obj(None, "a")).await.unwrap();
        fx.mgr
            .table_info("w1", &obj(Some("other"), "a"))
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // Refresh = invalidate, then one more driver call.
        fx.mgr.invalidate_table_info("w1", &a);
        let fresh = fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        assert!(!Arc::ptr_eq(&first, &fresh));
        fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 4);

        // Errors are not cached.
        let missing = obj(None, "missing");
        for n in 5..=6 {
            let e = fx.mgr.table_info("w1", &missing).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound);
            assert_eq!(calls.load(Ordering::SeqCst), n);
        }

        // Workspaces never share entries.
        let other = meta_workspace(&fx, "w2");
        fx.mgr.table_info("w2", &a).await.unwrap();
        assert_eq!(other.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 6);
    }

    #[tokio::test]
    async fn invalidation_wins_over_an_in_flight_read() {
        let fx = fixture();
        let hold = Arc::new(tokio::sync::Mutex::new(()));
        let calls = meta_workspace_held(&fx, "w1", hold.clone());
        let a = obj(None, "a");
        let held = hold.lock().await;
        let (m, o) = (fx.mgr.clone(), a.clone());
        let read = tokio::spawn(async move { m.table_info("w1", &o).await });
        while calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        // The read started before the invalidation: its (possibly stale) result is
        // returned but must not be cached.
        fx.mgr.invalidate_table_info("w1", &a);
        drop(held);
        read.await.unwrap().unwrap();
        fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // That one was cached.
        fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn changes_apply_preview_and_cell_value_on_sqlite() {
        use crate::driver::dml::{EditValue, RowChange, RowKey};
        let fx = fixture();
        let ws = sqlite_ws(&fx).await.workspace_id;
        let items = obj(Some("main"), "items");
        let key = |id| RowKey(vec![("id".into(), CellValue::Int(id))]);
        let changes = vec![
            RowChange::Update {
                key: key(1),
                set: vec![("name".into(), EditValue::Text("o'k".into()))],
            },
            RowChange::Insert {
                values: vec![("name".into(), EditValue::Text("c".into()))],
            },
            RowChange::Delete { key: key(2) },
        ];
        assert_eq!(
            fx.mgr.changes_preview(&ws, &items, &changes).await.unwrap(),
            vec![
                r#"UPDATE "main"."items" SET "name" = 'o''k' WHERE "id" = '1'"#,
                r#"INSERT INTO "main"."items" ("name") VALUES ('c')"#,
                r#"DELETE FROM "main"."items" WHERE "id" = '2'"#,
            ]
        );
        let o = fx
            .mgr
            .changes_apply(&ws, &items, &changes, false)
            .await
            .unwrap();
        assert!(o.applied, "{o:?}");
        assert_eq!(o.affected, vec![1, 1, 1]);
        let rows = fx
            .mgr
            .table_page(&ws, &page(items.clone(), vec![]))
            .await
            .unwrap()
            .rows;
        assert_eq!(
            rows,
            vec![
                vec![CellValue::Int(1), CellValue::Text("o'k".into())],
                vec![CellValue::Int(3), CellValue::Text("c".into())],
            ]
        );
        assert_eq!(
            fx.mgr
                .cell_value(&ws, &items, &key(3), "name")
                .await
                .unwrap(),
            CellValue::Text("c".into())
        );
        let e = fx
            .mgr
            .cell_value(&ws, &items, &key(2), "name")
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);

        // Row 2 is gone: the whole batch rolls back, the cache stays.
        let before = fx.mgr.table_info(&ws, &items).await.unwrap();
        let o = fx
            .mgr
            .changes_apply(
                &ws,
                &items,
                &[
                    RowChange::Delete { key: key(1) },
                    RowChange::Delete { key: key(2) },
                ],
                false,
            )
            .await
            .unwrap();
        assert_eq!((o.applied, o.failed_index), (false, Some(1)));
        assert_eq!(o.error.unwrap().message, STALE_ROW);
        assert!(Arc::ptr_eq(
            &before,
            &fx.mgr.table_info(&ws, &items).await.unwrap()
        ));
        assert_eq!(
            fx.mgr
                .table_count(&ws, &items, &[], FilterCombine::And, EXACT_COUNT_THRESHOLD)
                .await
                .unwrap(),
            RowCount::Exact(2)
        );
    }

    #[tokio::test]
    async fn closing_a_workspace_drops_its_table_info() {
        let fx = fixture();
        let calls = meta_workspace(&fx, "w1");
        let a = obj(None, "a");
        fx.mgr.table_info("w1", &a).await.unwrap();
        fx.mgr.close_workspace("w1").await.unwrap();
        let e = fx.mgr.table_info("w1", &a).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        // Same id reopened: a fresh cache.
        let again = meta_workspace(&fx, "w1");
        fx.mgr.table_info("w1", &a).await.unwrap();
        assert_eq!(again.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Invalidating on an unknown workspace is a no-op.
        fx.mgr.invalidate_table_info("nope", &a);
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_resends_and_stops_after_ok_statement() {
        let fx = fixture();
        let (sid, cancels) = stubborn_session(&fx, Duration::from_millis(500)).await;
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a", "b"]), false, sink).await });
        c.wait_for("started0").await;
        fx.mgr.cancel(&sid).await.unwrap();
        batch.await.unwrap().unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:true"]);
        let n = cancels.load(Ordering::SeqCst);
        assert!(
            n >= 2,
            "cancel must be re-sent until the statement returns, got {n}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_is_bounded_when_statement_ignores_it() {
        let fx = fixture();
        let (sid, cancels) = stubborn_session(&fx, Duration::from_secs(60)).await;
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a"]), false, sink).await });
        c.wait_for("started0").await;
        let start = tokio::time::Instant::now();
        // Every cancel was sent fine, but the statement still runs: not a success.
        let err = fx.mgr.cancel(&sid).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Connection, CANCEL_TIMED_OUT)
        );
        let took = start.elapsed();
        assert!(
            took >= Duration::from_secs(5) && took < Duration::from_secs(6),
            "{took:?}"
        );
        let n = cancels.load(Ordering::SeqCst);
        assert!(
            (40..=60).contains(&n),
            "~one cancel per 100 ms for 5 s, got {n}"
        );
        batch.await.unwrap().unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:true"]);
    }

    /// A second cancel while the first one re-sends has the same contract: it returns when
    /// the statement stopped, or with the timeout error, never Ok while it still runs. One
    /// loop re-sends for both.
    #[tokio::test(start_paused = true)]
    async fn a_concurrent_cancel_has_the_same_contract() {
        let fx = fixture();
        for (delay, stops) in [(HOUR, false), (Duration::from_millis(500), true)] {
            let (sid, cancels) = stubborn_session(&fx, delay).await;
            let mut c = Collector::new();
            let sink = c.sink();
            let (mgr, s) = (fx.mgr.clone(), sid.clone());
            let batch =
                tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a"]), false, sink).await });
            c.wait_for("started0").await;
            let (mgr, s) = (fx.mgr.clone(), sid.clone());
            let first = tokio::spawn(async move { mgr.cancel(&s).await });
            tokio::time::sleep(Duration::from_millis(50)).await;
            let second = fx.mgr.cancel(&sid).await;
            let first = first.await.unwrap();
            for (which, got) in [("first", first), ("second", second)] {
                match (stops, got) {
                    (true, Ok(())) => {}
                    (false, Err(e)) => assert_eq!(
                        (e.kind, e.message.as_str()),
                        (ErrorKind::Connection, CANCEL_TIMED_OUT),
                        "{which}"
                    ),
                    (_, got) => panic!("{which} cancel, statement stops: {stops}: {got:?}"),
                }
            }
            let n = cancels.load(Ordering::SeqCst);
            assert!(n <= 60, "one loop re-sends, got {n}");
            if stops {
                batch.await.unwrap().unwrap();
            }
        }
    }

    /// A cancel loop from batch 1 outlives it (its re-sent cancel is slow). A cancel
    /// issued while batch 2 waits for that loop must still stop batch 2 before its
    /// first statement.
    #[tokio::test(start_paused = true)]
    async fn cancel_during_wait_for_previous_cancel_loop_is_not_lost() {
        let fx = fixture();
        let (sid, _cancels) =
            stubborn_session_with(&fx, Duration::from_millis(200), Duration::from_secs(1)).await;
        let mut c1 = Collector::new();
        let sink = c1.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch1 =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["a"]), false, sink).await });
        c1.wait_for("started0").await;
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let cancel1 = tokio::spawn(async move { mgr.cancel(&s).await });
        c1.wait_for("batch:true").await;
        batch1.await.unwrap().unwrap();
        assert!(
            !cancel1.is_finished(),
            "the first cancel loop must outlive batch 1"
        );

        let c2 = Collector::new();
        let sink = c2.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch2 =
            tokio::spawn(async move { mgr.execute_batch(&s, sql(&["b"]), false, sink).await });
        // Virtual time: batch 2 is now waiting for the in-flight cancel (1 s) to land.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!cancel1.is_finished() && c2.all().is_empty());
        fx.mgr.cancel(&sid).await.unwrap();
        batch2.await.unwrap().unwrap();
        cancel1.await.unwrap().unwrap();
        assert_eq!(c2.all(), ["batch:true"]);
        // Nothing carries over: the next batch runs normally.
        let c3 = Collector::new();
        fx.mgr
            .execute_batch(&sid, sql(&["c"]), false, c3.sink())
            .await
            .unwrap();
        assert_eq!(c3.all(), ["started0", "finished0", "batch:false"]);
    }

    #[tokio::test]
    async fn test_connection_with_changed_host_requires_password() {
        let fx = fixture();
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "127.0.0.1".into();
        c.port = 1;
        let saved = fx
            .mgr
            .save_connection(c, Some("stored-pw".into()), None)
            .await
            .unwrap();
        let mut changed = saved.clone();
        changed.host = "127.0.0.2".into();
        // Reaching the driver would give a Connection error (nothing listens on port 1).
        let err = fx
            .mgr
            .test_connection(&changed, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "password required");
    }

    /// Secret store that counts reads. `gets` counts the reads a connect makes (the
    /// stored secret leaves the keyring); `previous_reads` counts the reads a save makes
    /// to be able to put the entries back when it fails (#751), which are never sent.
    struct CountingSecrets {
        inner: MemorySecretStore,
        gets: AtomicUsize,
        previous_reads: AtomicUsize,
    }

    impl SecretStore for CountingSecrets {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)
        }
        fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.inner.get(k)
        }
        fn read_previous(&self, k: &SecretKey) -> AppResult<crate::secrets::Stored> {
            self.previous_reads.fetch_add(1, Ordering::SeqCst);
            self.inner.read_previous(k)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.inner.delete(k)
        }
    }

    #[tokio::test]
    async fn test_connection_uses_keyring_only_for_unchanged_identity() {
        let secrets = Arc::new(CountingSecrets {
            inner: MemorySecretStore::new(),
            gets: AtomicUsize::new(0),
            previous_reads: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, secrets.clone());
        // Nothing listens on port 1: reaching the driver yields a Connection error, which
        // is enough to observe whether the keyring was read first.
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "127.0.0.1".into();
        c.port = 1;
        let saved = mgr
            .save_connection(c, Some("pw".into()), None)
            .await
            .unwrap();

        // Unchanged identity (only cosmetic fields differ): the keyring is read.
        let mut renamed = saved.clone();
        renamed.name = "renamed".into();
        renamed.color = "#000".into();
        let err = mgr
            .test_connection(&renamed, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Connection);
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);

        // Changed identity: Auth error, keyring untouched.
        let mut moved = saved.clone();
        moved.port = 2;
        let err = mgr
            .test_connection(&moved, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);

        // An explicit password is always accepted (and the keyring is not read).
        let err = mgr
            .test_connection(&saved, Some("typed".into()), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Connection);
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);
    }

    /// A keyring that is unavailable: every call fails.
    struct BrokenSecrets;

    impl SecretStore for BrokenSecrets {
        fn available(&self) -> bool {
            false
        }
        fn set(&self, _: &SecretKey, _: &str) -> AppResult<()> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
        fn get(&self, _: &SecretKey) -> AppResult<Option<String>> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
        fn delete(&self, _: &SecretKey) -> AppResult<()> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
    }

    /// A keyring that stops answering (#386): connect, save and delete return a Secret error
    /// after the time limit instead of hanging; the first one waits, the next are refused
    /// at once until the keyring answers.
    #[tokio::test]
    async fn keyring_commands_return_when_the_keyring_hangs() {
        use crate::secrets::BoundedSecretStore;
        use crate::secrets::testing::GatedSecretStore;
        let gate = Arc::new(GatedSecretStore::new());
        // The save below must succeed (long first limit); the calls after it must time out.
        let (long, short) = (Duration::from_secs(60), Duration::from_millis(50));
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, Arc::new(BoundedSecretStore::with_timeouts(gate.clone(), long, short)));
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "127.0.0.1".into();
        c.port = 1;
        let saved = mgr.save_connection(c, Some("tablemax".into()), None).await.unwrap();
        gate.close();
        let limit = Duration::from_secs(60);
        let err = tokio::time::timeout(limit, mgr.test_connection(&saved, None, None, None)).await.expect("connect returned").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(err.message.contains("timed out"), "{}", err.message);
        let err = tokio::time::timeout(limit, mgr.save_connection(saved.clone(), Some("typed".into()), None))
            .await
            .expect("save returned")
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        let err = tokio::time::timeout(limit, mgr.delete_connection(&saved.id)).await.expect("delete returned").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert_eq!(mgr.list_connections().await.unwrap().len(), 1, "the row is kept");
        gate.open();
    }

    /// A keyring entry marked as possibly holding a value typed for a failed save (#895,
    /// written by `store::save_connection`, see its tests): a connect, in a process that never
    /// saw that save, removes it first and refuses while it cannot.
    #[tokio::test]
    async fn a_connect_refuses_a_marked_keyring_entry() {
        use crate::secrets::testing::GatedSecretStore;
        let gate = Arc::new(GatedSecretStore::new());
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, gate.clone());
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "127.0.0.1".into();
        c.port = 1;
        let saved = mgr.save_connection(c, Some("tablemax".into()), None).await.unwrap();
        ConnectionStore::open(&dir.path().join("app.db"))
            .unwrap()
            .with_conn(|c| {
                c.execute("INSERT INTO keyring_typed_left(connection_id, kind) VALUES(?1, 'db_password')", [&saved.id])
                    .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))
            })
            .unwrap();
        gate.fail_deletes.store(true, std::sync::atomic::Ordering::SeqCst);
        let err = mgr.test_connection(&saved, None, None, None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(err.message.contains("save it again with the right password"), "{}", err.message);
    }

    #[tokio::test]
    async fn sqlite_works_without_a_keyring() {
        let fx = fixture();
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, Arc::new(BrokenSecrets));
        // Keyring mode (the form's old default) must not reach the keyring for SQLite.
        let mut c = sqlite_cfg(&fx);
        c.password_mode = PasswordMode::Keyring;
        assert!(
            !mgr.test_connection(&c, None, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        let saved = mgr.save_connection(c, None, None).await.unwrap();
        assert!(
            !mgr.test_connection(&saved, None, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        let ws = mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap();
        let sid = mgr.open_sql_session(&ws.workspace_id).await.unwrap();
        let c = Collector::new();
        mgr.execute_batch(&sid, sql(&["select count(*) from items"]), false, c.sink())
            .await
            .unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
        mgr.close_workspace(&ws.workspace_id).await.unwrap();
        mgr.delete_connection(&saved.id).await.unwrap();
        assert!(mgr.list_connections().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn sqlite_password_resolution_never_touches_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, Arc::new(BrokenSecrets));
        for mode in [PasswordMode::Keyring, PasswordMode::Ask, PasswordMode::None] {
            let mut c = cfg(DriverKind::Sqlite, mode);
            c.id = "saved".into();
            assert_eq!(mgr.resolve_password(&c, None).await.unwrap(), None);
            assert_eq!(
                mgr.resolve_password(&c, Some("x".into())).await.unwrap(),
                None
            );
        }
    }

    fn ssh(auth: SshAuth) -> SshSettings {
        SshSettings {
            host: "bastion".into(),
            port: None,
            user: None,
            auth,
            key_file: None,
            secret_mode: PasswordMode::Keyring,
        }
    }

    #[tokio::test]
    async fn sqlite_ignores_ssh_settings() {
        let fx = fixture();
        let mut c = sqlite_cfg(&fx);
        c.ssh = Some(ssh(SshAuth::Password));
        assert!(
            !fx.mgr
                .test_connection(&c, None, None, None)
                .await
                .unwrap()
                .is_empty()
        );
        let saved = fx.mgr.save_connection(c, None, None).await.unwrap();
        assert_eq!(saved.ssh, None);
    }

    #[tokio::test]
    async fn test_connection_reuses_ssh_secret_only_for_unchanged_identity() {
        let secrets = Arc::new(CountingSecrets {
            inner: MemorySecretStore::new(),
            gets: AtomicUsize::new(0),
            previous_reads: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, secrets.clone());
        // Nothing listens on 127.0.0.1:1: reaching the network yields a Connection error.
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Ask);
        c.host = "db.internal".into();
        let mut s = ssh(SshAuth::Password);
        s.host = "127.0.0.1".into();
        s.port = Some(1);
        s.user = Some("u".into());
        c.ssh = Some(s);
        let saved = mgr
            .save_connection(c, None, Some("ssh-pw".into()))
            .await
            .unwrap();

        // Unchanged identity: the stored SSH password is read, then the network is reached.
        let err = mgr
            .test_connection(&saved, Some("db".into()), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);

        // Another SSH server: the stored SSH password is never read nor sent.
        let mut moved = saved.clone();
        moved.ssh.as_mut().unwrap().host = "127.0.0.2".into();
        let err = mgr
            .test_connection(&moved, Some("db".into()), None, None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Auth, "ssh password required")
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);

        // A typed SSH password is always accepted.
        let err = mgr
            .test_connection(&moved, Some("db".into()), Some("typed".into()), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);
    }

    /// A delete that fails at the keyring keeps the connection AND its saved queries
    /// (the user retries); one that succeeds leaves no folder behind.
    #[tokio::test]
    async fn failed_delete_keeps_the_saved_queries() {
        let dir = tempfile::tempdir().unwrap();
        let queries = dir.path().join("queries");
        let mgr = manager(&dir, Arc::new(BrokenSecrets)).with_queries_dir(queries.clone());
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.id = "c1".into();
        mgr.store.upsert(&c).unwrap();
        mgr.saved_query_write("c1", "q", "select 1").await.unwrap();

        let err = mgr.delete_connection("c1").await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert_eq!(mgr.list_connections().await.unwrap().len(), 1);
        assert_eq!(mgr.saved_query_read("c1", "q").await.unwrap(), "select 1");
        let names: Vec<String> = std::fs::read_dir(&queries)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["c1"], "nothing parked is left behind");

        // The same delete with a working keyring removes the row and the folder.
        let mgr =
            manager(&dir, Arc::new(MemorySecretStore::new())).with_queries_dir(queries.clone());
        mgr.delete_connection("c1").await.unwrap();
        assert!(mgr.list_connections().await.unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&queries).unwrap().count(), 0);
    }

    /// #850: the keyring cleanup does not run at the start but after the first keyring use, so
    /// a locked Secret Service collection is never asked to unlock by a sweep of its own.
    #[tokio::test]
    async fn the_keyring_sweep_waits_for_the_first_keyring_use() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = Arc::new(MemorySecretStore::new());
        secrets.set(&SecretKey::new("orphan", SecretKind::DbPassword), "typed").unwrap();
        let mgr = manager(&dir, secrets.clone()).with_keyring_sweep();
        keyring_sweep::note_leftover(&mgr.store, "orphan", crate::updates::now_ms());
        // A save that writes nothing to the keyring does not start it.
        mgr.save_connection(cfg(DriverKind::Postgres, PasswordMode::Ask), None, None).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(secrets.get(&SecretKey::new("orphan", SecretKind::DbPassword)).unwrap().is_some());
        // One that does, does.
        mgr.save_connection(cfg(DriverKind::Postgres, PasswordMode::Keyring), Some("pw".into()), None).await.unwrap();
        let gone = async {
            while secrets.get(&SecretKey::new("orphan", SecretKind::DbPassword)).unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), gone).await.expect("the sweep ran after the keyring was used");
    }

    /// A store that cannot be written (here: not even read, so it is an empty stand-in) refuses
    /// the delete BEFORE the saved queries of the connection are moved aside: they were
    /// deleted for a connection the stand-in did not list (#593).
    #[tokio::test]
    async fn a_refused_delete_leaves_the_saved_queries_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let queries = dir.path().join("queries");
        std::fs::write(
            dir.path().join("app.db"),
            b"not a database at all, and long enough to be read as one",
        )
        .unwrap();
        let store = ConnectionStore::open_or_degraded(&dir.path().join("app.db")).unwrap();
        assert!(store.problem().is_some());
        let known_hosts = KnownHosts { system: None, app: dir.path().join("known_hosts") };
        let mgr = SessionManager::new(Arc::new(store), Arc::new(MemorySecretStore::new()), known_hosts)
            .with_ssh_config(SshConfigFile::default())
            .with_queries_dir(queries.clone());
        saved_queries::write(&queries, "c1", "q", "select 1").unwrap();
        saved_queries::write(&queries, "c1", "other", "select 2").unwrap();
        let tree = |q: &Path| -> Vec<(String, Vec<u8>)> {
            let mut v = Vec::new();
            for d in std::fs::read_dir(q).unwrap() {
                let d = d.unwrap();
                for f in std::fs::read_dir(d.path()).unwrap() {
                    let f = f.unwrap();
                    v.push((
                        format!("{}/{}", d.file_name().to_string_lossy(), f.file_name().to_string_lossy()),
                        std::fs::read(f.path()).unwrap(),
                    ));
                }
            }
            v.sort();
            v
        };
        let before = tree(&queries);
        assert_eq!(before.len(), 2);
        let err = mgr.delete_connection("c1").await.unwrap_err();
        assert_eq!(err.message, store::data_folder::NOT_SAVED_READ_ONLY);
        assert_eq!(tree(&queries), before, "the saved queries are as they were");
    }

    /// The app died during a delete (folder moved aside, row kept), a query was saved
    /// since, then a new delete fails: the old and the new queries are both kept.
    #[tokio::test]
    async fn failed_delete_after_a_crash_keeps_old_and_new_queries() {
        let dir = tempfile::tempdir().unwrap();
        let queries = dir.path().join("queries");
        let mgr = manager(&dir, Arc::new(BrokenSecrets)).with_queries_dir(queries.clone());
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.id = "c1".into();
        mgr.store.upsert(&c).unwrap();
        mgr.saved_query_write("c1", "old", "select 1")
            .await
            .unwrap();
        drop(saved_queries::park_connection_dir(&queries, "c1").unwrap());
        mgr.saved_query_write("c1", "new", "select 2")
            .await
            .unwrap();

        mgr.delete_connection("c1").await.unwrap_err();
        let names: Vec<String> = mgr
            .saved_queries_list("c1")
            .await
            .unwrap()
            .into_iter()
            .map(|q| q.name)
            .collect();
        assert_eq!(names, ["new", "old"]);
        assert_eq!(mgr.saved_query_read("c1", "old").await.unwrap(), "select 1");
        assert_eq!(std::fs::read_dir(&queries).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn test_connection_with_downgraded_tls_requires_password() {
        let secrets = Arc::new(CountingSecrets {
            inner: MemorySecretStore::new(),
            gets: AtomicUsize::new(0),
            previous_reads: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, secrets.clone());
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "db.example.com".into();
        c.ssl.mode = crate::driver::tls::SslMode::VerifyFull;
        let saved = mgr
            .save_connection(c, Some("pw".into()), None)
            .await
            .unwrap();
        let mut weaker = saved.clone();
        weaker.ssl.mode = crate::driver::tls::SslMode::Prefer;
        let err = mgr
            .test_connection(&weaker, None, None, None)
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Auth, "password required")
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 0, "keyring never read");
    }

    /// #597: the stored password follows a stronger TLS mode, never a weaker one; an
    /// unsaved Keyring config with nothing typed needs the password, as a Connect would (a
    /// Test never runs with no password in its place).
    #[tokio::test]
    async fn password_resolution_follows_tls_by_rule() {
        use crate::driver::tls::SslMode;
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, Arc::new(MemorySecretStore::new()));
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "db.example.com".into();
        c.ssl.mode = SslMode::Require;
        let saved = mgr.save_connection(c, Some("pw".into()), None).await.unwrap();
        let with = |mode| ConnectionConfig {
            ssl: crate::driver::tls::SslConfig { mode, ..saved.ssl.clone() },
            ..saved.clone()
        };
        let required = |r: AppResult<Option<String>>| {
            let e = r.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Auth, "password required"));
        };
        for (mode, stored) in [
            (SslMode::Require, true),
            (SslMode::VerifyCa, true),
            (SslMode::VerifyFull, true),
            (SslMode::Prefer, false),
            (SslMode::Disable, false),
        ] {
            let r = mgr.resolve_password(&with(mode), None).await;
            if stored {
                assert_eq!(r.unwrap().as_deref(), Some("pw"), "{mode:?}");
            } else {
                required(r);
            }
        }
        let mut unsaved = saved.clone();
        unsaved.id.clear();
        required(mgr.resolve_password(&unsaved, None).await);
        assert_eq!(
            mgr.resolve_password(&unsaved, Some(String::new())).await.unwrap(),
            Some(String::new()),
            "an empty password answered in the prompt is used as given"
        );
        let err = mgr
            .test_connection(&unsaved, None, None, None)
            .await
            .unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Auth, "password required"));
    }

    fn counting_secrets() -> Arc<CountingSecrets> {
        Arc::new(CountingSecrets {
            inner: MemorySecretStore::new(),
            gets: AtomicUsize::new(0),
            previous_reads: AtomicUsize::new(0),
        })
    }

    /// A reconnect checks the saved connection's identity before it waits for the
    /// workspace's reconnect lock (and, through SSH, a tunnel reopen of up to 45 s). The
    /// connection edited to another server meanwhile must not have its new password read
    /// and sent to the server the workspace is on: the check runs again right before the
    /// keyring read.
    #[tokio::test(start_paused = true)]
    async fn reconnect_rechecks_the_identity_right_before_reading_the_keyring() {
        let secrets = counting_secrets();
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(manager(&dir, secrets.clone()));
        // Nothing listens on port 1: reaching the driver gives a Connection error.
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Keyring);
        c.host = "127.0.0.1".into();
        c.port = 1;
        let saved = mgr
            .save_connection(c, Some("old-pw".into()), None)
            .await
            .unwrap();
        insert_stub_workspace(&mgr, "w", Arc::new(CatalogSession(Arc::default())));
        let slot = {
            let mut st = mgr.state();
            let ws = st.workspaces.get_mut("w").unwrap();
            ws.config = saved.clone();
            ws.browse_lost = true;
            ws.tunnel.clone()
        };
        let reconnect_lock = slot.lock().await;
        let (m, id) = (mgr.clone(), "w");
        let reconnect = tokio::spawn(async move { m.browse_any(id).await.map(|_| ()) });
        // Virtual time: the reconnect has passed its first check and waits for the lock.
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(!reconnect.is_finished());
        let mut moved = saved.clone();
        moved.host = "127.0.0.2".into();
        mgr.save_connection(moved, Some("new-pw".into()), None)
            .await
            .unwrap();
        drop(reconnect_lock);
        let err = reconnect.await.unwrap().unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Auth, "password required")
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 0, "keyring never read");
        // The second save read the entries it was about to change, to put them back if it
        // failed: one per secret kind it writes or removes. Only the password is set; the
        // row had no tunnel, so no SSH secret is removed (#778). The first save, of a new id,
        // read none. Never sent anywhere.
        assert_eq!(secrets.previous_reads.load(Ordering::SeqCst), 1, "one save-side read per kind");
    }

    /// Same for the SSH secret: once the saved connection points at another SSH server,
    /// the secret stored for it is treated as not stored (never read).
    #[tokio::test]
    async fn ssh_secret_is_read_only_while_the_identity_is_unchanged() {
        let secrets = counting_secrets();
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, secrets.clone());
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Ask);
        c.ssh = Some(ssh(SshAuth::Password));
        let opened = mgr
            .save_connection(c, None, Some("ssh-pw".into()))
            .await
            .unwrap();
        let tunnel = opened.ssh.clone().unwrap();
        assert_eq!(
            mgr.resolve_ssh_secret(&opened, &tunnel, None)
                .await
                .unwrap()
                .as_deref(),
            Some("ssh-pw")
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1);

        let mut moved = opened.clone();
        moved.ssh.as_mut().unwrap().host = "other-bastion".into();
        mgr.save_connection(moved, None, Some("other-pw".into()))
            .await
            .unwrap();
        // The save of the moved connection read its previous entries (SSH password set,
        // passphrase removed; the row kept no DB password, #778), on the save-side counter only.
        assert_eq!(secrets.previous_reads.load(Ordering::SeqCst), 2, "one save-side read per kind");
        assert_eq!(
            mgr.resolve_ssh_secret(&opened, &tunnel, None)
                .await
                .unwrap(),
            None
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1, "keyring not read");
        // A deleted connection owns no secret either.
        mgr.delete_connection(&opened.id).await.unwrap();
        assert_eq!(
            mgr.resolve_ssh_secret(&opened, &tunnel, None)
                .await
                .unwrap(),
            None
        );
        assert_eq!(secrets.gets.load(Ordering::SeqCst), 1, "keyring not read");
    }

    /// A keyring whose next `set` once armed pauses right after writing, until released:
    /// a save stopped between its keyring write and its row write.
    struct PausingSecrets {
        inner: MemorySecretStore,
        armed: AtomicBool,
        written: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl SecretStore for PausingSecrets {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)?;
            if self.armed.swap(false, Ordering::SeqCst) {
                if let Some(written) = self.written.lock().unwrap().take() {
                    let _ = written.send(());
                }
                if let Some(release) = self.release.lock().unwrap().take() {
                    let _ = release.recv();
                }
            }
            Ok(())
        }
        fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
            self.inner.get(k)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.inner.delete(k)
        }
    }

    /// Saves `opened` (with `password` / `ssh_secret`), then starts saving `edit` with the
    /// new secrets and returns once that save wrote the keyring, paused before its row:
    /// the manager, the paused save and the sender that lets it go on.
    async fn paused_save(
        dir: &tempfile::TempDir,
        opened: ConnectionConfig,
        secrets: (Option<&str>, Option<&str>),
        edit: impl FnOnce(&mut ConnectionConfig),
        new_secrets: (Option<&str>, Option<&str>),
    ) -> (
        Arc<SessionManager>,
        ConnectionConfig,
        tokio::task::JoinHandle<AppResult<ConnectionConfig>>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (written_tx, written_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let store = Arc::new(PausingSecrets {
            inner: MemorySecretStore::new(),
            armed: AtomicBool::new(false),
            written: Mutex::new(Some(written_tx)),
            release: Mutex::new(Some(release_rx)),
        });
        let mgr = Arc::new(manager(dir, store.clone()));
        let own = |s: Option<&str>| s.map(String::from);
        let opened = mgr
            .save_connection(opened, own(secrets.0), own(secrets.1))
            .await
            .unwrap();
        let mut moved = opened.clone();
        edit(&mut moved);
        store.armed.store(true, Ordering::SeqCst);
        let (m, pw, ssh) = (mgr.clone(), own(new_secrets.0), own(new_secrets.1));
        let save = tokio::spawn(async move { m.save_connection(moved, pw, ssh).await });
        tokio::task::spawn_blocking(move || written_rx.recv().unwrap())
            .await
            .unwrap();
        (mgr, opened, save, release_tx)
    }

    /// A save writes the new secret before the row: a keyring read in between would see
    /// the old identity and get the new server's password. It waits for the save instead,
    /// then sees the new identity and reads nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn keyring_read_waits_for_a_save_between_its_secret_and_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let (mgr, opened, save, release) = paused_save(
            &dir,
            cfg(DriverKind::Postgres, PasswordMode::Keyring),
            (Some("old-pw"), None),
            |c| c.host = "other-server".into(),
            (Some("new-pw"), None),
        )
        .await;
        let (m, o) = (mgr.clone(), opened.clone());
        let mut read = tokio::spawn(async move { m.resolve_password(&o, None).await });
        if let Ok(early) = tokio::time::timeout(Duration::from_millis(300), &mut read).await {
            panic!("read during the save: {early:?}");
        }
        release.send(()).unwrap();
        save.await.unwrap().unwrap();
        let err = read.await.unwrap().unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Auth, "password required")
        );
    }

    /// Same for the SSH secret: the old identity gets none, never the new one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ssh_secret_read_waits_for_a_save_between_its_secret_and_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Ask);
        c.ssh = Some(ssh(SshAuth::Password));
        let (mgr, opened, save, release) = paused_save(
            &dir,
            c,
            (None, Some("old-ssh-pw")),
            |c| c.ssh.as_mut().unwrap().host = "other-bastion".into(),
            (None, Some("new-ssh-pw")),
        )
        .await;
        let (m, o) = (mgr.clone(), opened.clone());
        let mut read = tokio::spawn(async move {
            let tunnel = o.ssh.clone().unwrap();
            m.resolve_ssh_secret(&o, &tunnel, None).await
        });
        if let Ok(early) = tokio::time::timeout(Duration::from_millis(300), &mut read).await {
            panic!("read during the save: {early:?}");
        }
        release.send(()).unwrap();
        save.await.unwrap().unwrap();
        assert_eq!(read.await.unwrap().unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_ssh_open_times_out() {
        let start = Instant::now();
        let err = with_ssh_timeout(std::future::pending::<AppResult<()>>())
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Connection, "ssh connection timed out")
        );
        assert_eq!(start.elapsed(), SSH_OPEN_TIMEOUT);
        assert_eq!(SSH_OPEN_TIMEOUT, Duration::from_secs(45));
        // The tunnel's own deadline (connect, key exchange, authentication) comes first,
        // with its more precise error, even after the search for an agent (#549).
        assert!(
            crate::ssh::agent::SEARCH_TIMEOUT
                + tunnel::HANDSHAKE_TIMEOUT
                + Duration::from_secs(5)
                <= SSH_OPEN_TIMEOUT
        );
        // A result within the bound passes through untouched.
        let ok = with_ssh_timeout(async { Ok::<_, AppError>(7) }).await;
        assert_eq!(ok.unwrap(), 7);
    }

    fn sqlserver_cfg() -> ConnectionConfig {
        let mut c = cfg(DriverKind::SqlServer, PasswordMode::Ask);
        c.host = "db.example.com".into();
        c.port = 1433;
        c
    }

    #[test]
    fn check_sqlserver_config_refuses() {
        let ok = sqlserver_cfg();
        check_sqlserver_config_with(&ok, true).unwrap();
        // The flag first: nothing else is looked at while it is off.
        let err = check_sqlserver_config_with(&ok, false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("TABLEMAX_EXPERIMENTAL=sqlserver"),
            "{}",
            err.message
        );

        // Each refusal is Invalid and says what to change.
        let refused = |change: &dyn Fn(&mut ConnectionConfig), says: &str| {
            let mut c = sqlserver_cfg();
            change(&mut c);
            let err = check_sqlserver_config_with(&c, true).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{says}");
            assert!(err.message.contains(says), "{}", err.message);
        };
        refused(
            &|c| c.ssl.mode = SslMode::VerifyCa,
            "disable, prefer, require and verify-full only",
        );
        refused(
            &|c| c.ssl.cert_file = Some("/certs/client.pem".into()),
            "remove them from the TLS settings",
        );
        refused(
            &|c| c.ssl.key_file = Some("/certs/client.key".into()),
            "remove them from the TLS settings",
        );
        for ca in ["/certs/ca.p12", "/certs/ca.pfx", "/certs/ca", "/certs/ca.pem.bak", ""] {
            refused(
                &|c| c.ssl.ca_file = Some(ca.into()),
                "in a .pem, .crt or .der file",
            );
        }
        for host in ["srv\\SQLEXPRESS", "10.0.0.5\\INST", "\\\\srv\\pipe\\sql"] {
            refused(
                &|c| c.host = host.into(),
                "give the instance's port instead",
            );
        }
        refused(&|c| c.port = 0, "give the server's port (1433 by default)");

        // What the driver offers passes.
        let accepted = |change: &dyn Fn(&mut ConnectionConfig)| {
            let mut c = sqlserver_cfg();
            change(&mut c);
            check_sqlserver_config_with(&c, true).unwrap();
        };
        for mode in [
            SslMode::Disable,
            SslMode::Prefer,
            SslMode::Require,
            SslMode::VerifyFull,
        ] {
            accepted(&|c| c.ssl.mode = mode);
        }
        for ca in ["/certs/ca.pem", "/certs/ca.crt", "/certs/ca.der", "ca.PEM", "my.ca.Crt"] {
            accepted(&|c| {
                c.ssl.mode = SslMode::VerifyFull;
                c.ssl.ca_file = Some(ca.into());
            });
        }
        // Other drivers are not concerned, flag or not, whatever their settings.
        let mut pg = cfg(DriverKind::Postgres, PasswordMode::Ask);
        pg.host = "srv\\x".into();
        pg.port = 0;
        pg.ssl.mode = SslMode::VerifyCa;
        pg.ssl.cert_file = Some("/certs/client.p12".into());
        check_sqlserver_config_with(&pg, false).unwrap();
        check_sqlserver_config_with(&mongo_cfg(SslMode::Require), false).unwrap();
    }

    /// A manager under `flags` (not the environment's) whose keyring counts its reads.
    fn flagged(
        flags: flags::AppFlags,
    ) -> (tempfile::TempDir, Arc<CountingSecrets>, SessionManager) {
        let secrets = Arc::new(CountingSecrets {
            inner: MemorySecretStore::new(),
            gets: AtomicUsize::new(0),
            previous_reads: AtomicUsize::new(0),
        });
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, secrets.clone()).with_flags(flags);
        (dir, secrets, mgr)
    }

    /// Every experimental flag off but the ones `on` switches on.
    fn flags_with(on: impl FnOnce(&mut flags::AppFlags)) -> flags::AppFlags {
        let mut f = flags::AppFlags::default();
        on(&mut f);
        f
    }

    /// A SQL Server connection already in `app.db` (as saved while the flag was on), its
    /// password in the keyring, through an SSH server nobody answers at when `over_ssh`.
    fn stored_sqlserver(
        mgr: &SessionManager,
        secrets: &CountingSecrets,
        id: &str,
        over_ssh: bool,
    ) -> ConnectionConfig {
        let mut c = sqlserver_cfg();
        c.id = id.into();
        c.password_mode = PasswordMode::Keyring;
        if over_ssh {
            c.ssh = Some(unreachable_ssh());
        }
        mgr.store.upsert(&c).unwrap();
        secrets
            .inner
            .set(&SecretKey::new(id, SecretKind::DbPassword), "stored-pw")
            .unwrap();
        c
    }

    /// With the flag off, a SQL Server connection is not saved, not tested and not
    /// opened; its keyring entry is not read and nothing reaches an SSH server for it
    /// (nothing listens on port 1: trying would be a Connection error, not Invalid).
    #[tokio::test]
    async fn sqlserver_is_refused_without_the_flag() {
        let (_dir, secrets, mgr) = flagged(flags::AppFlags::default());
        let experimental = |err: AppError| {
            assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
            assert!(
                err.message.contains("SQL Server support is experimental"),
                "{}",
                err.message
            );
        };
        let saved = mgr
            .save_connection(sqlserver_cfg(), Some("pw".into()), None)
            .await;
        experimental(saved.unwrap_err());
        assert!(mgr.list_connections().await.unwrap().is_empty());

        let tested = mgr
            .test_connection(&sqlserver_cfg(), Some("pw".into()), None, None)
            .await;
        experimental(tested.unwrap_err());
        let mut over_ssh = sqlserver_cfg();
        over_ssh.ssh = Some(unreachable_ssh());
        let tested = mgr
            .test_connection(&over_ssh, Some("pw".into()), Some("ssh-pw".into()), None)
            .await;
        experimental(tested.unwrap_err());

        // One already in `app.db` is neither opened nor tested, with or without SSH.
        let reads = secrets.gets.load(Ordering::SeqCst);
        for (id, ssh) in [("direct", false), ("tunnelled", true)] {
            let stored = stored_sqlserver(&mgr, &secrets, id, ssh);
            let opened = mgr
                .open_workspace(id, None, Some("ssh-pw".into()), None)
                .await;
            experimental(opened.unwrap_err());
            let tested = mgr
                .test_connection(&stored, None, Some("ssh-pw".into()), None)
                .await;
            experimental(tested.unwrap_err());
        }
        assert_eq!(
            secrets.gets.load(Ordering::SeqCst),
            reads,
            "keyring never read"
        );
        // The other flags do not open SQL Server.
        let (_dir, _secrets, mgr) = flagged(flags_with(|f| {
            f.clickhouse = true;
            f.redis = true;
        }));
        let saved = mgr.save_connection(sqlserver_cfg(), None, None).await;
        experimental(saved.unwrap_err());
    }

    /// A server that accepts the connection and never answers: an open to it waits until
    /// cancelled. Returns its port and the receiver of the accepted socket.
    async fn silent_server() -> (u16, tokio::sync::oneshot::Receiver<tokio::net::TcpStream>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            if let Ok((socket, _)) = listener.accept().await {
                let _ = tx.send(socket);
            }
        });
        (port, rx)
    }

    /// Cancel of a Connect (#608): `cfg` is saved, opened against a server that never answers,
    /// then cancelled once the server got the connection. The open ends with `Cancelled`, the
    /// server sees its connection closed, nothing is left in the state, and the connection is
    /// free again. A cancel from another window touches nothing.
    async fn cancelled_open_leaves_nothing(
        c: ConnectionConfig,
        rx: tokio::sync::oneshot::Receiver<tokio::net::TcpStream>,
        ssh_secret: Option<String>,
    ) {
        use tokio::io::AsyncReadExt;
        const WAIT: Duration = Duration::from_secs(10);
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(manager(&dir, Arc::new(MemorySecretStore::new())));
        let saved = mgr.save_connection(c, None, None).await.unwrap();
        let open = tokio::spawn({
            let (mgr, id) = (mgr.clone(), saved.id.clone());
            async move { mgr.open_workspace(&id, None, ssh_secret, None).await }
        });
        let mut socket = tokio::time::timeout(WAIT, rx).await.unwrap().unwrap();
        mgr.cancel_open("another-window", &saved.id);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!open.is_finished(), "another window's cancel stops nothing");
        mgr.cancel_open(crate::windows::MAIN, &saved.id);
        let err = tokio::time::timeout(WAIT, open)
            .await
            .expect("the cancel ends the open at once")
            .unwrap()
            .unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Cancelled, OPEN_CANCELLED));
        let mut buf = [0u8; 256];
        let closed = tokio::time::timeout(WAIT, async {
            loop {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "the cancelled attempt's connection is closed");
        {
            let st = mgr.state();
            assert!(st.workspaces.is_empty() && st.opening.is_empty());
        }
        // Not held any more: a new open is not refused as another window's.
        let other = mgr.open_workspace_for("other", &saved.id, None, None, None);
        let err = tokio::time::timeout(Duration::from_millis(300), other).await;
        if let Ok(Err(e)) = err {
            assert_ne!(e.kind, ErrorKind::OpenInOtherWindow);
        }
    }

    #[tokio::test]
    async fn cancel_open_stops_the_driver_connect() {
        let (port, rx) = silent_server().await;
        let mut c = cfg(DriverKind::Postgres, PasswordMode::None);
        c.host = "127.0.0.1".into();
        c.port = port;
        cancelled_open_leaves_nothing(c, rx, None).await;
    }

    #[tokio::test]
    async fn cancel_open_stops_the_ssh_tunnel() {
        let (port, rx) = silent_server().await;
        let mut c = cfg(DriverKind::Postgres, PasswordMode::None);
        c.host = "db.internal".into();
        let mut s = ssh(SshAuth::Password);
        s.host = "127.0.0.1".into();
        s.port = Some(port);
        s.user = Some("u".into());
        s.secret_mode = PasswordMode::Ask;
        c.ssh = Some(s);
        cancelled_open_leaves_nothing(c, rx, Some("tunnel-pass".into())).await;
    }

    /// Every error of the SSH side carries the SSH marker, whatever its text; a database's
    /// own refusal never does (#608).
    #[tokio::test]
    async fn ssh_errors_are_marked_and_database_ones_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir, Arc::new(MemorySecretStore::new()));
        let mut c = cfg(DriverKind::Postgres, PasswordMode::Ask);
        c.host = "db.internal".into();
        let mut s = ssh(SshAuth::Password);
        s.host = "127.0.0.1".into();
        s.port = Some(1);
        s.user = Some("u".into());
        s.secret_mode = PasswordMode::Ask;
        c.ssh = Some(s);
        // Nothing listens on port 1: the tunnel's Connection error.
        let e = mgr
            .test_connection(&c, Some("db".into()), Some("tunnel-pass".into()), None)
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
        assert!(e.ssh, "{}", e.message);
        // No SSH password given.
        let e = mgr
            .test_connection(&c, Some("db".into()), None, None)
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str(), e.ssh), (ErrorKind::Auth, "ssh password required", true));
        // No database password given: the database's side.
        let e = mgr
            .test_connection(&c, None, Some("tunnel-pass".into()), None)
            .await
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str(), e.ssh), (ErrorKind::Auth, "password required", false));
        // Every way `SshSettings` says a secret is missing.
        for auth in [SshAuth::Password, SshAuth::Key, SshAuth::Agent] {
            assert!(ssh(auth).secret_required().ssh, "{auth:?}");
        }
    }

    /// With the flag on, a SQL Server connection is saved and listed, and testing or
    /// opening it reaches the driver: nothing listens on port 1 of 127.0.0.1, a
    /// Connection error (no longer the provisional "not built yet").
    #[tokio::test]
    async fn sqlserver_with_the_flag_is_saved_and_reaches_the_driver() {
        let (_dir, _secrets, mgr) = flagged(flags_with(|f| f.sqlserver = true));
        let mut local = sqlserver_cfg();
        local.host = "127.0.0.1".into();
        local.port = 1;
        let saved = mgr
            .save_connection(local.clone(), Some("pw".into()), None)
            .await
            .unwrap();
        let listed = mgr.list_connections().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, saved.id);
        assert_eq!(listed[0].kind, DriverKind::SqlServer);
        // What the driver does not take is refused at save, flag or not.
        let mut named = sqlserver_cfg();
        named.host = "srv\\SQLEXPRESS".into();
        let err = mgr.save_connection(named, None, None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("named instances"), "{}", err.message);
        assert_eq!(mgr.list_connections().await.unwrap().len(), 1);

        let dialed = |err: AppError| {
            assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        };
        let tested = mgr
            .test_connection(&local, Some("pw".into()), None, None)
            .await;
        dialed(tested.unwrap_err());
        let opened = mgr
            .open_workspace(&saved.id, Some("pw".into()), None, None)
            .await;
        dialed(opened.unwrap_err());
    }

    fn clickhouse_cfg(mode: SslMode) -> ConnectionConfig {
        let mut c = cfg(DriverKind::ClickHouse, PasswordMode::Ask);
        c.port = 8123;
        c.ssl = SslConfig {
            mode,
            ..Default::default()
        };
        c
    }

    #[test]
    fn check_clickhouse_config_refuses_flag_off_and_prefer() {
        // Flag off: refused whatever the TLS mode.
        for mode in [SslMode::Disable, SslMode::Prefer, SslMode::VerifyCa] {
            let err = check_clickhouse_config_with(&clickhouse_cfg(mode), false).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{mode:?}");
            assert_eq!(
                err.message,
                "ClickHouse support is experimental and switched off; \
                 set TABLEMAX_EXPERIMENTAL=clickhouse to use it"
            );
        }
        // Flag on: no `prefer` (HTTP and HTTPS are two ports).
        let err = check_clickhouse_config_with(&clickhouse_cfg(SslMode::Prefer), true).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(
            err.message,
            "ClickHouse connections support the TLS modes disable, require, verify-ca and verify-full"
        );
        for mode in [
            SslMode::Disable,
            SslMode::Require,
            SslMode::VerifyCa,
            SslMode::VerifyFull,
        ] {
            check_clickhouse_config_with(&clickhouse_cfg(mode), true).unwrap();
        }
        // Other drivers are not concerned, flag or not.
        check_clickhouse_config_with(&cfg(DriverKind::Postgres, PasswordMode::Ask), false).unwrap();
        check_clickhouse_config_with(&mongo_cfg(SslMode::Prefer), false).unwrap();
        check_clickhouse_config_with(&sqlserver_cfg(), false).unwrap();
    }

    /// A ClickHouse connection already in `app.db` (as saved while the flag was on), its
    /// password in the keyring, through an SSH server nobody answers at when `over_ssh`.
    fn stored_clickhouse(
        mgr: &SessionManager,
        secrets: &CountingSecrets,
        id: &str,
        over_ssh: bool,
    ) -> ConnectionConfig {
        let mut c = clickhouse_cfg(SslMode::Disable);
        c.id = id.into();
        c.password_mode = PasswordMode::Keyring;
        if over_ssh {
            c.ssh = Some(unreachable_ssh());
        }
        mgr.store.upsert(&c).unwrap();
        secrets
            .inner
            .set(&SecretKey::new(id, SecretKind::DbPassword), "stored-pw")
            .unwrap();
        c
    }

    /// With the flag off, a ClickHouse connection is not saved, not tested and not
    /// opened; its keyring entry is not read and nothing reaches an SSH server for it
    /// (nothing listens on port 1: trying would be a Connection error, not Invalid). The
    /// flags are the manager's, not the environment's: CI runs with `clickhouse` on.
    #[tokio::test]
    async fn clickhouse_is_refused_without_the_flag() {
        let (_dir, secrets, mgr) = flagged(flags::AppFlags::default());
        let experimental = |err: AppError| {
            assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
            assert_eq!(
                err.message,
                "ClickHouse support is experimental and switched off; \
                 set TABLEMAX_EXPERIMENTAL=clickhouse to use it"
            );
        };
        let ch = || clickhouse_cfg(SslMode::Disable);
        let saved = mgr.save_connection(ch(), Some("pw".into()), None).await;
        experimental(saved.unwrap_err());
        assert!(mgr.list_connections().await.unwrap().is_empty());

        let tested = mgr
            .test_connection(&ch(), Some("pw".into()), None, None)
            .await;
        experimental(tested.unwrap_err());
        let mut over_ssh = ch();
        over_ssh.ssh = Some(unreachable_ssh());
        let tested = mgr
            .test_connection(&over_ssh, Some("pw".into()), Some("ssh-pw".into()), None)
            .await;
        experimental(tested.unwrap_err());

        // One already in `app.db` is neither opened nor tested, with or without SSH.
        let reads = secrets.gets.load(Ordering::SeqCst);
        for (id, ssh) in [("direct", false), ("tunnelled", true)] {
            let stored = stored_clickhouse(&mgr, &secrets, id, ssh);
            let opened = mgr
                .open_workspace(id, None, Some("ssh-pw".into()), None)
                .await;
            experimental(opened.unwrap_err());
            let tested = mgr
                .test_connection(&stored, None, Some("ssh-pw".into()), None)
                .await;
            experimental(tested.unwrap_err());
        }
        assert_eq!(
            secrets.gets.load(Ordering::SeqCst),
            reads,
            "keyring never read"
        );
        // The other flags do not open ClickHouse.
        let (_dir, _secrets, mgr) = flagged(flags_with(|f| {
            f.sqlserver = true;
            f.redis = true;
        }));
        let saved = mgr.save_connection(ch(), None, None).await;
        experimental(saved.unwrap_err());
    }

    /// With the flag on, a ClickHouse connection is saved and listed (not with `prefer`),
    /// and testing or opening it reaches the driver: nothing listens on port 1, so that is
    /// a Connection error (no longer the provisional "not complete yet" refusal). The
    /// stored password is read from the keyring to connect, like any other engine's.
    #[tokio::test]
    async fn clickhouse_with_the_flag_is_saved_and_dialed() {
        let (_dir, secrets, mgr) = flagged(flags_with(|f| f.clickhouse = true));
        let ch = || {
            let mut c = clickhouse_cfg(SslMode::Disable);
            c.host = "127.0.0.1".into();
            c.port = 1;
            c.password_mode = PasswordMode::Keyring;
            c
        };
        let saved = mgr
            .save_connection(ch(), Some("pw".into()), None)
            .await
            .unwrap();
        let listed = mgr.list_connections().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, saved.id);
        assert_eq!(listed[0].kind, DriverKind::ClickHouse);
        // What the driver does not take is refused at save, flag or not.
        let prefer = clickhouse_cfg(SslMode::Prefer);
        let err = mgr.save_connection(prefer, None, None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("TLS modes"), "{}", err.message);
        assert_eq!(mgr.list_connections().await.unwrap().len(), 1);

        let dialed = |err: AppError| {
            assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        };
        let tested = mgr
            .test_connection(&ch(), Some("pw".into()), None, None)
            .await;
        dialed(tested.unwrap_err());
        let reads = secrets.gets.load(Ordering::SeqCst);
        let opened = mgr.open_workspace(&saved.id, None, None, None).await;
        dialed(opened.unwrap_err());
        assert!(
            secrets.gets.load(Ordering::SeqCst) > reads,
            "the stored password is read to connect"
        );
    }

    #[test]
    fn current_database_is_asked_where_a_login_lands_on_one() {
        assert_eq!(
            current_database_sql(DriverKind::Postgres),
            Some("SELECT current_database()::text")
        );
        assert_eq!(
            current_database_sql(DriverKind::SqlServer),
            Some("SELECT DB_NAME()")
        );
        for kind in [
            DriverKind::MySql,
            DriverKind::MariaDb,
            DriverKind::Sqlite,
            DriverKind::MongoDb,
            DriverKind::Redis,
        ] {
            assert_eq!(current_database_sql(kind), None, "{kind:?}");
        }
    }

    /// What the safe mode guard of `execute_batch` is given for SQL Server: the dialect of
    /// the driver kind, under which T-SQL that writes, locks, runs code or does not read
    /// to its end is never a read. Only `safety::` runs here: `execute_batch` itself is
    /// exercised on a SQL Server session once the driver opens one (Task 8 and later).
    /// (The reader and its corpus are in `safety/tsql.rs`; what it is not certain to be
    /// a read is a write: `safety.rs`, `sql_server_is_a_write_unless_read_for_certain`.)
    #[test]
    fn sqlserver_dialect_classifies_t_sql_writes_as_writes() {
        let dialect = DriverKind::SqlServer.dialect().expect("a SQL dialect");
        assert_eq!(dialect, Dialect::SqlServer);
        let statements = [
            "UPDATE t SET a = 1 WHERE id = 2",
            "DELETE FROM [t]",
            "DROP TABLE t",
            "select 1 drop table t",
            "DECLARE @x int",
            "EXEC sp_who",
            "SELECT * INTO #t FROM t",
            "SELECT * FROM t WITH (UPDLOCK)",
            "USE other",
            "GO",
            "select [x",
            "select N'x",
        ];
        let classes: Vec<_> = statements
            .iter()
            .map(|sql| safety::classify(dialect, sql))
            .collect();
        for (sql, class) in statements.iter().zip(&classes) {
            assert_eq!(*class, safety::StatementClass::Write, "{sql}");
        }
        let every: Vec<usize> = (0..statements.len()).collect();
        for mode in [SafeMode::ConfirmWrites, SafeMode::ConfirmAll] {
            assert_eq!(safety::needs_confirmation(mode, &classes), every, "{mode:?}");
        }
    }

    fn mongo_cfg(mode: SslMode) -> ConnectionConfig {
        let mut c = cfg(DriverKind::MongoDb, PasswordMode::Ask);
        c.port = 27017;
        c.ssl = SslConfig {
            mode,
            ..Default::default()
        };
        c.mongo = Some(MongoSettings {
            srv: false,
            extra_hosts: vec![],
            auth_source: None,
            auth_mechanism: MongoAuth::Default,
            replica_set: None,
            options: vec![],
        });
        c
    }

    #[test]
    fn mongo_config_checks() {
        for mode in [SslMode::Disable, SslMode::Require, SslMode::VerifyFull] {
            check_mongo_config(&mongo_cfg(mode)).unwrap();
        }
        for mode in [SslMode::Prefer, SslMode::VerifyCa] {
            let err = check_mongo_config(&mongo_cfg(mode)).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{mode:?}");
            assert!(err.message.contains("TLS modes"), "{}", err.message);
        }
        let mut no_settings = mongo_cfg(SslMode::Disable);
        no_settings.mongo = None;
        let err = check_mongo_config(&no_settings).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("MongoDB settings"), "{}", err.message);
        // Other drivers are not concerned.
        check_mongo_config(&cfg(DriverKind::Postgres, PasswordMode::Ask)).unwrap();
    }

    fn redis_cfg() -> ConnectionConfig {
        let mut c = cfg(DriverKind::Redis, PasswordMode::None);
        c.port = 6379;
        c.database = Some("3".into());
        c.ssl = SslConfig {
            mode: SslMode::Disable,
            ..Default::default()
        };
        c.redis = Some(RedisSettings::default());
        c
    }

    /// A Redis connection refused before anything is dialed, with the experimental flag
    /// on or off (`TLS` mode `Prefer`, which Redis does not offer).
    fn refused_redis_cfg() -> ConnectionConfig {
        let mut c = redis_cfg();
        c.ssl.mode = SslMode::Prefer;
        c
    }

    #[test]
    fn redis_config_checks() {
        let ok = redis_cfg();
        check_redis_config_with(&ok, true).unwrap();
        let err = check_redis_config_with(&ok, false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("experimental"), "{}", err.message);

        let with = |f: &dyn Fn(&mut ConnectionConfig)| {
            let mut c = redis_cfg();
            f(&mut c);
            check_redis_config_with(&c, true)
        };
        for mode in [
            SslMode::Disable,
            SslMode::Require,
            SslMode::VerifyCa,
            SslMode::VerifyFull,
        ] {
            with(&|c| c.ssl.mode = mode).unwrap();
        }
        let err = with(&|c| c.ssl.mode = SslMode::Prefer).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("TLS modes"), "{}", err.message);

        for db in [None, Some(""), Some("0"), Some("15"), Some("4294967295")] {
            with(&|c| c.database = db.map(Into::into)).unwrap();
        }
        for db in ["x", "-1", "+1", " 1", "1.5", "4294967296", "db3"] {
            let err = with(&|c| c.database = Some(db.into())).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{db:?}");
            assert!(err.message.contains("database"), "{}", err.message);
        }

        let separator = |sep: &str| {
            Some(RedisSettings {
                separator: sep.into(),
            })
        };
        for sep in ["", ":", "::", "/", "12345678", "éééééééé"] {
            with(&|c| c.redis = separator(sep)).unwrap();
        }
        for sep in ["\\", "a\\b", "123456789"] {
            let err = with(&|c| c.redis = separator(sep)).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{sep:?}");
            assert!(err.message.contains("separator"), "{}", err.message);
        }
        // Without settings: the defaults (":").
        with(&|c| c.redis = None).unwrap();
        // Other drivers are not concerned, flag or not.
        check_redis_config_with(&cfg(DriverKind::Postgres, PasswordMode::Ask), false).unwrap();
        check_redis_config_with(&mongo_cfg(SslMode::Prefer), false).unwrap();
    }

    /// With the flag off, a Redis connection is neither saved nor tested; with it, it is
    /// saved and listed. The flags are the manager's, not the environment's.
    #[tokio::test]
    async fn redis_save_is_refused_without_the_flag() {
        let (_dir, _secrets, mgr) = flagged(flags::AppFlags::default());
        let experimental = |err: AppError| {
            assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
            assert!(
                err.message.contains("Redis support is experimental"),
                "{}",
                err.message
            );
        };
        let saved = mgr.save_connection(redis_cfg(), None, None).await;
        experimental(saved.unwrap_err());
        assert!(mgr.list_connections().await.unwrap().is_empty());
        let tested = mgr.test_connection(&redis_cfg(), None, None, None).await;
        experimental(tested.unwrap_err());

        let (_dir, _secrets, mgr) = flagged(flags_with(|f| f.redis = true));
        let saved = mgr
            .save_connection(redis_cfg(), None, None)
            .await
            .unwrap();
        let listed = mgr.list_connections().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, saved.id);
    }

    /// MongoDB is in every build (#76): with every experimental flag off, a MongoDB
    /// connection is saved and listed, and a test goes as far as dialing the server
    /// (nothing listens on port 1: a Connection error, not an `Invalid` refusal).
    #[tokio::test]
    async fn mongo_is_saved_and_tested_without_any_flag() {
        let (_dir, _secrets, mgr) = flagged(flags::AppFlags::default());
        let mongo = || {
            let mut c = mongo_cfg(SslMode::Disable);
            c.host = "127.0.0.1".into();
            c.port = 1;
            // Answer in half a second rather than the 10 s default.
            c.mongo.as_mut().unwrap().options =
                vec![("serverSelectionTimeoutMS".into(), "500".into())];
            c
        };
        let saved = mgr
            .save_connection(mongo(), Some("pw".into()), None)
            .await
            .unwrap();
        let listed = mgr.list_connections().await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, saved.id);
        let tested = mgr
            .test_connection(&mongo(), Some("pw".into()), None, None)
            .await
            .unwrap_err();
        assert_ne!(tested.kind, ErrorKind::Invalid, "{}", tested.message);
        assert!(
            !tested.message.contains("experimental"),
            "{}",
            tested.message
        );
    }

    /// #762: a save with an option outside the allow-list stores nothing; every allowed
    /// key saves; a row already holding another key still lists and opens its options.
    #[tokio::test]
    async fn mongo_save_refuses_options_outside_the_allow_list() {
        let (_dir, _secrets, mgr) = flagged(flags::AppFlags::default());
        let with = |options: Vec<(String, String)>| {
            let mut c = mongo_cfg(SslMode::Disable);
            c.mongo.as_mut().unwrap().options = options;
            c
        };
        let opt = |k: &str, v: &str| vec![(k.to_string(), v.to_string())];
        let long = "x".repeat(driver::mongo::options::MAX_OPTION_VALUE_BYTES + 1);
        for bad in [
            opt("proxyPassword", "a-fake-value"),
            opt("tlsCertificateKeyFilePassword", "a-fake-value"),
            opt("tlsInsecure", "true"),
            opt("notAnOption", "1"),
            opt("appName", &long),
            opt("appName", "a\nb"),
        ] {
            let err = mgr
                .save_connection(with(bad.clone()), Some("pw".into()), None)
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid, "{}", bad[0].0);
            assert!(!err.message.contains("a-fake-value"), "{}", err.message);
        }
        assert!(mgr.list_connections().await.unwrap().is_empty());

        let all: Vec<(String, String)> = driver::mongo::options::ALLOWED_OPTIONS
            .iter()
            .map(|k| (k.to_string(), "1".to_string()))
            .collect();
        let saved = mgr
            .save_connection(with(all.clone()), Some("pw".into()), None)
            .await
            .unwrap();
        let read = mgr.list_connections().await.unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].id, saved.id);
        assert_eq!(read[0].mongo.as_ref().unwrap().options, all);
    }

    fn unreachable_ssh() -> SshSettings {
        SshSettings {
            host: "127.0.0.1".into(),
            port: Some(1),
            user: Some("nobody".into()),
            auth: SshAuth::Password,
            key_file: None,
            secret_mode: PasswordMode::Ask,
        }
    }

    #[test]
    fn mongo_tunnel_checks() {
        let mut c = mongo_cfg(SslMode::Require);
        c.ssh = Some(unreachable_ssh());
        check_mongo_tunnel(&c).unwrap();
        c.ssl.mode = SslMode::VerifyFull;
        let err = check_mongo_tunnel(&c).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("SSH tunnel"), "{}", err.message);
        check_mongo_tunnel(&cfg(DriverKind::Postgres, PasswordMode::Ask)).unwrap();
    }

    /// A refused MongoDB connection never reaches the SSH server (here: nothing listens
    /// on port 1, so trying would be a Connection error, not Invalid).
    #[tokio::test]
    async fn mongo_refusals_come_before_the_tunnel() {
        let fx = fixture();
        let mut c = mongo_cfg(SslMode::VerifyFull);
        c.ssh = Some(unreachable_ssh());
        let err = fx
            .mgr
            .test_connection(&c, Some("pw".into()), Some("ssh-pw".into()), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
        let mut srv = mongo_cfg(SslMode::Disable);
        srv.ssh = Some(unreachable_ssh());
        srv.mongo.as_mut().unwrap().srv = true;
        let err = fx
            .mgr
            .test_connection(&srv, Some("pw".into()), Some("ssh-pw".into()), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
    }

    /// A connected stub workspace (no server) whose traffic goes to `traffic`.
    fn counted_stub(traffic: Arc<Traffic>, measured: bool) -> Workspace {
        let browse: Arc<dyn Session> = Arc::new(StubbornSession::new(
            Duration::ZERO,
            Duration::ZERO,
            Arc::default(),
        ));
        Workspace {
            config: cfg(DriverKind::Postgres, PasswordMode::None),
            held_password: None,
            held_ssh_secret: None,
            tunnel: Default::default(),
            browse: AnySession::Sql(browse),
            browse_tunnel: None,
            browse_lost: false,
            sql_sessions: Vec::new(),
            table_info: HashMap::new(),
            table_info_gen: 0,
            applying: None,
            reconnecting: false,
            switching: false,
            database_epoch: 0,
            counts: Counts::default(),
            pages: Counts::default(),
            database: None,
            opened_database: None,
            traffic,
            measured,
            rate: RateWindow::default(),
            tls: Default::default(),
        }
    }

    #[tokio::test]
    async fn throughput_is_the_rate_of_the_workspace_traffic() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let fx = fixture();
        let traffic = Arc::new(Traffic::default());
        fx.mgr
            .state()
            .workspaces
            .insert("w-net".into(), counted_stub(traffic.clone(), true));
        assert_eq!(
            fx.mgr.workspace_throughput("w-net").unwrap(),
            None,
            "the first call only takes a reference"
        );

        // 4 000 bytes to the server and 6 000 back, through a counted stream.
        let (ours, mut server) = tokio::io::duplex(16 * 1024);
        let mut counted = crate::traffic::Counted::new(ours, traffic.clone());
        counted.write_all(&[1u8; 4000]).await.unwrap();
        server.read_exact(&mut [0u8; 4000]).await.unwrap();
        server.write_all(&[2u8; 6000]).await.unwrap();
        counted.read_exact(&mut [0u8; 6000]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;

        let rate = fx
            .mgr
            .workspace_throughput("w-net")
            .unwrap()
            .expect("a rate once the reference is old enough");
        // Over at least 0.6 s, at most a few seconds on a slow runner.
        assert!((500..=6_667).contains(&rate.written_per_sec), "{rate:?}");
        assert!((1_000..=10_000).contains(&rate.read_per_sec), "{rate:?}");
    }

    #[tokio::test]
    async fn uncounted_workspaces_have_no_throughput() {
        let fx = fixture();
        // SQLite: no network.
        let ws = sqlite_ws(&fx).await;
        assert!(!ws.capabilities.throughput);
        assert_eq!(fx.mgr.workspace_throughput(&ws.workspace_id).unwrap(), None);
        // A workspace whose bytes are not counted: never a number.
        fx.mgr
            .state()
            .workspaces
            .insert("w-direct".into(), counted_stub(Arc::default(), false));
        fx.mgr.workspace_throughput("w-direct").unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(fx.mgr.workspace_throughput("w-direct").unwrap(), None);
        let e = fx.mgr.workspace_throughput("gone").unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    /// Direct connections are counted by the drivers (PostgreSQL on its own stream,
    /// MySQL through a one-shot relay); when the server cannot be reached, the error says
    /// why (mysql_async alone would only see the relay close its connection).
    #[tokio::test]
    async fn direct_workspace_reports_why_the_server_is_unreachable() {
        let fx = fixture();
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = closed.local_addr().unwrap().port();
        drop(closed);
        for kind in [DriverKind::Postgres, DriverKind::MySql] {
            let mut c = cfg(kind, PasswordMode::None);
            c.host = "127.0.0.1".into();
            c.port = port;
            let saved = fx.mgr.save_connection(c, None, None).await.unwrap();
            let e = fx
                .mgr
                .open_workspace(&saved.id, None, None, None)
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Connection, "{kind:?}: {}", e.message);
            assert!(
                e.message
                    .starts_with(&format!("cannot connect to 127.0.0.1:{port}: ")),
                "{kind:?}: {}",
                e.message
            );
        }
    }

    /// A PostgreSQL Unix-socket directory has no network: its workspace says so, so the
    /// pill keeps no slot that would stay blank (#112).
    #[test]
    fn throughput_capability_follows_what_is_counted() {
        let pg = cfg(DriverKind::Postgres, PasswordMode::None);
        assert!(workspace_capabilities(&pg).throughput);
        assert!(workspace_capabilities(&cfg(DriverKind::MySql, PasswordMode::None)).throughput);
        assert!(!workspace_capabilities(&cfg(DriverKind::Sqlite, PasswordMode::None)).throughput);
        let mut socket = pg.clone();
        socket.host = "/var/run/postgresql".into();
        let caps = workspace_capabilities(&socket);
        assert!(!caps.throughput);
        assert_eq!(
            caps,
            Capabilities {
                throughput: false,
                // Decided by the experimental flag (`diagrams_capability_needs_the_flag`).
                diagrams: caps.diagrams,
                ..driver::capabilities(DriverKind::Postgres)
            }
        );
        // Through SSH the tunnel counts, whatever the host looks like.
        let mut tunneled = socket.clone();
        tunneled.ssh = Some(ssh(SshAuth::Password));
        assert!(workspace_capabilities(&tunneled).throughput);
    }

    /// A board needs a saved connection; it is stored, read and deleted by id.
    #[tokio::test]
    async fn board_crud_needs_a_saved_connection() {
        let fx = fixture();
        let board = |connection_id: &str| boards::Board {
            id: String::new(),
            connection_id: connection_id.into(),
            name: "Board 1".into(),
            version: boards::BOARD_VERSION,
            locked: false,
            widgets: vec![],
            updated_at: 0,
        };
        let e = fx.mgr.board_save(board("nope")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
        assert!(fx.mgr.boards_list("nope").await.unwrap().is_empty());

        let conn = fx
            .mgr
            .save_connection(sqlite_cfg(&fx), None, None)
            .await
            .unwrap();
        let BoardSaveOutcome::Saved(saved) = fx.mgr.board_save(board(&conn.id)).await.unwrap()
        else {
            panic!("not saved");
        };
        assert_eq!(fx.mgr.board_get(&saved.id).await.unwrap(), saved);
        assert_eq!(fx.mgr.boards_list(&conn.id).await.unwrap().len(), 1);
        fx.mgr.board_delete(&saved.id).await.unwrap();
        let e = fx.mgr.board_get(&saved.id).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{}", e.message);
        // Deleting again is fine.
        fx.mgr.board_delete(&saved.id).await.unwrap();
    }

    // ---- ER diagrams: the schema graph read on a dedicated session ----

    /// A session whose first `schema_graph` (and every `execute`) waits for its canceller,
    /// then fails like an interrupted driver call; later reads answer at once.
    struct GraphSession {
        reads: Arc<AtomicUsize>,
        cancel: Arc<tokio::sync::Notify>,
    }

    struct NotifyCanceller(Arc<tokio::sync::Notify>);

    #[async_trait]
    impl Canceller for NotifyCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.0.notify_one();
            Ok(())
        }
    }

    impl GraphSession {
        async fn interrupted(&self) -> AppError {
            self.cancel.notified().await;
            AppError::new(ErrorKind::Query, "interrupted")
        }
    }

    #[async_trait]
    impl SessionBase for GraphSession {
        fn server_version(&self) -> String {
            "stub".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NotifyCanceller(self.cancel.clone()))
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    #[async_trait]
    impl Session for GraphSession {
        fn dialect(&self) -> Dialect {
            Dialect::Sqlite
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            Err(AppError::new(ErrorKind::Invalid, "stub"))
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            Err(self.interrupted().await)
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Ok(vec![])
        }
        async fn schema_graph(&self, schema: Option<&str>) -> AppResult<SchemaGraph> {
            if self.reads.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err(self.interrupted().await);
            }
            Ok(SchemaGraph {
                schema: schema.unwrap_or("main").into(),
                tables: Vec::new(),
                links: Vec::new(),
                notes: Vec::new(),
            })
        }
    }

    async fn graph_session(fx: &Fx) -> (String, Arc<AtomicUsize>) {
        let ws = sqlite_ws(fx).await;
        let reads = Arc::new(AtomicUsize::new(0));
        let session: Arc<dyn Session> = Arc::new(GraphSession {
            reads: reads.clone(),
            cancel: Arc::default(),
        });
        let sid = fx
            .mgr
            .register_sql_session(&ws.workspace_id, session)
            .await
            .unwrap();
        (sid, reads)
    }

    /// Starts the (blocking) first read of a `GraphSession` and waits until it runs.
    async fn start_graph_read(
        fx: &Fx,
        sid: &str,
        reads: &AtomicUsize,
    ) -> tokio::task::JoinHandle<AppResult<SchemaGraph>> {
        let (mgr, s) = (fx.mgr.clone(), sid.to_string());
        let read = tokio::spawn(async move { mgr.schema_graph(&s, Some("public")).await });
        tokio::time::timeout(WAIT, async {
            while reads.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the read did not start");
        read
    }

    #[tokio::test]
    async fn schema_graph_runs_as_the_session_batch() {
        let fx = fixture();
        let (sid, reads) = graph_session(&fx).await;
        let read = start_graph_read(&fx, &sid, &reads).await;
        // While the graph is read, the session takes no batch and no second read.
        let err = fx
            .mgr
            .execute_batch(&sid, sql(&["select 1"]), false, |_| {})
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "a query is already running");
        let err = fx.mgr.schema_graph(&sid, None).await.unwrap_err();
        assert_eq!(err.message, "a query is already running");
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        fx.mgr.cancel(&sid).await.unwrap();
        let _ = tokio::time::timeout(WAIT, read)
            .await
            .expect("read did not stop");

        // And while a batch runs, no read (a fresh session: no cancel left to wake it).
        let (sid, reads) = graph_session(&fx).await;
        let mut c = Collector::new();
        let sink = c.sink();
        let (mgr, s) = (fx.mgr.clone(), sid.clone());
        let batch = tokio::spawn(async move {
            mgr.execute_batch(&s, sql(&["select 1"]), false, sink)
                .await
        });
        c.wait_for("started0").await;
        let err = fx.mgr.schema_graph(&sid, None).await.unwrap_err();
        assert_eq!(err.message, "a query is already running");
        fx.mgr.cancel(&sid).await.unwrap();
        tokio::time::timeout(WAIT, batch)
            .await
            .expect("batch did not stop")
            .unwrap()
            .unwrap();
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn schema_graph_is_cancelled_through_cancel() {
        let fx = fixture();
        let (sid, reads) = graph_session(&fx).await;
        let read = start_graph_read(&fx, &sid, &reads).await;
        tokio::time::timeout(WAIT, fx.mgr.cancel(&sid))
            .await
            .expect("cancel timed out")
            .unwrap();
        // The driver failed with its own error: after a cancel it is `Cancelled`.
        let err = tokio::time::timeout(WAIT, read)
            .await
            .expect("read did not stop")
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        // The session is free again and the cancel does not leak into the next read.
        let g = fx.mgr.schema_graph(&sid, None).await.unwrap();
        assert_eq!(g.schema, "main");
        assert!(g.tables.is_empty());
    }

    /// A reconnect of the workspace (#368) treats a graph read like a running batch: it
    /// is cancelled through the driver and its session goes away with the others; the
    /// tab reads again on a session opened after the reconnect.
    #[tokio::test]
    async fn reconnect_cancels_a_running_schema_graph() {
        let fx = fixture();
        let (sid, reads) = graph_session(&fx).await;
        let ws = fx.mgr.state().workspaces.keys().next().unwrap().clone();
        let read = start_graph_read(&fx, &sid, &reads).await;
        tokio::time::timeout(WAIT, fx.mgr.reconnect_workspace(&ws))
            .await
            .expect("reconnect timed out")
            .unwrap();
        let err = tokio::time::timeout(WAIT, read)
            .await
            .expect("read did not stop")
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        let err = fx.mgr.schema_graph(&sid, None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        // A real SQLite session of the fixture's file this time.
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let g = fx.mgr.schema_graph(&sid, None).await.unwrap();
        assert_eq!(g.schema, "main");
        assert!(g.tables.iter().any(|t| t.name == "items"));
    }

    #[tokio::test]
    async fn stub_sessions_do_not_draw_diagrams() {
        let fx = fixture();
        let (sid, _) = stubborn_session(&fx, Duration::ZERO).await;
        let err = fx.mgr.schema_graph(&sid, None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "not supported by this connection");
        // The refusal released the session.
        let c = Collector::new();
        fx.mgr
            .execute_batch(&sid, sql(&["select 1"]), false, c.sink())
            .await
            .unwrap();
        assert_eq!(c.all(), ["started0", "finished0", "batch:false"]);
    }

    #[tokio::test]
    async fn unknown_session_is_not_found() {
        let fx = fixture();
        let err = fx.mgr.schema_graph("nope", None).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[test]
    fn diagrams_capability_needs_the_flag() {
        for kind in [
            DriverKind::Postgres,
            DriverKind::MySql,
            DriverKind::MariaDb,
            DriverKind::Sqlite,
        ] {
            assert!(diagrams_on(kind, Some("diagrams")), "{kind:?}");
            assert!(diagrams_on(kind, Some("mongodb, diagrams")), "{kind:?}");
            assert!(!diagrams_on(kind, None), "{kind:?}");
            assert!(!diagrams_on(kind, Some("mongodb")), "{kind:?}");
        }
        assert!(!diagrams_on(DriverKind::MongoDb, Some("diagrams,mongodb")));
        assert!(!diagrams_on(DriverKind::MongoDb, None));
        assert!(!diagrams_on(DriverKind::Redis, Some("diagrams")));
    }

    /// A session of neither SQL family: keys or documents, whatever the trait defaults
    /// say, with a fixed element count and two databases.
    struct NonSqlStub;

    #[async_trait]
    impl SessionBase for NonSqlStub {
        fn server_version(&self) -> String {
            "stub 1".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec!["db0".into(), "db1".into()])
        }
        async fn list_objects(&self, _schema: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(Vec::new())
        }
        async fn count_rows(&self, _obj: &ObjectRef, _exact: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(3))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            struct Nothing;
            #[async_trait]
            impl Canceller for Nothing {
                async fn cancel(&self) -> AppResult<()> {
                    Ok(())
                }
            }
            Arc::new(Nothing)
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: schema.map(String::from),
                tables: Vec::new(),
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            self.list_schemas().await
        }
    }

    impl DocumentSession for NonSqlStub {}
    impl KeyValueSession for NonSqlStub {}

    #[tokio::test]
    async fn key_delete_on_sqlite_is_not_supported() {
        let fx = fixture();
        let ws = sqlite_ws(&fx).await;
        let key = ObjectRef {
            schema: Some("db0".into()),
            name: "k".into(),
        };
        for confirmed in [false, true] {
            let e = fx
                .mgr
                .key_delete(&ws.workspace_id, &key, confirmed)
                .await
                .unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
        }
        let e = fx.mgr.keyspace_list(&ws.workspace_id).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
    }

    /// The delete of a key goes through safe mode before anything reaches the session:
    /// on a prod connection, `ConfirmationRequired` "0" unless confirmed; names that are
    /// not a database or an escaped key are `Invalid` first.
    #[tokio::test]
    async fn key_delete_follows_safe_mode() {
        let fx = fixture();
        let mut prod = redis_cfg();
        prod.env_tag = EnvTag::Prod;
        let mut local = redis_cfg();
        local.env_tag = EnvTag::Local;
        for (ws, config) in [("prod", prod), ("local", local)] {
            fx.mgr.state().workspaces.insert(
                ws.into(),
                Workspace {
                    config,
                    browse: AnySession::KeyValue(Arc::new(NonSqlStub)),
                    ..counted_stub(Arc::default(), false)
                },
            );
        }
        let key = |schema: Option<&str>, name: &str| ObjectRef {
            schema: schema.map(String::from),
            name: name.into(),
        };
        let k = key(Some("db2"), "a\\x00b");
        let e = fx.mgr.key_delete("prod", &k, false).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::ConfirmationRequired, "0"));
        // Confirmed (prod) or unprotected (local): it reaches the session, whose stub
        // keeps the trait's default refusal.
        for (ws, confirmed) in [("prod", true), ("local", false)] {
            let e = fx.mgr.key_delete(ws, &k, confirmed).await.unwrap_err();
            assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, "not available yet"));
        }
        for bad in [key(None, "k"), key(Some("x"), "k"), key(Some("db1"), "bad\\q")] {
            let e = fx.mgr.key_delete("prod", &bad, true).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
            let e = fx.mgr.key_info("prod", &bad).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{bad:?}");
        }
        let scan = KeyScan {
            cursor: "0".into(),
            search: String::new(),
            kind: None,
        };
        let e = fx.mgr.keys_scan("prod", "DB1", &scan).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        for ws in ["prod", "local"] {
            fx.mgr.close_workspace(ws).await.unwrap();
        }
    }

    /// A key-value session whose `UNLINK` never answers until the test lets it end with
    /// `error`, the session then lost or not.
    struct HangingDelete {
        gate: tokio::sync::Notify,
        error: AppError,
        lost: AtomicBool,
        loses: bool,
    }

    #[async_trait]
    impl SessionBase for HangingDelete {
        fn server_version(&self) -> String {
            "stub 1".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec!["db0".into()])
        }
        async fn list_objects(&self, _schema: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(Vec::new())
        }
        async fn count_rows(&self, _obj: &ObjectRef, _exact: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            NonSqlStub.canceller()
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        fn is_lost(&self) -> bool {
            self.lost.load(SeqCst)
        }
        async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
            NonSqlStub.catalog(schema).await
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            self.list_schemas().await
        }
    }

    #[async_trait]
    impl KeyValueSession for HangingDelete {
        async fn delete_key(&self, _db: u32, _key: &[u8]) -> AppResult<bool> {
            self.gate.notified().await;
            self.lost.store(self.loses, SeqCst);
            Err(self.error.clone())
        }
    }

    /// A delete interrupted after it was sent (a cancel by a close or a reconnect, the
    /// 60 s bound, a lost connection) is "outcome unknown", never "cancelled" (which reads
    /// as "not deleted"); a refusal that kept the session is told as it is.
    #[tokio::test]
    async fn an_interrupted_delete_has_an_unknown_outcome() {
        let cases = [
            (AppError::new(ErrorKind::Cancelled, "query cancelled"), true, true),
            (
                AppError::new(ErrorKind::Query, "the Redis server did not answer within 60 s"),
                true,
                true,
            ),
            (AppError::new(ErrorKind::ConnectionLost, "lost"), true, true),
            (AppError::new(ErrorKind::Query, "NOPERM no permissions"), false, false),
        ];
        for (i, (error, loses, unknown)) in cases.into_iter().enumerate() {
            let fx = fixture();
            let stub = Arc::new(HangingDelete {
                gate: tokio::sync::Notify::new(),
                error: error.clone(),
                lost: AtomicBool::new(false),
                loses,
            });
            let ws = format!("w{i}");
            fx.mgr.state().workspaces.insert(
                ws.clone(),
                Workspace {
                    config: redis_cfg(),
                    browse: AnySession::KeyValue(stub.clone()),
                    ..counted_stub(Arc::default(), false)
                },
            );
            let key = ObjectRef {
                schema: Some("db0".into()),
                name: "k".into(),
            };
            let mgr = fx.mgr.clone();
            let (w, k) = (ws.clone(), key.clone());
            let call = tokio::spawn(async move { mgr.key_delete(&w, &k, true).await });
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(!call.is_finished(), "UNLINK is not answered");
            stub.gate.notify_one();
            let e = call.await.unwrap().unwrap_err();
            if unknown {
                assert_eq!((e.kind, e.message.as_str()), (ErrorKind::ConnectionLost, KEY_DELETE_UNKNOWN));
                assert!(fx.mgr.state().workspaces[&ws].browse_lost);
            } else {
                assert_eq!((e.kind, e.message), (error.kind, error.message));
            }
        }
    }

    /// Every manager entry point a command reaches with a `workspace_id` (the commands of
    /// `commands.rs` that take one, plus the transfer jobs' `open_job_session`), on a
    /// key-value (Redis) and on a document (MongoDB) workspace: what any session does
    /// answers, everything that needs SQL is `Invalid` with a fixed text before anything
    /// connects (no `Connection` error, no "experimental" refusal of a connect attempt),
    /// and nothing panics.
    #[tokio::test]
    async fn every_workspace_command_on_a_non_sql_workspace() {
        use crate::driver::ddl::AlterOp;
        use crate::driver::dml::{EditValue, RowChange, RowKey};
        let fx = fixture();
        let stub = Arc::new(NonSqlStub);
        let families = [
            ("redis", redis_cfg(), AnySession::KeyValue(stub.clone())),
            ("mongo", mongo_cfg(SslMode::Disable), AnySession::Documents(stub.clone())),
        ];
        let key = ObjectRef {
            schema: Some("db0".into()),
            name: "k".into(),
        };
        let filters = [Filter {
            column: Some("v".into()),
            op: FilterOp::Eq,
            values: vec!["1".into()],
        }];
        let changes = [RowChange::Update {
            key: RowKey(vec![("id".into(), CellValue::Int(1))]),
            set: vec![("v".into(), EditValue::Text("z".into()))],
        }];
        let row = RowKey(vec![("id".into(), CellValue::Int(1))]);
        let ops = [AlterOp::DropColumn { name: "v".into() }];
        let drop = crate::driver::ddl::TableAction::Drop { cascade: false };
        let approved = crate::driver::ddl::StructurePreview {
            statements: vec!["DROP TABLE \"db0\".\"k\"".into()],
            transactional: true,
            notes: Vec::new(),
        };
        let page = PageRequest {
            object: key.clone(),
            limit: 10,
            offset: 0,
            sort: None,
            filters: Vec::new(),
            combine: FilterCombine::default(),
        };
        let any = FilterCombine::default();
        let export = crate::transfer::export::ExportRequest {
            source: crate::transfer::export::ExportSource::Table {
                object: key.clone(),
                columns: Vec::new(),
                filters: Vec::new(),
                combine: any,
                sort: None,
            },
            format: crate::transfer::export::ExportFormat::Json {},
        };
        for (family, config, browse) in families {
            let ws = family;
            fx.mgr.state().workspaces.insert(
                ws.into(),
                Workspace {
                    config,
                    browse,
                    ..counted_stub(Arc::default(), false)
                },
            );
            let (m, k) = (&fx.mgr, &key);
            let refused: Vec<(&str, AppError)> = vec![
                ("table_page", m.table_page(ws, &page).await.unwrap_err()),
                ("table_count filtered", m.table_count(ws, &key, &filters, any, 10).await.unwrap_err()),
                ("filters_preview_sql", m.filters_preview_sql(ws, &key, &filters, any).await.unwrap_err()),
                ("table_info", m.table_info(ws, &key).await.unwrap_err()),
                ("table_ddl", m.on_browse(ws, |b| async move { b.table_ddl(k).await }).await.unwrap_err()),
                ("changes_preview", m.changes_preview(ws, &key, &changes).await.unwrap_err()),
                ("changes_apply", m.changes_apply(ws, &key, &changes, true).await.unwrap_err()),
                ("structure_preview", m.structure_preview(ws, &key, &ops).await.unwrap_err()),
                ("structure_apply", m.structure_apply(ws, &key, &ops, true, Some(&approved)).await.unwrap_err()),
                ("table_action_preview", m.table_action_preview(ws, &key, &drop).await.unwrap_err()),
                ("table_action_apply", m.table_action_apply(ws, &key, &drop, true, Some("srv/1"), Some(&approved)).await.unwrap_err()),
                ("cell_value", m.cell_value(ws, &key, &row, "v").await.unwrap_err()),
                ("routines_list", m.routines_list(ws, None).await.unwrap_err()),
                ("sql_session_open", m.open_sql_session_on(ws, None).await.unwrap_err()),
                ("sql_session_open db", m.open_sql_session_on(ws, Some("db1")).await.unwrap_err()),
                ("open_job_session", m.open_job_session(ws).await.err().unwrap()),
                ("workspace_switch_database", m.switch_database(ws, "db1").await.unwrap_err()),
                ("documents_page", m.documents_page(ws, &key, &DocumentQuery::default(), 0, 10, &[]).await.unwrap_err()),
                ("documents_count", m.documents_count(ws, &key, &DocumentQuery::default(), 10).await.unwrap_err()),
                ("documents_fields", m.documents_fields(ws, &key).await.unwrap_err()),
                ("document_get", m.document_get(ws, &key, "1", DocFormat::Shell).await.unwrap_err()),
                ("collection_info", m.collection_info(ws, &key).await.err().unwrap()),
                ("database_stats", m.database_stats(ws, "db0").await.err().unwrap()),
                ("board_session_open", m.open_board_session(ws).await.unwrap_err()),
                ("export_start", crate::transfer::export::check(m, ws, &export, false).await.unwrap_err()),
            ];
            for (what, e) in &refused {
                assert_eq!(e.kind, ErrorKind::Invalid, "{family} {what}: {}", e.message);
                assert!(!e.message.is_empty(), "{family} {what}");
                assert!(!e.message.contains("experimental"), "{family} {what}: {}", e.message);
            }
            // The key-value reads, on the document workspace only.
            let kv = m.on_key_value(ws, |s| async move { s.keyspace().await }).await;
            match family {
                "mongo" => assert_eq!(
                    kv.unwrap_err().message,
                    "not supported by this connection"
                ),
                // The stub keeps the trait's default: not available yet.
                _ => assert_eq!(kv.unwrap_err().kind, ErrorKind::Invalid),
            }
            // What every session does.
            let schemas = m.on_browse_any(ws, |b| async move { b.base().list_schemas().await });
            assert_eq!(schemas.await.unwrap(), ["db0", "db1"]);
            let objects = m.on_browse_any(ws, |b| async move { b.base().list_objects(Some("db0")).await });
            assert!(objects.await.unwrap().is_empty());
            assert_eq!(m.table_count(ws, &key, &[], any, 10).await.unwrap(), RowCount::Exact(3));
            assert!(m.catalog(ws, Some("db0"), false).await.unwrap().tables.is_empty());
            assert_eq!(m.databases_list(ws).await.unwrap(), ["db0", "db1"]);
            assert_eq!(m.workspace_throughput(ws).unwrap(), None);
            // The saved MongoDB queries: a document workspace's only.
            let saved = m.mongo_queries_list(ws, "", "db0", "k").await;
            let cleared = m.mongo_queries_clear(ws, "", "db0", "k").await;
            if family == "mongo" {
                assert!(saved.unwrap().is_empty());
                cleared.unwrap();
            } else {
                let favorite = m.mongo_query_favorite(ws, "", 1, None).await;
                for e in [saved.unwrap_err(), cleared.unwrap_err(), favorite.unwrap_err()] {
                    assert_eq!(e.message, "not supported by this connection");
                }
            }
            m.table_count_cancel(ws, "c1").await.unwrap();
            m.changes_cancel(ws).await.unwrap();
            m.documents_cancel(ws, &key).await.unwrap();
            m.close_workspace(ws).await.unwrap();
            assert_eq!(m.table_page(ws, &page).await.unwrap_err().kind, ErrorKind::NotFound);
        }
    }

    #[tokio::test]
    async fn a_redis_workspace_opens_on_its_database_schema() {
        let browse = AnySession::KeyValue(Arc::new(NonSqlStub));
        for (database, schema) in [(Some("3"), "db3"), (Some(""), "db0"), (None, "db0")] {
            let mut c = redis_cfg();
            c.database = database.map(String::from);
            let opened = opened_database(&c, &browse).await;
            assert_eq!(opened.as_deref(), Some(schema), "{database:?}");
        }
    }
}
