pub mod data_folder;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::driver::DriverKind;
use crate::driver::tls::{SslConfig, SslMode, default_ssl_mode_for};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::secrets::{SecretKey, SecretKind, SecretStore, Stored};

pub use data_folder::{DataFolderNotice, StoreProblem};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EnvTag {
    Local,
    Dev,
    Staging,
    Prod,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PasswordMode {
    Keyring,
    Ask,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SshAuth {
    Password,
    Key,
    Agent,
}

/// Safe mode of a connection (see `safety.rs`): which statements need a confirmation
/// before anything of their batch is sent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SafeMode {
    /// Nothing is confirmed.
    Off,
    /// Every statement is confirmed.
    ConfirmAll,
    /// Every statement not recognised as a read is confirmed.
    ConfirmWrites,
}

/// SSH tunnel settings of a connection. Contains no secret fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshSettings {
    /// A `~/.ssh/config` alias or a host name.
    pub host: String,
    /// Overrides the config's `Port` (default 22).
    pub port: Option<u16>,
    /// Overrides the config's `User`.
    pub user: Option<String>,
    pub auth: SshAuth,
    /// Private key for `Key` auth; else the config's `IdentityFile` or `~/.ssh/id_*`.
    pub key_file: Option<String>,
    /// Where the SSH password (`Password`) or key passphrase (`Key`) lives; always
    /// `None` for `Agent`.
    pub secret_mode: PasswordMode,
}

impl SshSettings {
    /// The keyring entry of this auth method's secret (`None` for the agent).
    pub fn secret_kind(&self) -> Option<SecretKind> {
        match self.auth {
            SshAuth::Password => Some(SecretKind::SshPassword),
            SshAuth::Key => Some(SecretKind::SshPassphrase),
            SshAuth::Agent => None,
        }
    }

    /// Auth message for a missing secret of this auth method, marked as SSH's (#608).
    pub fn secret_required(&self) -> AppError {
        let what = match self.auth {
            SshAuth::Key => "ssh passphrase required",
            SshAuth::Password | SshAuth::Agent => "ssh password required",
        };
        AppError::new(ErrorKind::Auth, what).from_ssh()
    }
}

/// How a MongoDB connection authenticates (SCRAM, or PLAIN for LDAP).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum MongoAuth {
    /// The server's choice (SCRAM-SHA-256, else SCRAM-SHA-1).
    #[default]
    Default,
    ScramSha1,
    ScramSha256,
    Plain,
}

/// MongoDB-only connection settings. `ConnectionConfig::host`/`port` hold the first host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MongoSettings {
    /// `mongodb+srv://`: `host` is the SRV name and `port` is unused.
    pub srv: bool,
    /// The hosts after the first one, as `host:port`.
    pub extra_hosts: Vec<String>,
    /// Authentication database; `None`: the connection's database, else `admin`
    /// (`$external` for PLAIN).
    pub auth_source: Option<String>,
    pub auth_mechanism: MongoAuth,
    pub replica_set: Option<String>,
    /// The advanced URI options that are kept (see `mongoUri.ts`), in order.
    pub options: Vec<(String, String)>,
}

/// Redis-only connection settings (spec R7). A missing field takes its default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RedisSettings {
    /// Splits key names into the namespace tree of the sidebar; `""` = a flat list. No
    /// `\`, 8 characters at most (checked by the session manager).
    pub separator: String,
}

impl Default for RedisSettings {
    fn default() -> Self {
        Self {
            separator: ":".into(),
        }
    }
}

/// Persisted connection settings. Contains no secret fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub color: String,
    pub env_tag: EnvTag,
    pub kind: DriverKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: Option<String>,
    pub sqlite_path: Option<String>,
    pub password_mode: PasswordMode,
    pub group: Option<String>,
    /// Absent from Plan 1 configs: `Prefer`.
    #[serde(default)]
    pub ssl: SslConfig,
    /// Database reached through this SSH server (`host`/`port` as seen from it).
    #[serde(default)]
    pub ssh: Option<SshSettings>,
    /// `None` ("Default (by environment)", and every config saved before safe mode
    /// existed): `safety::effective_safe_mode` derives it from `env_tag`.
    #[serde(default)]
    pub safe_mode: Option<SafeMode>,
    /// MongoDB settings; `None` for the other drivers and for every config saved before.
    #[serde(default)]
    pub mongo: Option<MongoSettings>,
    /// Redis settings; `None` for the other drivers and for every config saved before
    /// (a Redis config without them uses the defaults).
    #[serde(default)]
    pub redis: Option<RedisSettings>,
}

pub struct ConnectionStore {
    conn: Mutex<Connection>,
    /// Why the store was opened without writing (#593, `data_folder`); `None`: writable.
    problem: Option<StoreProblem>,
    /// The folder of `app.db`, for the notice.
    folder: PathBuf,
}

/// Why [`ConnectionStore`] could not be opened for writing: the error, and its cause when it
/// is a [`StoreProblem`].
struct OpenFailure {
    problem: Option<StoreProblem>,
    // Boxed: `AppError` plus the cause would trip clippy's `result_large_err` on `open_writable`.
    error: Box<AppError>,
}

impl From<std::io::Error> for OpenFailure {
    fn from(e: std::io::Error) -> Self {
        Self { problem: data_folder::io_cause(&e), error: Box::new(io_err(e)) }
    }
}

impl From<rusqlite::Error> for OpenFailure {
    fn from(e: rusqlite::Error) -> Self {
        Self { problem: data_folder::sqlite_cause(&e), error: Box::new(io_err(e)) }
    }
}

/// The migrations of `app.db`, in order: entry `i` takes `PRAGMA user_version` from `i`
/// to `i + 1`, in one transaction. A new one is appended (never edit, reorder or remove
/// one) and stays additive, so the data of an older build keeps working.
const MIGRATIONS: &[&str] = &[
    // 1: saved connections (no secrets).
    "CREATE TABLE IF NOT EXISTS connections(
         id TEXT PRIMARY KEY,
         name TEXT NOT NULL,
         config_json TEXT NOT NULL
     );",
    // 2 (Plan 4): query history and the restorable session.
    "CREATE TABLE IF NOT EXISTS query_history(
         id INTEGER PRIMARY KEY,
         connection_id TEXT NOT NULL,
         sql TEXT NOT NULL,
         executed_at INTEGER NOT NULL,
         elapsed_ms INTEGER,
         rows INTEGER,
         error TEXT
     );
     CREATE INDEX IF NOT EXISTS query_history_by_connection
         ON query_history(connection_id, executed_at DESC);
     CREATE TABLE IF NOT EXISTS session_state(
         id INTEGER PRIMARY KEY CHECK (id = 1),
         version INTEGER NOT NULL,
         json TEXT NOT NULL,
         saved_at INTEGER NOT NULL
     );",
    // 3: metrics boards (`boards.rs`), one validated JSON document per board, names unique
    // per connection; the UNIQUE index also serves lookups by connection.
    "CREATE TABLE IF NOT EXISTS boards(
         id TEXT PRIMARY KEY,
         connection_id TEXT NOT NULL,
         name TEXT NOT NULL,
         json TEXT NOT NULL,
         updated_at INTEGER NOT NULL,
         UNIQUE(connection_id, name)
     );",
    // 4: recent and favorite queries of a document collection (`mongo_queries.rs`), per
    // connection + database + collection (exact strings); favorite names unique there.
    "CREATE TABLE IF NOT EXISTS mongo_queries(
         id INTEGER PRIMARY KEY,
         connection_id TEXT NOT NULL,
         \"database\" TEXT NOT NULL,
         collection TEXT NOT NULL,
         query_json TEXT NOT NULL,
         favorite_name TEXT,
         used_at INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS mongo_queries_by_collection
         ON mongo_queries(connection_id, \"database\", collection, used_at);
     CREATE UNIQUE INDEX IF NOT EXISTS mongo_queries_favorite_names
         ON mongo_queries(connection_id, \"database\", collection, favorite_name)
         WHERE favorite_name IS NOT NULL;",
    // 5: the connections a start-up repair rewrote without a password found in a saved field
    // (`repair_leaked_secrets`, #483), or left to be checked, until their notice is shown.
    "CREATE TABLE IF NOT EXISTS secret_repairs(
         connection_id TEXT PRIMARY KEY,
         repaired INTEGER NOT NULL DEFAULT 0,
         needs_check INTEGER NOT NULL DEFAULT 0,
         shown INTEGER NOT NULL DEFAULT 0,
         rebuilt_host TEXT
     );",
    // 6: the keyring sweep (`keyring_sweep.rs`, #850): when it last ran and where the next run starts (one row), and the
    // ids of connections deleted (or never saved) whose keyring entries may remain. Ids only,
    // never a secret.
    "CREATE TABLE IF NOT EXISTS keyring_sweep(
         id INTEGER PRIMARY KEY CHECK (id = 1),
         swept_at INTEGER NOT NULL,
         cursor TEXT
     );
     CREATE TABLE IF NOT EXISTS keyring_leftovers(
         connection_id TEXT PRIMARY KEY,
         noted_at INTEGER NOT NULL
     );",
    // 7: keyring entries of saved connections that may hold a value typed for a save that
    // failed (#895): a set that timed out may still take effect, and its undo fail. A
    // connect removes such an entry before reading it (`read_keyring_secret`). Id and
    // secret kind only, never a secret.
    "CREATE TABLE IF NOT EXISTS keyring_typed_left(
         connection_id TEXT NOT NULL,
         kind TEXT NOT NULL,
         PRIMARY KEY(connection_id, kind)
     );",
];

/// The `user_version` the migrations bring `app.db` to.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

fn io_err<E: std::fmt::Display + 'static>(e: E) -> AppError {
    data_folder::store_error("connection store", e)
}

/// `create_dir_all` whose new folders are owner-only (0700) on Unix.
pub(crate) fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path)
}

/// Makes `path` owner-only on Unix: at most 0600, never adding a permission (a file the user
/// made read-only stays read-only, #593); a no-op elsewhere. A file system without
/// permission support (EPERM / ENOTSUP, e.g. some FUSE or vfat mounts) must not make the
/// app unusable: those refusals are ignored, any other error is returned. A symbolic link
/// is not chmodded (its target keeps its mode) and is not an error either.
pub(crate) fn make_file_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        match crate::private_fs::restrict_mode(path, 0o600) {
            // A symbolic link (a dotfiles setup pointing at a synced folder): its target is
            // not the app's to chmod, but the store still opens through it as before (#440).
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                crate::stderr::notice(&format!("tablemax: the store's file mode is left as it is: {e}"));
            }
            r => tolerate_no_chmod(r)?,
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// EPERM (1) / ENOTSUP (95 on Linux, 45 on macOS and the BSDs) from a chmod: the file
/// system cannot change modes, so the default stays. Everything else is a real error.
/// Unix only, like the chmod it filters.
#[cfg(unix)]
fn tolerate_no_chmod(r: std::io::Result<()>) -> std::io::Result<()> {
    const EPERM: i32 = 1;
    const ENOTSUP: i32 = if cfg!(target_os = "linux") { 95 } else { 45 };
    match r {
        Err(e)
            if e.kind() == std::io::ErrorKind::Unsupported
                || matches!(e.raw_os_error(), Some(EPERM) | Some(ENOTSUP)) =>
        {
            Ok(())
        }
        other => other,
    }
}

impl ConnectionStore {
    /// Opens (creating it if needed) the store at `path`. On Unix the file is owner-only
    /// (0600) and a missing folder is created owner-only (0700): app.db holds the
    /// history and the session, which may contain values the user typed. Deleted rows
    /// are overwritten (`secure_delete`), so clearing the history really erases it.
    ///
    /// Fails when the file cannot be written (see [`Self::open_or_degraded`], which the app
    /// uses at start).
    pub fn open(path: &Path) -> AppResult<Self> {
        let mut trace = data_folder::StartTrace::default();
        Self::open_writable(path, None, data_folder::Waits::DEFAULT, &mut trace).map_err(|f| *f.error)
    }

    /// [`Self::open`], and when the store cannot be written (#593: a read-only data folder
    /// or file, a full disk, a store locked by another program) the store opened read-only,
    /// pending migrations not applied, every change refused; when it cannot be read either,
    /// an empty store in memory that refuses every change. The file is then never written.
    /// Why is [`Self::problem`], told by [`Self::notice`]. Fails only when not
    /// even an empty store can be made.
    pub fn open_or_degraded(path: &Path) -> AppResult<Self> {
        Self::open_or_degraded_inner(path, None, data_folder::Waits::DEFAULT)
    }

    fn open_or_degraded_inner(
        path: &Path,
        max_pages: Option<i64>,
        waits: data_folder::Waits,
    ) -> AppResult<Self> {
        let mut trace = data_folder::StartTrace::default();
        let store = Self::open_or_degraded_traced(path, max_pages, waits, &mut trace)?;
        if let Some(problem) = store.problem {
            // Why the start was degraded, and how long each step took (no path, no data).
            crate::stderr::notice(&format!("tablemax: app.db opened without writing ({problem:?}): {trace}"));
        }
        Ok(store)
    }

    /// [`Self::open_or_degraded`] with the steps of the start recorded in `trace`.
    fn open_or_degraded_traced(
        path: &Path,
        max_pages: Option<i64>,
        waits: data_folder::Waits,
        trace: &mut data_folder::StartTrace,
    ) -> AppResult<Self> {
        // A damaged file is found before anything can write to it, and shows nothing.
        if path.exists() && data_folder::find_damage(path, waits.check, trace) {
            let conn = data_folder::open_empty().map_err(io_err)?;
            return Ok(Self::from_conn(conn, Some(StoreProblem::Damaged), path));
        }
        let failure = match Self::open_writable(path, max_pages, waits, trace) {
            Ok(store) => return Ok(store),
            Err(f) => f,
        };
        // A write that failed for no cause SQLite or the OS names is still a write TableMax
        // cannot do: with the file read, that is a read-only store, which is true whatever
        // the cause (the banner says the file or its folder is not writable, and the
        // cause is logged). Never "unreadable": the file was not what failed.
        if failure.problem.is_none() {
            crate::stderr::notice(&format!("tablemax: app.db could not be written: {}", failure.error.message));
        }
        let cause = failure.problem.unwrap_or(StoreProblem::ReadOnly);
        // One bounded wait: when the write already waited out a busy timeout, the read does
        // not wait the same again.
        let wait = if cause == StoreProblem::Locked {
            waits.locked_read
        } else {
            waits.read
        };
        let (conn, problem) = if !path.exists() {
            // Nothing to read: the folder or the file could not be created.
            (data_folder::open_empty().map_err(io_err)?, cause)
        } else {
            match data_folder::open_read_only(path, wait, trace) {
                Ok(conn) => (conn, cause),
                // Busy or locked: in use by another program, not unreadable. Its rows are
                // not shown (they could not be read), and a restart brings them back.
                Err(e) => (data_folder::open_empty().map_err(io_err)?, data_folder::read_failure(&e)),
            }
        };
        Ok(Self::from_conn(conn, Some(problem), path))
    }

    fn from_conn(conn: Connection, problem: Option<StoreProblem>, path: &Path) -> Self {
        Self {
            conn: Mutex::new(conn),
            problem,
            folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        }
    }

    /// The store opened for writing, migrated. `max_pages` (tests) caps the file's size in
    /// pages: past it a write fails with `SQLITE_FULL`, as on a full disk.
    fn open_writable(
        path: &Path,
        max_pages: Option<i64>,
        waits: data_folder::Waits,
        trace: &mut data_folder::StartTrace,
    ) -> Result<Self, OpenFailure> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            create_private_dir_all(parent)?;
        }
        if !path.exists() {
            // Created empty first so that it never exists with the default mode.
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            o.open(path)?;
        }
        make_file_private(path)?;
        let mut conn = trace.step("open", None, || Connection::open(path))?;
        // Wall-clock bound, for the start's write check and every later write alike.
        let tries = data_folder::wait_for_locks(&mut conn, waits.write)?;
        if let Some(pages) = max_pages {
            conn.pragma_update(None, "max_page_count", pages)?;
        }
        trace.step("secure delete", Some(&tries), || conn.execute_batch("PRAGMA secure_delete = ON;"))?;
        trace.step("write check", Some(&tries), || Self::migrate(&conn))?;
        Self::drop_orphans(&conn);
        Ok(Self::from_conn(conn, None, path))
    }

    /// Runs the migrations `app.db` has not seen yet, all in one `BEGIN IMMEDIATE`
    /// transaction: a store is migrated entirely or not at all (#593). A `user_version`
    /// higher than this build knows (a newer build's file) is left alone.
    ///
    /// Also the start's write check: `user_version` is written even when nothing is pending
    /// (to the value it has), which needs the rollback journal next to the file, then rolled
    /// back. A folder or file that cannot be written, or a full disk, fails here, at start,
    /// rather than at the user's first change.
    fn migrate(conn: &Connection) -> rusqlite::Result<()> {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        let v: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        let done = usize::try_from(v).unwrap_or(0);
        let mut pending = false;
        for sql in MIGRATIONS.iter().skip(done) {
            tx.execute_batch(sql)?;
            pending = true;
        }
        tx.pragma_update(None, "user_version", v.max(SCHEMA_VERSION))?;
        if pending { tx.commit() } else { tx.rollback() }
    }

    /// Why the store was opened without writing (#593); `None` when it is writable.
    pub fn problem(&self) -> Option<StoreProblem> {
        self.problem
    }

    /// Refuses a change up front when the store cannot be written: for the paths that touch
    /// something else first (the keyring), which must not change for a row that cannot.
    pub fn ensure_writable(&self) -> AppResult<()> {
        match self.problem {
            Some(_) => Err(data_folder::refusal()),
            None => Ok(()),
        }
    }

    /// The notice of a store that could not be written at start. A state, not an event: every
    /// call (every window, a reload, a StrictMode double effect) gets the same answer.
    pub fn notice(&self) -> Option<DataFolderNotice> {
        let problem = self.problem?;
        Some(DataFolderNotice {
            problem,
            folder: self.folder.display().to_string(),
        })
    }

    /// Boards and document queries whose connection is gone (an older build deleted the
    /// connection and left them) are deleted. Best effort: a file this build cannot clean
    /// still opens.
    fn drop_orphans(conn: &Connection) {
        let _ = conn.execute(
            "DELETE FROM boards WHERE connection_id NOT IN (SELECT id FROM connections)",
            [],
        );
        let _ = conn.execute(
            "DELETE FROM mongo_queries WHERE connection_id NOT IN (SELECT id FROM connections)",
            [],
        );
        // Marks of keyring entries (#895) of a connection whose row is gone.
        let _ = conn.execute(
            "DELETE FROM keyring_typed_left WHERE connection_id NOT IN (SELECT id FROM connections)",
            [],
        );
    }

    /// Runs `f` on the store's connection (blocking; callers use `spawn_blocking`).
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
        let conn = self.lock()?;
        f(&conn)
    }

    /// Starts a write transaction with `BEGIN IMMEDIATE`: the write lock is taken at once,
    /// so a second writer (another instance of the app on the same `app.db`) waits for the
    /// busy timeout at the start instead of failing halfway on a lock upgrade. Dropped
    /// without `commit`, it rolls back. Every multi-statement write of the app store uses
    /// it, on the connection `with_conn` / `lock` hands out: the closure is synchronous (no
    /// `await`), the mutex is held until it returns, so nothing interleaves and a dropped
    /// future cannot leave the transaction open.
    pub(crate) fn write_tx(conn: &Connection) -> AppResult<Transaction<'_>> {
        Transaction::new_unchecked(conn, TransactionBehavior::Immediate).map_err(io_err)
    }

    fn lock(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| io_err("store lock poisoned"))
    }

    /// Parses a stored config. A config saved before SSL settings existed (no `ssl`
    /// key) gets the default mode for its host (`default_ssl_mode_for`), not the serde
    /// default: a remote host must not silently switch to unverified TLS. SQLite has
    /// no TLS and keeps the default.
    fn parse(json: &str) -> AppResult<ConnectionConfig> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(io_err)?;
        let legacy = value.get("ssl").is_none();
        let mut cfg: ConnectionConfig = serde_json::from_value(value).map_err(io_err)?;
        if legacy && cfg.kind != DriverKind::Sqlite {
            cfg.ssl.mode = default_ssl_mode_for(cfg.kind, &cfg.host, cfg.ssh.is_some());
        }
        Ok(cfg)
    }

    pub fn list(&self) -> AppResult<Vec<ConnectionConfig>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT config_json FROM connections ORDER BY name COLLATE NOCASE, id")
            .map_err(io_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(io_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(Self::parse(&row.map_err(io_err)?)?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> AppResult<ConnectionConfig> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT config_json FROM connections WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(io_err)?;
        match json {
            Some(j) => Self::parse(&j),
            None => Err(AppError::new(
                ErrorKind::NotFound,
                format!("connection {id} not found"),
            )),
        }
    }

    pub fn upsert(&self, cfg: &ConnectionConfig) -> AppResult<()> {
        let json = serde_json::to_string(cfg).map_err(io_err)?;
        let conn = self.lock()?;
        Self::upsert_on(&conn, cfg, &json)
    }

    fn upsert_on(conn: &Connection, cfg: &ConnectionConfig, json: &str) -> AppResult<()> {
        conn.execute(
            "INSERT INTO connections(id, name, config_json) VALUES(?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, config_json = excluded.config_json",
            params![cfg.id, cfg.name, json],
        )
        .map_err(io_err)?;
        Ok(())
    }

    /// [`Self::upsert`] for a connection saved from its form: the row and the end of its
    /// "rebuilt by the repair" state (#483) are written in one transaction, so a failure
    /// of the second leaves the row as it was.
    fn upsert_checked(&self, cfg: &ConnectionConfig) -> AppResult<()> {
        let json = serde_json::to_string(cfg).map_err(io_err)?;
        let conn = self.lock()?;
        let tx = Self::write_tx(&conn)?;
        Self::upsert_on(&tx, cfg, &json)?;
        tx.execute(
            "UPDATE secret_repairs SET rebuilt_host = NULL WHERE connection_id = ?1",
            params![cfg.id],
        )
        .map_err(io_err)?;
        tx.commit().map_err(io_err)
    }

    /// Remembers that connection `id` was rewritten without a password (`repaired`: its
    /// notice is due again) and / or may hold part of one (`check`: said once, then quiet).
    pub fn remember_repair(&self, id: &str, repaired: bool, check: bool) -> AppResult<()> {
        self.remember_rebuilt(id, repaired, check, None)
    }

    /// [`Self::remember_repair`], and for a connection rebuilt from an earlier cut-short
    /// import its new host: named apart in the notice, and not opened until saved again
    /// ([`Self::is_rebuilt`], [`REBUILT_CHECK`]).
    pub fn remember_rebuilt(&self, id: &str, repaired: bool, check: bool, host: Option<&str>) -> AppResult<()> {
        let conn = self.lock()?;
        if let Some(host) = host {
            conn.execute(
                "INSERT INTO secret_repairs(connection_id, repaired, needs_check, shown, rebuilt_host)
                 VALUES(?1, 1, 0, 0, ?2)
                 ON CONFLICT(connection_id) DO UPDATE SET repaired = 1, shown = 0, rebuilt_host = ?2",
                params![id, host],
            )
            .map_err(io_err)?;
            return Ok(());
        }
        let sql = if repaired {
            "INSERT INTO secret_repairs(connection_id, repaired, needs_check, shown) VALUES(?1, 1, ?2, 0)
             ON CONFLICT(connection_id) DO UPDATE SET
                 repaired = 1, needs_check = MAX(needs_check, excluded.needs_check), shown = 0"
        } else {
            "INSERT OR IGNORE INTO secret_repairs(connection_id, repaired, needs_check, shown) VALUES(?1, 0, ?2, 0)"
        };
        conn.execute(sql, params![id, check]).map_err(io_err)?;
        Ok(())
    }

    /// Whether connection `id` was rebuilt by the repair and not saved since (then it is not
    /// opened: [`REBUILT_CHECK`]).
    pub fn is_rebuilt(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM secret_repairs WHERE connection_id = ?1 AND rebuilt_host IS NOT NULL)",
            params![id],
            |r| r.get(0),
        )
        .map_err(io_err)
    }

    /// The names of the connections whose repair notice is due, marked shown: one window,
    /// once. Names only, never a value.
    pub fn take_repair_notice(&self) -> AppResult<RepairNotice> {
        let conn = self.lock()?;
        let tx = Self::write_tx(&conn)?;
        let mut notice = RepairNotice::default();
        {
            let mut stmt = tx
                .prepare(
                    "SELECT c.name, r.repaired, r.needs_check, r.rebuilt_host FROM secret_repairs r
                     JOIN connections c ON c.id = r.connection_id
                     WHERE r.shown = 0 ORDER BY c.name COLLATE NOCASE, c.id",
                )
                .map_err(io_err)?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, bool>(2)?, r.get::<_, Option<String>>(3)?))
                })
                .map_err(io_err)?;
            for row in rows {
                let (name, repaired, check, rebuilt_host) = row.map_err(io_err)?;
                if let Some(host) = rebuilt_host {
                    notice.rebuilt.push(RebuiltConnection { name: name.clone(), host });
                }
                if repaired {
                    notice.repaired.push(name.clone());
                }
                if check {
                    notice.check.push(name);
                }
            }
        }
        tx.execute("UPDATE secret_repairs SET shown = 1 WHERE shown = 0", [])
            .map_err(io_err)?;
        tx.commit().map_err(io_err)?;
        Ok(notice)
    }

    /// True when a connection `id` is saved.
    pub fn exists(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
            params![id],
            |r| r.get(0),
        )
        .map_err(io_err)
    }

    /// Deletes the connection, its workspaces in the stored session, its boards, its
    /// history and its document queries, in one transaction.
    pub fn delete(&self, id: &str) -> AppResult<()> {
        let conn = self.lock()?;
        let tx = Self::write_tx(&conn)?;
        // Its workspaces leave the stored session first (their tabs may hold SQL text the
        // user typed); on failure the connection stays, so the delete can be retried.
        crate::session_state::forget_connection(&tx, id)?;
        // Its boards go with it (their queries may hold values, like the history).
        tx.execute("DELETE FROM boards WHERE connection_id = ?1", params![id])
            .map_err(io_err)?;
        tx.execute("DELETE FROM secret_repairs WHERE connection_id = ?1", params![id])
            .map_err(io_err)?;
        tx.execute("DELETE FROM connections WHERE id = ?1", params![id])
            .map_err(io_err)?;
        // The history of a connection goes with it (it may hold sensitive values).
        tx.execute(
            "DELETE FROM query_history WHERE connection_id = ?1",
            params![id],
        )
        .map_err(io_err)?;
        // So do its recent and favorite document queries (no foreign key: app.db does not
        // turn `foreign_keys` on).
        tx.execute(
            "DELETE FROM mongo_queries WHERE connection_id = ?1",
            params![id],
        )
        .map_err(io_err)?;
        tx.commit().map_err(io_err)
    }
}

/// A host with a character no host holds (#483): a user info, a path, a query or fragment, a
/// parameter (`;`, `=`, `&`), a backslash, white space or a control character. Such a host is
/// a URL, `user:password@host` or a connection string typed in a host field: saved, its
/// password would sit in `app.db` and in the connection list (`NOT_A_HOST` in `urlParts.ts`).
fn not_a_host(text: &str) -> bool {
    text.trim().chars().any(|c| {
        matches!(c, '@' | '/' | '\\' | ';' | '?' | '#' | '=' | '&') || c.is_whitespace() || c.is_control()
    })
}

/// Refusal of a connection's host that is not one ([`host_problem`]): fixed text, nothing of the host.
pub const HOST_ONLY: &str = "the host must be a server name or an IP address only, without a user, a password, a path or a space: enter the user and the password in their own fields";
/// The same for the SSH host.
pub const SSH_HOST_ONLY: &str = "the SSH host must be a host name, an IP address or a ~/.ssh/config alias only, without a user, a password, a path or a space";
/// The same for MongoDB's other hosts.
pub const MONGO_HOSTS_ONLY: &str = "the other MongoDB hosts must be host:port entries only, without a user, a password, a path or a space";

/// Why `cfg` cannot be saved, tested or opened because of a host that is not one (#483):
/// its host, its SSH host or one of MongoDB's other hosts. A PostgreSQL host may be the
/// directory of its Unix socket (a path, but never a user info); SQLite has no host.
pub fn host_problem(cfg: &ConnectionConfig) -> Option<&'static str> {
    if cfg.kind == DriverKind::Sqlite {
        return None;
    }
    let host = cfg.host.trim();
    let bad = if cfg.kind == DriverKind::Postgres && host.starts_with('/') {
        host.chars().any(|c| c == '@' || c.is_control())
    } else {
        not_a_host(host)
    };
    if bad {
        return Some(HOST_ONLY);
    }
    if cfg.ssh.as_ref().is_some_and(|s| not_a_host(&s.host)) {
        return Some(SSH_HOST_ONLY);
    }
    if cfg.mongo.as_ref().is_some_and(|m| m.extra_hosts.iter().any(|h| not_a_host(h))) {
        return Some(MONGO_HOSTS_ONLY);
    }
    None
}

/// `s` percent-decoded; as written when an escape is malformed or the bytes are not UTF-8.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |j: usize| b.get(j).and_then(|&c| (c as char).to_digit(16));
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let (Some(h), Some(l)) = (hex(i + 1), hex(i + 2)) else {
            return s.to_string();
        };
        out.push((h * 16 + l) as u8);
        i += 3;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// What a host field holding `[scheme://][user[:password]@]host[:port][/database…]` meant.
struct HostText {
    host: String,
    port: Option<u16>,
    user: Option<String>,
    password: Option<String>,
    database: Option<String>,
    /// No user info was found, yet a raw "@" follows the host outside a parameter's value (in
    /// the path, the fragment or a parameter's name): what is left of a password cut short.
    /// The host read is then a guess.
    stray: bool,
}

/// `text` without a leading `scheme://`.
fn without_scheme(text: &str) -> &str {
    match text.split_once("://") {
        Some((scheme, rest))
            if scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                && scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) =>
        {
            rest
        }
        _ => text,
    }
}

/// `host`, `host:port`, `[v6]` or `[v6]:port` as host and port.
fn split_port(hostport: &str) -> (String, Option<u16>) {
    if let Some((v6, after)) = hostport.strip_prefix('[').and_then(|r| r.split_once(']')) {
        return (v6.to_string(), after.strip_prefix(':').and_then(|p| p.parse().ok()));
    }
    match hostport.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            (h.to_string(), p.parse().ok())
        }
        _ => (hostport.to_string(), None),
    }
}

/// `host`, `host:port`, `[v6]` or `[v6]:port` (SQL Server's `host,port` too): an authority
/// without user info (`isHostPort` in `connectionUrl.ts`).
fn is_host_port(authority: &str) -> bool {
    let rest = if let Some(inner) = authority.strip_prefix('[') {
        match inner.split_once(']') {
            Some((_, after)) => after,
            None => return false,
        }
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        if authority[..end].contains(['[', ']', '@']) {
            return false;
        }
        &authority[end..]
    };
    rest.is_empty()
        || rest
            .strip_prefix(':')
            .is_some_and(|p| p.bytes().all(|b| b.is_ascii_digit()))
}

/// Where the user info of `rest` (a URL's text after the scheme) ends, as `userInfoEnd` of
/// `urlParts.ts` reads it with `isHostPort`: the authority's last "@"; with none, a host[:port]
/// authority has no user info, whatever follows (`h:27017/?appName=a@b`, `h/x?ssh=me@b`), and
/// only a text starting `name:` ends at its first "@" (a password holding a raw "/", "?" or
/// "#"). Both sides read the cases of `src/lib/user-info-cases.json`.
fn user_info_end(rest: &str) -> Option<usize> {
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if let Some(at) = authority.rfind('@') {
        return Some(at);
    }
    if is_host_port(authority) {
        return None;
    }
    let colon = rest.find([':', '@', '/', '?', '#'])?;
    if !rest[colon..].starts_with(':') {
        return None;
    }
    rest[colon..].find('@').map(|i| colon + i)
}

/// The parts of a host field that holds an "@" (`[scheme://][user[:password]@]host…`): the
/// user info as [`user_info_end`] finds it; without one, the host and port of the authority
/// and no password. `None` without an "@".
fn host_text(text: &str) -> Option<HostText> {
    let rest = without_scheme(text.trim());
    if !rest.contains('@') {
        return None;
    }
    let (userinfo, after, stray) = match user_info_end(rest) {
        Some(at) => (&rest[..at], &rest[at + 1..], false),
        None => ("", rest, stray_at(rest)),
    };
    let end = after.find(['/', '?', '#', ';']).unwrap_or(after.len());
    let (host, port) = split_port(&after[..end]);
    let database = after[end..]
        .strip_prefix('/')
        .map(|p| &p[..p.find(['?', '#', ';']).unwrap_or(p.len())])
        .filter(|d| !d.is_empty())
        .map(percent_decode);
    let (user, password) = match userinfo.split_once(':') {
        Some((u, p)) => (u, Some(p)),
        None => (userinfo, None),
    };
    Some(HostText {
        host,
        port,
        user: (!user.is_empty()).then(|| percent_decode(user)),
        password: password.filter(|p| !p.is_empty()).map(percent_decode),
        database,
        stray,
    })
}

/// Whether `rest` (a text without user info) has a raw "@" after its host outside a
/// parameter's value: in the path, the fragment, a parameter's name or a pair without "="
/// (`rawAtAfterHost` of `urlParts.ts`, every value free).
fn stray_at(rest: &str) -> bool {
    let tail = &rest[rest.find(['/', '?', '#']).unwrap_or(rest.len())..];
    let (before_fragment, fragment) = tail.split_once('#').unwrap_or((tail, ""));
    let (path, query) = before_fragment.split_once('?').unwrap_or((before_fragment, ""));
    path.contains('@')
        || fragment.contains('@')
        || query.split('&').any(|pair| pair.split('=').next().is_some_and(|name| name.contains('@')))
}

/// The words of a parameter name: split at `_ - .` and where a lower-case letter or a digit
/// meets an upper-case one (`sslPassword`, `api_key`).
fn name_words(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut prev_lower = false;
    for c in name.chars() {
        if !c.is_ascii_alphanumeric() {
            words.push(String::new());
            prev_lower = false;
            continue;
        }
        if c.is_ascii_uppercase() && prev_lower {
            words.push(String::new());
        }
        prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        if let Some(w) = words.last_mut() {
            w.push(c.to_ascii_lowercase());
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

/// Whether a parameter's name says it carries a secret (`isSecretParam` in `urlParts.ts`,
/// cases shared in `src/lib/user-info-cases.json`): one of its whole words is a secret's
/// (`password`, `pwd`, `token`, `key`…), or the whole name is libpq's `sslpassword`; never a
/// name whose last word is `file` or `path`, nor a word that merely contains one
/// (`Passport`, `Bypass`).
fn is_secret_name(name: &str) -> bool {
    const WORDS: [&str; 14] = [
        "password", "passwd", "pass", "pwd", "passphrase", "secret", "token", "key", "apikey",
        "accesskey", "privatekey", "credential", "credentials", "sslpassword",
    ];
    let words = name_words(name);
    if words.last().is_some_and(|w| w == "file" || w == "path") {
        return false;
    }
    words.iter().any(|w| WORDS.contains(&w.as_str()))
}

/// `text` without its `name=value` parameters whose name is a secret's (`;password=…`,
/// `?pwd=…`, `&token=…`; the name one word), and the first such value.
fn strip_secret_params(text: &str) -> (String, Option<String>) {
    let mut out = String::new();
    let mut found = None;
    let mut rest = text;
    loop {
        let end = rest.find([';', '&', '?']).unwrap_or(rest.len());
        let part = &rest[..end];
        let secret = part.split_once('=').filter(|(name, _)| {
            let name = name.trim();
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
                && is_secret_name(name)
        });
        match secret {
            Some((_, value)) => {
                found = found.or_else(|| Some(percent_decode(value.trim())));
            }
            None => out.push_str(part),
        }
        if end == rest.len() {
            break;
        }
        out.push_str(&rest[end..end + 1]);
        rest = &rest[end + 1..];
    }
    if found.is_none() {
        return (text.to_string(), None);
    }
    let cleaned = out.trim_end_matches([';', '&', '?']).to_string();
    (cleaned, found)
}

/// `text` with the password of any URL user info in it removed (`scheme://user:pw@…` →
/// `scheme://user@…`), and the first password removed.
fn strip_url_password(text: &str) -> (String, Option<String>) {
    let mut out = text.to_string();
    let mut found = None;
    let mut from = 0;
    while let Some(i) = out[from..].find("://").map(|i| from + i + 3) {
        let rest = &out[i..];
        let authority = rest.find(['/', '?', '#', ' ']).unwrap_or(rest.len());
        let cut = rest[..authority].rfind('@').and_then(|at| {
            let colon = rest[..at].find(':')?;
            (colon + 1 < at).then_some((colon, at))
        });
        match cut {
            Some((colon, at)) => {
                found = found.or_else(|| Some(percent_decode(&rest[colon + 1..at])));
                out.replace_range(i + colon..i + at, "");
                from = i + colon;
            }
            None => from = i,
        }
    }
    (out, found)
}

/// `text` (a host, a user, a database: fields a connection string can end up in) without a
/// URL's password nor secret parameters; what was removed goes to `found`.
fn scrub_text(text: &mut String, found: &mut Option<String>) {
    let (t, a) = strip_url_password(text);
    let (t, b) = strip_secret_params(&t);
    *found = found.take().or(a).or(b);
    *text = t;
}

/// `text` (a name, a group, an option's value: free text no import wrote `name=value` into)
/// without a URL's password; the password is dropped, never kept (#483 review).
fn scrub_free_text(text: &mut String) -> bool {
    let (t, found) = strip_url_password(text);
    *text = t;
    found.is_some()
}

/// A secret found in a saved field of a connection, by where it goes.
#[derive(Default)]
struct Found {
    db: Option<String>,
    ssh: Option<String>,
    /// A password was cut out of a field it cannot be taken from (name, group, option, a
    /// SQLite path): dropped, said in the notice.
    dropped: bool,
    /// A field may hold part of a password and was left as it is: said in the notice.
    check: bool,
    /// The host was read from a text whose user info could not be told apart (`HostText::stray`).
    guessed_host: bool,
    /// The connection as an earlier cut-short import meant it, and the password
    /// ([`cut_short_import`]): applied only when no password is stored for it yet.
    cut_short: Option<(ConnectionConfig, String)>,
}

/// Whether `host` (the rest of a database written by an earlier import) is a server name a
/// URL could have held: a dotted name, `localhost`, or a bracketed IPv6 literal.
fn looks_like_server(host: &str) -> bool {
    !host.is_empty()
        && !not_a_host(host)
        && (host.contains('.') || host.eq_ignore_ascii_case("localhost") || host.contains(':'))
}

/// The trace an earlier import left of `scheme://user:1234/<rest of password>@host[:port][/db]`
/// (review of #558): host = the user, port = the password's digits, no user, database =
/// `<rest>@host[:port][/db]`. `c` with its host, port, user and database restored, and the
/// password; `None` for any other connection.
///
/// Only when the old host cannot be a server (it was the user name: no dot, not `localhost`,
/// not an IP literal), so that a working connection to a database named like `ops@example.com`
/// is never moved (review of #586); the caller applies it only when no password is stored yet.
fn cut_short_import(c: &ConnectionConfig) -> Option<(ConnectionConfig, String)> {
    let database = c.database.as_deref()?;
    if c.kind == DriverKind::Sqlite
        || !c.user.is_empty()
        || c.host.is_empty()
        || not_a_host(&c.host)
        || looks_like_server(&c.host)
        || c.host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let at = database.rfind('@')?;
    let (rest_of_password, after) = (&database[..at], &database[at + 1..]);
    let (hostport, db) = after.split_once('/').unwrap_or((after, ""));
    let (host, port) = split_port(hostport);
    if rest_of_password.is_empty() || !looks_like_server(&host) {
        return None;
    }
    let password = format!("{}/{rest_of_password}", c.port);
    let mut fixed = c.clone();
    fixed.user = std::mem::take(&mut fixed.host);
    fixed.host = host;
    fixed.port = port.unwrap_or(default_port(c.kind));
    fixed.database = (!db.is_empty()).then(|| db.to_string());
    Some((fixed, password))
}

/// The default port of a network engine (as the form's).
fn default_port(kind: DriverKind) -> u16 {
    match kind {
        DriverKind::Postgres => 5432,
        DriverKind::MySql | DriverKind::MariaDb => 3306,
        DriverKind::SqlServer => 1433,
        DriverKind::ClickHouse => 8123,
        DriverKind::MongoDb => 27017,
        DriverKind::Redis => 6379,
        DriverKind::Sqlite => 0,
    }
}

/// A SQLite path an earlier import wrote from `sqlite://user:1234/<rest of password>@x/path`:
/// `/<rest>@x/path`, the "@" in its first part. The path without that part when no file is
/// there (a real path may hold an "@": then it is only said); `None` for any other path.
fn sqlite_cut_short(path: &str) -> Option<Option<String>> {
    let (first, rest) = path.strip_prefix('/')?.split_once('/')?;
    if !first.contains('@') {
        return None;
    }
    let exists = Path::new(path).exists();
    Some((!exists && !rest.is_empty()).then(|| format!("/{rest}")))
}

/// `cfg` without any secret in its saved fields (#483): a host field holding a user info
/// becomes its host (its port, user and database filling those the connection lacks); a
/// URL's password or a secret parameter is cut out of the host, user and database fields; a
/// name, a group or an option loses only a URL's password; the trace of a password cut short
/// by an earlier import is read back ([`cut_short_import`], [`sqlite_cut_short`]).
fn scrub(cfg: &ConnectionConfig) -> (ConnectionConfig, Found) {
    let mut c = cfg.clone();
    let mut found = Found::default();
    if c.kind != DriverKind::Sqlite
        && let Some(h) = host_text(&c.host)
    {
        c.host = h.host;
        c.port = h.port.unwrap_or(c.port);
        if c.user.is_empty() {
            c.user = h.user.unwrap_or_default();
        }
        if c.database.as_deref().unwrap_or_default().is_empty() && h.database.is_some() {
            c.database = h.database;
        }
        found.db = h.password;
        found.guessed_host = h.stray;
    }
    for text in [Some(&mut c.host), Some(&mut c.user), c.database.as_mut()].into_iter().flatten() {
        scrub_text(text, &mut found.db);
    }
    found.cut_short = cut_short_import(&c);
    if found.cut_short.is_none()
        && c.kind != DriverKind::Sqlite
        && c.user.is_empty()
        && c.database.as_deref().is_some_and(|d| d.contains('@'))
    {
        found.check = true;
    }
    for text in [Some(&mut c.name), c.group.as_mut()].into_iter().flatten() {
        found.dropped |= scrub_free_text(text);
    }
    if c.kind == DriverKind::Sqlite
        && let Some(path) = c.sqlite_path.clone()
        && let Some(cut) = sqlite_cut_short(&path)
    {
        match cut {
            Some(fixed) => {
                c.sqlite_path = Some(fixed);
                found.dropped = true;
            }
            None => found.check = true,
        }
    }
    if let Some(m) = c.mongo.as_mut() {
        for host in &mut m.extra_hosts {
            if let Some(h) = host_text(host) {
                *host = match h.port {
                    Some(p) if h.host.contains(':') => format!("[{}]:{p}", h.host),
                    Some(p) => format!("{}:{p}", h.host),
                    None => h.host,
                };
                found.db = found.db.take().or(h.password);
            }
        }
        for (_, value) in &mut m.options {
            found.dropped |= scrub_free_text(value);
        }
    }
    if let Some(s) = c.ssh.as_mut() {
        if let Some(h) = host_text(&s.host) {
            s.host = h.host;
            s.port = h.port.or(s.port);
            if s.user.as_deref().unwrap_or_default().is_empty() {
                s.user = h.user;
            }
            found.ssh = h.password;
        }
        scrub_text(&mut s.host, &mut found.ssh);
        if let Some(user) = s.user.as_mut() {
            scrub_text(user, &mut found.ssh);
        }
    }
    (c, found)
}

/// Where a secret found in a saved field goes: the keyring under `mode` Keyring or None (a
/// secret already stored there is kept), and the storage is then the keyring; without a
/// keyring, or under Ask, it is dropped and asked at each connect.
fn keep_found(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    key: &SecretKey,
    mode: PasswordMode,
    found: &str,
) -> PasswordMode {
    if mode == PasswordMode::Ask || !secrets.available() {
        return PasswordMode::Ask;
    }
    match secrets.get(key) {
        Ok(Some(_)) => PasswordMode::Keyring,
        // Read back before the row loses its copy: a locked or refusing keyring that says yes
        // without keeping it means the password is gone, and the connection asks for it.
        // The entry now holds what the row says: its mark (#895) goes, or a connect would
        // remove it; a mark that stays makes the connection ask.
        Ok(None) if secrets.set(key, found).is_ok() && secrets.get(key).ok().flatten().as_deref() == Some(found) => {
            if clear_typed_left(store, &key.connection_id, key.kind) {
                PasswordMode::Keyring
            } else {
                PasswordMode::Ask
            }
        }
        _ => PasswordMode::Ask,
    }
}

/// Whether a database password is stored for connection `id`, or cannot be known (no
/// keyring, an error): then it counts as stored.
fn db_secret_stored(secrets: &dyn SecretStore, id: &str) -> bool {
    !secrets.available() || !matches!(secrets.get(&SecretKey::new(id, SecretKind::DbPassword)), Ok(None))
}

/// What [`repair_leaked_secrets`] did: the ids of the connections rewritten without a
/// password, and of those left as they were that may hold part of one.
#[derive(Debug, Default, PartialEq)]
pub struct LeakRepair {
    pub repaired: Vec<String>,
    pub check: Vec<String>,
    /// Rebuilt from an earlier cut-short import (also in `repaired`).
    pub rebuilt: Vec<String>,
}

/// The notice of a repair (`connections_repair_notice`): connection NAMES, never a value.
#[derive(Debug, Default, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RepairNotice {
    /// A password stored in clear in their settings was moved to the keyring or removed.
    pub repaired: Vec<String>,
    /// Their settings may hold part of a password: to check by hand.
    pub check: Vec<String>,
    /// Their host, user and database were rebuilt from an earlier cut-short import: to check
    /// before connecting (they are not opened until saved again).
    pub rebuilt: Vec<RebuiltConnection>,
}

/// A connection rebuilt by the repair: its name and its new host (never a secret).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RebuiltConnection {
    pub name: String,
    pub host: String,
}

/// Why a connection rebuilt by the repair is not opened before it is saved again: fixed text.
pub const REBUILT_CHECK: &str = "this connection was rebuilt from a connection URL imported by an earlier version: check its host, user and database in its form and save it before connecting";

/// Repairs the saved connections that hold a password in a saved field (#483: a URL typed
/// or pasted in a host field by an earlier build, a password cut into a database): each such
/// field is rewritten without it ([`scrub`]), the secret moved to the keyring when it can be,
/// else dropped and the connection set to ask for it. The rows are rewritten in place
/// (`secure_delete` erases the old ones) and remembered for the one-time notice
/// ([`ConnectionStore::take_repair_notice`]). Nothing is logged.
pub fn repair_leaked_secrets(store: &ConnectionStore, secrets: &dyn SecretStore) -> AppResult<LeakRepair> {
    let mut out = LeakRepair::default();
    // A store that cannot be written keeps its rows as they are: the repair runs at the next
    // start that can write them, never half-done with the keyring (#593).
    if store.problem().is_some() {
        return Ok(out);
    }
    for cfg in store.list()? {
        let (mut fixed, mut found) = scrub(&cfg);
        let mut rebuilt = None;
        if let Some((restored, password)) = found.cut_short.take() {
            // Only a connection whose password lives in the keyring and is not stored yet: a
            // stored one, or one typed at each connect, would go to a host this repair rebuilt.
            if fixed.password_mode != PasswordMode::Keyring || db_secret_stored(secrets, &cfg.id) {
                found.check = true;
            } else {
                fixed = restored;
                found.db = found.db.take().or(Some(password));
                found.guessed_host = false;
                rebuilt = Some(fixed.host.clone());
            }
        }
        if found.guessed_host {
            found.check = true;
            if fixed.password_mode == PasswordMode::Keyring {
                fixed.password_mode = PasswordMode::Ask;
            }
        }
        if fixed == cfg {
            if found.check {
                store.remember_repair(&cfg.id, false, true)?;
                out.check.push(cfg.id);
            }
            continue;
        }
        if fixed.kind != DriverKind::Sqlite {
            if let Some(pw) = &found.db {
                let key = SecretKey::new(fixed.id.clone(), SecretKind::DbPassword);
                fixed.password_mode = keep_found(store, secrets, &key, fixed.password_mode, pw);
            }
            if let (Some(pw), Some(ssh)) = (&found.ssh, fixed.ssh.as_mut())
                && ssh.auth == SshAuth::Password
            {
                let key = SecretKey::new(fixed.id.clone(), SecretKind::SshPassword);
                ssh.secret_mode = keep_found(store, secrets, &key, ssh.secret_mode, pw);
            }
        }
        store.upsert(&fixed)?;
        // Said only when a password was found (moved or removed), not for a host merely tidied;
        // a row to check is said in the same start, changed or not.
        let repaired = found.db.is_some() || found.ssh.is_some() || found.dropped;
        if let Some(host) = &rebuilt {
            store.remember_rebuilt(&fixed.id, true, false, Some(host))?;
            out.rebuilt.push(fixed.id.clone());
        } else if repaired || found.check {
            store.remember_repair(&fixed.id, repaired, found.check)?;
        }
        if found.check {
            out.check.push(fixed.id.clone());
        }
        if repaired {
            out.repaired.push(fixed.id);
        }
    }
    Ok(out)
}

/// True when both configs designate the same server account, reached through the same
/// SSH target with the same TLS settings (the import's duplicate check). Whether a stored
/// keyring secret may be used for an edited config is `secret_follows`.
pub fn same_identity(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    same_target(a, b) && a.ssl == b.ssl
}

/// The strength of a TLS mode, weakest first (libpq's order): `disable` sends in clear,
/// `prefer` may fall back to clear, `require` encrypts without checking the certificate,
/// `verify-ca` checks the chain, `verify-full` the chain and the host name.
fn tls_rank(mode: SslMode) -> u8 {
    match mode {
        SslMode::Disable => 0,
        SslMode::Prefer => 1,
        SslMode::Require => 2,
        SslMode::VerifyCa => 3,
        SslMode::VerifyFull => 4,
    }
}

/// Whether `next`'s TLS settings may accept a server that `stored`'s refused (#597): a
/// weaker mode, or another CA file while `stored` verifies certificates (a CA file
/// replaces the system roots, `tls::root_store`: changing it, or going back to the system
/// roots, trusts other servers). A stronger mode or another client certificate or key
/// accepts no server the stored settings refused.
fn tls_weaker(stored: &SslConfig, next: &SslConfig) -> bool {
    tls_rank(next.mode) < tls_rank(stored.mode)
        || (tls_rank(stored.mode) >= tls_rank(SslMode::VerifyCa) && next.ca_file != stored.ca_file)
}

/// Whether the stored keyring secret `kind` of `stored` may be used for (and kept by) the
/// config `next` (#597). Always the same server account through the same SSH target
/// (`same_target`); then:
/// - an SSH secret goes to the SSH server, which the database's TLS does not protect: TLS
///   is not part of its rule;
/// - the DB password follows TLS settings that accept no server the stored ones refused
///   (`tls_weaker`). Otherwise it is released only by the user typing it again (a typed
///   password is the user's own, sent where the form says): a mode lowered by a URL, an
///   import or a prompt never sends the stored password to a server it was not stored
///   for (#567).
pub fn secret_follows(stored: &ConnectionConfig, next: &ConnectionConfig, kind: SecretKind) -> bool {
    same_target(stored, next)
        && (kind != SecretKind::DbPassword || !tls_weaker(&stored.ssl, &next.ssl))
}

/// True when both configs designate the same server account through the same SSH target,
/// whatever their TLS settings. For MongoDB the servers are the whole topology (SRV record
/// or not, the other hosts) and the account includes how the password is sent (SCRAM, or
/// PLAIN, which sends it in clear inside the connection), #597.
pub fn same_target(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    Target::of(a) == Target::of(b)
}

/// Host, port, user, auth method and key file of the SSH server, in a [`Target`].
type SshTarget<'a> = (&'a str, Option<u16>, Option<&'a str>, SshAuth, Option<&'a str>);

/// What [`same_target`] compares of a config, and nothing else: the server account (engine,
/// host or socket, port, user, configured database, SQLite file, MongoDB topology and
/// mechanism) and the SSH server it is reached through. TLS settings are not part of it.
#[derive(PartialEq, Serialize)]
struct Target<'a> {
    kind: DriverKind,
    host: &'a str,
    port: u16,
    user: &'a str,
    database: Option<&'a str>,
    sqlite_path: Option<&'a str>,
    ssh: Option<SshTarget<'a>>,
    /// SRV record or not, the other hosts, the auth mechanism.
    mongo: Option<(bool, &'a [String], MongoAuth)>,
}

impl<'a> Target<'a> {
    fn of(c: &'a ConnectionConfig) -> Self {
        Self {
            kind: c.kind,
            host: &c.host,
            port: c.port,
            user: &c.user,
            database: c.database.as_deref(),
            sqlite_path: c.sqlite_path.as_deref(),
            ssh: c.ssh.as_ref().map(|s| {
                (
                    s.host.as_str(),
                    s.port,
                    s.user.as_deref(),
                    s.auth,
                    s.key_file.as_deref(),
                )
            }),
            // A MongoDB row stored without settings is the default topology: the form sends
            // those back, and that is not another target (#991).
            mongo: match (&c.mongo, c.kind) {
                (Some(m), _) => Some((m.srv, m.extra_hosts.as_slice(), m.auth_mechanism)),
                (None, DriverKind::MongoDb) => Some((false, &[], MongoAuth::Default)),
                (None, _) => None,
            },
        }
    }
}

/// An opaque name of `cfg`'s target (#768): equal for two configs exactly when
/// [`same_target`] holds (a SHA-256 of what it compares, in hex). A workspace reports it
/// (`WorkspaceInfo.target`) and a table tab sends back the one it was opened on with its
/// commits, so that changes made on one server are never written to another one that the
/// saved connection was edited to reach.
pub fn target_id(cfg: &ConnectionConfig) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    // A tuple of fixed fields in JSON: no two different targets serialize alike.
    let json = serde_json::to_vec(&Target::of(cfg)).expect("a target always serializes");
    Sha256::digest(&json)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Whether the row `prev` kept a secret of `kind` in the keyring: only then can the keyring
/// hold an entry for it (#778). A SQLite row never owns a database password (#849).
fn keeps_in_keyring(prev: &ConnectionConfig, kind: SecretKind) -> bool {
    match kind {
        SecretKind::DbPassword => {
            prev.kind != DriverKind::Sqlite && prev.password_mode == PasswordMode::Keyring
        }
        _ => prev
            .ssh
            .as_ref()
            // Either kind: a stale entry of the other auth method is cleaned up too.
            .is_some_and(|s| s.secret_mode == PasswordMode::Keyring),
    }
}

/// Whether the row `cfg` uses an entry of `kind` in the keyring, strictly: only the secret of
/// its own SSH auth method counts, where [`keeps_in_keyring`] also tolerates the other one
/// (a save cleans that one up). What the keyring sweep (`keyring_sweep.rs`) never deletes.
pub(crate) fn owns_in_keyring(cfg: &ConnectionConfig, kind: SecretKind) -> bool {
    match kind {
        SecretKind::DbPassword => keeps_in_keyring(cfg, kind),
        _ => cfg.ssh.as_ref().is_some_and(|s| s.secret_mode == PasswordMode::Keyring && s.secret_kind() == Some(kind)),
    }
}

/// Saves `cfg` (assigning an id when empty), its DB password per `password_mode` and
/// its SSH secret per `ssh.secret_mode` (`SshPassword` for password auth,
/// `SshPassphrase` for key auth; the other kind is removed, and both are removed
/// without SSH or with the agent).
///
/// Keyring mode without a new secret keeps the stored one, but only when it follows the
/// edit (`secret_follows`); otherwise the secret is required again (Auth "password
/// required", then "ssh password required" / "ssh passphrase required"; nothing is
/// modified), so a secret never follows an edit to another host, account or SSH server,
/// nor the DB password TLS settings that accept a server the stored ones refused.
///
/// SQLite has no password nor tunnel: the mode is forced to `None`, `ssh` is dropped,
/// any secret is ignored and the keyring is never required (stale secrets are removed
/// best-effort).
///
/// A new connection (empty id) owns no secret yet: nothing is removed, so saving one
/// without secrets never needs the keyring.
pub fn save_connection(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    mut cfg: ConnectionConfig,
    password: Option<String>,
    ssh_secret: Option<String>,
) -> AppResult<ConnectionConfig> {
    // Before the keyring: a store that cannot be written must not get its secrets changed
    // for a row it will refuse (#593).
    store.ensure_writable()?;
    // Every path that saves (the form, an import) goes through here: a host that is not one
    // would put a typed URL's password in `app.db` (#483).
    if let Some(message) = host_problem(&cfg) {
        return Err(AppError::new(ErrorKind::Invalid, message));
    }
    if cfg.kind == DriverKind::Sqlite {
        cfg.password_mode = PasswordMode::None;
        cfg.ssh = None;
        let fresh = cfg.id.is_empty();
        if fresh {
            cfg.id = uuid::Uuid::new_v4().to_string();
        }
        let previous_row = if fresh { None } else { store.get(&cfg.id).ok() };
        // The row first (#751): a failed write leaves the previous connection and its
        // secrets as they were; once it is SQLite, its old secrets are unused, so a removal
        // that fails leaves a stale entry, never a broken connection.
        store.upsert(&cfg)?;
        if !fresh {
            for kind in SecretKind::ALL {
                // A row known to have kept nothing in the keyring has nothing to remove (#778).
                if previous_row.as_ref().is_some_and(|prev| !keeps_in_keyring(prev, kind)) {
                    continue;
                }
                let _ = secrets.delete(&SecretKey::new(cfg.id.clone(), kind));
            }
        }
        return Ok(cfg);
    }
    if let Some(ssh) = cfg.ssh.as_mut()
        && ssh.auth == SshAuth::Agent
    {
        ssh.secret_mode = PasswordMode::None;
    }
    let keeps_db = cfg.password_mode == PasswordMode::Keyring && password.is_none();
    let keeps_ssh = cfg
        .ssh
        .as_ref()
        .is_some_and(|s| s.secret_mode == PasswordMode::Keyring && ssh_secret.is_none());
    let fresh = cfg.id.is_empty();
    if fresh {
        cfg.id = uuid::Uuid::new_v4().to_string();
    }
    // The row as it was: what the keyring may hold for this connection, and whether a kept
    // secret still follows the edit.
    let stored = if fresh {
        None
    } else {
        match store.get(&cfg.id) {
            Ok(stored) => Some(stored),
            Err(e) if e.kind == ErrorKind::NotFound => None,
            // A row that does not parse is overwritten by a save that keeps no secret, as before.
            Err(_) if !(keeps_db || keeps_ssh) => None,
            Err(e) => return Err(e),
        }
    };
    let may_hold = |kind: SecretKind| stored.as_ref().is_none_or(|prev| keeps_in_keyring(prev, kind));
    // What the next connect would really use (the wording of a restore that left a typed entry).
    let owns = |kind: SecretKind| stored.as_ref().is_none_or(|prev| owns_in_keyring(prev, kind));
    if !fresh
        && (keeps_db || keeps_ssh)
        && let Some(stored) = &stored
    {
        let follows = |kind| secret_follows(stored, &cfg, kind);
        // A row that kept nothing in the keyring cannot vouch for an entry found there (left
        // by an old failed save, possibly typed for another host): it is never kept (#778).
        if keeps_db && (!follows(SecretKind::DbPassword) || !may_hold(SecretKind::DbPassword)) {
            return Err(AppError::new(ErrorKind::Auth, "password required"));
        }
        // An SSH secret follows the same target whatever the TLS mode.
        if let Some(ssh) = &cfg.ssh
            && keeps_ssh
            && (!follows(SecretKind::SshPassword) || ssh.secret_kind().is_some_and(|k| !may_hold(k)))
        {
            return Err(ssh.secret_required());
        }
    }
    // A removal is only needed for a secret the previous row says it kept in the keyring
    // (#778): a save that sets and removes nothing never touches the keyring, so an Ask /
    // None connection saves without one. A row that cannot be read is not known to hold
    // nothing: every removal is tried, as before.
    // The keyring writes of this save: `Some` stores a typed secret, `None` removes one.
    let mut writes: Vec<(SecretKind, Option<&str>)> = Vec::new();
    match (cfg.password_mode, password.as_deref()) {
        (PasswordMode::Keyring, Some(pw)) => writes.push((SecretKind::DbPassword, Some(pw))),
        (PasswordMode::Keyring, None) => {}
        _ if fresh || !may_hold(SecretKind::DbPassword) => {}
        _ => writes.push((SecretKind::DbPassword, None)),
    }
    let own = cfg.ssh.as_ref().and_then(SshSettings::secret_kind);
    let ssh_mode = cfg.ssh.as_ref().map(|s| s.secret_mode);
    for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
        match (own == Some(kind), ssh_mode, ssh_secret.as_deref()) {
            (true, Some(PasswordMode::Keyring), Some(secret)) => writes.push((kind, Some(secret))),
            (true, Some(PasswordMode::Keyring), None) => {}
            _ if fresh || !may_hold(kind) => {}
            _ => writes.push((kind, None)),
        }
    }
    // The keyring is written before the row (#751), and what it held is kept in memory to
    // be put back when a later step fails, so a failed save leaves the row and the keyring
    // as they were. A crash between the two leaves the typed secret with the previous row:
    // the next connect sends it to the previous target (host, account, TLS settings), which
    // it was not typed for. The row-first order would instead send the stored secret to the
    // edited target, which #597 forbids; the typed one is the user's own. A new id held
    // nothing (known without the keyring).
    let kinds: Vec<SecretKind> = writes.iter().map(|(kind, _)| *kind).collect();
    let previous = if fresh {
        PreviousSecrets::empty(&cfg.id, &kinds)
    } else {
        PreviousSecrets::read(secrets, &cfg.id, &kinds)?
    };
    let mut done: Vec<(SecretKind, bool)> = Vec::new();
    for (kind, value) in &writes {
        let key = SecretKey::new(cfg.id.clone(), *kind);
        let written = match value {
            Some(v) => secrets.set(&key, v),
            // Nothing stored: nothing to remove (and nothing to put back).
            None if previous.held_nothing(*kind) => continue,
            None => secrets.delete(&key),
        };
        match written {
            Ok(()) => done.push((*kind, value.is_some())),
            // Only the writes that took place are undone: a refused write left its entry
            // as it was (each backend replaces or removes an entry in one call that takes
            // effect or not), so it is not touched, never removed.
            // A write that timed out may still take effect when the keyring answers (#386):
            // its id goes to the sweep too, row or no row.
            // A set that timed out on a saved connection is marked (#895): if it takes effect
            // and its undo fails, even after the app quit, the entry holds the value typed for
            // this failed save while the row keeps the previous target. A mark that cannot be
            // written is said in the save's error.
            Err(e) => {
                let mut unmarked = false;
                if e.keyring == Some(crate::error::KeyringUnanswered::TimedOut) {
                    crate::keyring_sweep::note_leftover(store, &cfg.id, crate::updates::now_ms());
                    if value.is_some() && stored.is_some() {
                        unmarked = mark_typed_left(store, &cfg.id, *kind).is_err();
                    }
                }
                note_unsaved(store, &cfg.id, fresh, &done);
                let mut err = previous.restore(secrets, &done, fresh, &owns, e);
                if unmarked {
                    err.message.push_str(&unmarked_note(*kind));
                }
                return Err(err);
            }
        }
    }
    // Saved from its form: a connection the repair rebuilt was checked (#483); the row and
    // that flag go in one transaction.
    if let Err(e) = store.upsert_checked(&cfg) {
        note_unsaved(store, &cfg.id, fresh, &done);
        return Err(previous.restore(secrets, &done, fresh, &owns, e));
    }
    // Each entry this save wrote, removed or found empty holds what the row says (#895). A
    // mark that cannot be cleared makes the next connect remove the entry: said to the user.
    if let Some(kind) = kinds.iter().copied().find(|kind| !clear_typed_left(store, &cfg.id, *kind)) {
        let name = secret_name(kind);
        return Err(AppError::new(
            ErrorKind::Io,
            format!("The connection was saved, but TableMax could not record that the keyring now holds its {name}: the next connect removes it and asks for it. Type the {name} again then, or save the connection again"),
        ));
    }
    Ok(cfg)
}

/// What a save's error adds when the mark of its timed-out set could not be written (#895).
fn unmarked_note(kind: SecretKind) -> String {
    let name = secret_name(kind);
    format!(
        ". TableMax could not record that the keyring may still save this {name}: if it does and the {name} cannot be removed, a connect after a restart sends it to this connection's current server without asking. Save the connection again once the keyring answers"
    )
}

/// Marks the keyring entry `kind` of connection `id` as possibly holding a value typed for a
/// save that failed (#895).
fn mark_typed_left(store: &ConnectionStore, id: &str, kind: SecretKind) -> AppResult<()> {
    store.with_conn(|c| {
        c.execute(
            "INSERT OR IGNORE INTO keyring_typed_left(connection_id, kind) VALUES(?1, ?2)",
            params![id, kind.as_str()],
        )
        .map(|_| ())
        .map_err(io_err)
    })
}

/// The entry holds what the app believes (a value it saved, or nothing): its mark goes.
/// False when a mark is (or may be) left: the next connect then removes the entry first.
fn clear_typed_left(store: &ConnectionStore, id: &str, kind: SecretKind) -> bool {
    let cleared = store.with_conn(|c| {
        c.execute(
            "DELETE FROM keyring_typed_left WHERE connection_id = ?1 AND kind = ?2",
            params![id, kind.as_str()],
        )
        .map_err(io_err)
    });
    cleared.is_ok() || matches!(typed_left_marked(store, id, kind), Ok(false))
}

/// The marks of a connection whose row is gone (#895). Best effort: the next start drops
/// what is left (`drop_orphans`).
fn drop_typed_left(store: &ConnectionStore, id: &str) {
    let _ = store.with_conn(|c| {
        c.execute("DELETE FROM keyring_typed_left WHERE connection_id = ?1", params![id]).map_err(io_err)
    });
}

/// Whether the keyring entry `kind` of connection `id` is marked (#895).
pub fn typed_left_marked(store: &ConnectionStore, id: &str, kind: SecretKind) -> AppResult<bool> {
    store.with_conn(|c| {
        c.query_row(
            "SELECT EXISTS(SELECT 1 FROM keyring_typed_left WHERE connection_id = ?1 AND kind = ?2)",
            params![id, kind.as_str()],
            |r| r.get(0),
        )
        .map_err(io_err)
    })
}

/// The keyring secret at `key`, for a connect (#895). A marked entry may hold a value typed
/// for a save that failed, not for the row's target: it is removed first (the connect then
/// finds nothing and asks), and while it cannot be, the read is refused with a message
/// saying so. A keyring that does not answer gives its own error. The caller holds the
/// identity lock.
pub fn read_keyring_secret(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    key: &SecretKey,
) -> AppResult<Option<String>> {
    if !typed_left_marked(store, &key.connection_id, key.kind)? {
        return secrets.get(key);
    }
    if let Err(e) = secrets.delete(key) {
        return Err(if e.keyring.is_some() { e } else { crate::secrets::typed_left_error(key.kind) });
    }
    // A mark that stays only makes the next connect remove the entry again.
    let _ = clear_typed_left(store, &key.connection_id, key.kind);
    Ok(None)
}

/// What the keyring holds for one secret after a failed save tried to put it back (#751).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Restored {
    /// As before the save.
    AsBefore,
    /// The previous value could not be written back (or could not be read before) and the
    /// entry is gone: the next connect asks for it.
    Removed,
    /// Neither: the entry holds the value typed for the failed save, and the next connect
    /// sends it with the previous settings without asking.
    TypedLeft,
}

/// The name of a secret kind in a message (never its value).
fn secret_name(kind: SecretKind) -> &'static str {
    match kind {
        SecretKind::DbPassword => "password",
        SecretKind::SshPassword => "SSH password",
        SecretKind::SshPassphrase => "SSH key passphrase",
    }
}

/// What the keyring held for a connection before a save changed it (#751), kept in memory
/// only, to be put back when the save fails. Never written, logged or returned; its
/// `Debug` is redacted. Its values are overwritten when it is dropped, best effort: the
/// copies made inside the keyring backend and the values typed for the save are not wiped.
struct PreviousSecrets {
    id: String,
    held: Vec<(SecretKind, Stored)>,
}

impl std::fmt::Debug for PreviousSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PreviousSecrets(<redacted>)")
    }
}

impl Drop for PreviousSecrets {
    fn drop(&mut self) {
        for (_, stored) in &mut self.held {
            if let Stored::Value(v) = std::mem::replace(stored, Stored::Nothing) {
                // Best effort without a dependency: the buffer is zeroed before it is freed.
                let mut bytes = v.into_bytes();
                bytes.fill(0);
                std::hint::black_box(&bytes);
            }
        }
    }
}

impl PreviousSecrets {
    /// A new connection's: it held nothing.
    fn empty(id: &str, kinds: &[SecretKind]) -> Self {
        Self {
            id: id.to_string(),
            held: kinds.iter().map(|kind| (*kind, Stored::Nothing)).collect(),
        }
    }

    /// Reads `kinds` of connection `id`. An entry that cannot be read back (bad data) is
    /// one there is nothing to put back for; a keyring that cannot be read at all stops the
    /// save before anything is changed (its writes would fail the same way).
    fn read(secrets: &dyn SecretStore, id: &str, kinds: &[SecretKind]) -> AppResult<Self> {
        let mut out = Self::empty(id, &[]);
        for kind in kinds {
            let stored = secrets.read_previous(&SecretKey::new(id, *kind))?;
            out.held.push((*kind, stored));
        }
        Ok(out)
    }

    /// Whether the keyring held no entry `kind` before the save.
    fn held_nothing(&self, kind: SecretKind) -> bool {
        self.held.iter().any(|(k, v)| *k == kind && matches!(v, Stored::Nothing))
    }

    /// Puts back the entry of each write in `done` (kind, `true` for a set, `false` for a
    /// removal), the writes that took place before the save failed with `cause`; no other
    /// entry is touched. `may_hold` says whether the row, which a failed save leaves as it was,
    /// may hold a secret of that kind: only then does a typed value left in the keyring get
    /// used by the next connect; otherwise the keyring sweep removes it (#850). Returns the error to report: `cause` itself when every entry is as
    /// before (or for a new connection, which has no row to use them), else a Secret error
    /// that says, per secret, what the keyring holds now. Names secrets, never values.
    fn restore(
        &self,
        secrets: &dyn SecretStore,
        done: &[(SecretKind, bool)],
        fresh: bool,
        may_hold: &dyn Fn(SecretKind) -> bool,
        cause: AppError,
    ) -> AppError {
        let mut said: Vec<String> = Vec::new();
        for (kind, was_set) in done {
            let key = SecretKey::new(self.id.clone(), *kind);
            let before = self.held.iter().find(|(k, _)| k == kind).map(|(_, v)| v);
            // A removal of a value that cannot be written back leaves the entry removed.
            let remove = |secrets: &dyn SecretStore| match (was_set, secrets.delete(&key)) {
                (false, _) | (true, Ok(())) => Restored::Removed,
                (true, Err(_)) => Restored::TypedLeft,
            };
            let outcome = match before {
                Some(Stored::Value(v)) if secrets.set(&key, v).is_ok() => Restored::AsBefore,
                Some(Stored::Value(_) | Stored::Unreadable) => remove(secrets),
                // Held nothing: only a set took place; its removal is the previous state.
                Some(Stored::Nothing) | None => match remove(secrets) {
                    Restored::Removed => Restored::AsBefore,
                    other => other,
                },
            };
            let name = secret_name(*kind);
            match outcome {
                _ if fresh => {}
                Restored::AsBefore => {}
                Restored::Removed => said.push(format!(
                    "the saved {name} of this connection could not be put back in the system keyring and was removed: type it again at the next connect"
                )),
                Restored::TypedLeft if may_hold(*kind) => said.push(format!(
                    "the {name} of this connection could not be put back in the system keyring as it was: it now holds the {name} you just typed, which the next connect will send with the previous settings; open the connection's settings and save it again with the right {name}, or switch it to ask every time"
                )),
                Restored::TypedLeft => said.push(format!(
                    "the {name} of this connection could not be put back in the system keyring as it was: the {name} you just typed was left there. This connection does not use it (its settings are unchanged); the next cleanup of the system keyring removes it, or you can remove it in your system keyring manager"
                )),
            }
        }
        if said.is_empty() {
            return cause;
        }
        AppError::new(ErrorKind::Secret, format!("{}; {}", cause.message, said.join("; ")))
    }
}

/// A new connection whose save failed after writing the keyring has no row: its id is kept for
/// the keyring sweep, in case the restore could not remove what was written (#850).
fn note_unsaved(store: &ConnectionStore, id: &str, fresh: bool, done: &[(SecretKind, bool)]) {
    if fresh && !done.is_empty() {
        crate::keyring_sweep::note_leftover(store, id, crate::updates::now_ms());
    }
}

/// Whether the row of `cfg` may hold any secret in the keyring: some kind it
/// `keeps_in_keyring`. A row that holds none is deleted without a working keyring (#849).
fn holds_keyring_secret(cfg: &ConnectionConfig) -> bool {
    SecretKind::ALL.iter().any(|&kind| keeps_in_keyring(cfg, kind))
}

pub fn delete_connection(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    id: &str,
) -> AppResult<()> {
    // Before the keyring: secrets deleted for a row the store then keeps would be lost (#593).
    store.ensure_writable()?;
    // A row that stores no keyring secret (Ask / None, SQLite) is deleted without a working
    // keyring: the removals below are best effort (#849). A row that holds one, or one that
    // cannot be read, keeps the strict rule: no secret is orphaned silently.
    let holds_secret = store.get(id).map_or(true, |c| holds_keyring_secret(&c));
    // Attempt every kind even if one fails; keep the row so the user can retry.
    let mut first_err: Option<AppError> = None;
    for kind in SecretKind::ALL {
        match secrets.delete(&SecretKey::new(id, kind)) {
            Ok(()) => {
                let _ = clear_typed_left(store, id, kind);
            }
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    let left_behind = first_err.is_some();
    if let Some(e) = first_err
        && holds_secret
    {
        return Err(e);
    }
    store.delete(id)?;
    drop_typed_left(store, id);
    // A removal that failed leaves an entry no row accounts for: the sweep retries it (#850).
    if left_behind {
        crate::keyring_sweep::note_leftover(store, id, crate::updates::now_ms());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tls::SslMode;
    use crate::secrets::MemorySecretStore;

    fn cfg(name: &str, mode: PasswordMode) -> ConnectionConfig {
        ConnectionConfig {
            id: String::new(),
            name: name.into(),
            color: "#fff".into(),
            env_tag: EnvTag::Dev,
            kind: DriverKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: "u".into(),
            database: Some("d".into()),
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

    fn ssh_settings(auth: SshAuth, mode: PasswordMode) -> SshSettings {
        SshSettings {
            host: "bastion.example.com".into(),
            port: Some(22),
            user: Some("deploy".into()),
            auth,
            key_file: (auth == SshAuth::Key).then(|| "/home/u/.ssh/id_ed25519".into()),
            secret_mode: mode,
        }
    }

    fn ssh_cfg(auth: SshAuth) -> ConnectionConfig {
        let mut c = cfg("tunnelled", PasswordMode::Keyring);
        c.ssh = Some(ssh_settings(auth, PasswordMode::Keyring));
        c
    }

    fn open(dir: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::open(&dir.path().join("sub").join("app.db")).unwrap()
    }

    /// Rows of `table` for connection `id`.
    fn count(store: &ConnectionStore, table: &str, id: &str) -> i64 {
        store
            .with_conn(|c| {
                c.query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE connection_id = ?1"),
                    params![id],
                    |r| r.get(0),
                )
                .map_err(io_err)
            })
            .unwrap()
    }

    /// Runs `sql` on the store (a fixture: rows, or a trigger that makes one write fail).
    fn exec(store: &ConnectionStore, sql: &str) {
        store.with_conn(|c| c.execute_batch(sql).map_err(io_err)).unwrap();
    }

    #[test]
    fn delete_is_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let c = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        let id = c.id.clone();
        exec(
            &store,
            &format!(
                "INSERT INTO boards(id, connection_id, name, json, updated_at) VALUES('b', '{id}', 'n', '{{}}', 1);
                 INSERT INTO secret_repairs(connection_id) VALUES('{id}');
                 INSERT INTO query_history(connection_id, sql, executed_at) VALUES('{id}', 'select 1', 1);
                 INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, used_at)
                     VALUES('{id}', 'd', 'c', '{{}}', 1);
                 INSERT INTO session_state(id, version, json, saved_at)
                     VALUES(1, 1, '{{\"version\":1,\"activeWorkspaceIndex\":null,\"workspaces\":[{{\"connectionId\":\"{id}\",\"tabs\":[]}}]}}', 1);"
            ),
        );
        // The LAST statement fails: every earlier one (session, boards, repairs, row, history)
        // must be undone.
        exec(
            &store,
            "CREATE TRIGGER no_mongo_delete BEFORE DELETE ON mongo_queries
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        assert!(store.delete(&id).is_err());
        assert_eq!(store.get(&id).unwrap().name, "a", "the row stays");
        for table in ["boards", "secret_repairs", "query_history", "mongo_queries"] {
            assert_eq!(count(&store, table, &id), 1, "{table} untouched");
        }
        let session = crate::session_state::load_session(&store).unwrap().unwrap();
        assert!(session.contains(&id), "the session still holds its workspace");
        // Without the failure the same call removes everything.
        exec(&store, "DROP TRIGGER no_mongo_delete");
        store.delete(&id).unwrap();
        assert!(!store.exists(&id).unwrap());
        for table in ["boards", "secret_repairs", "query_history", "mongo_queries"] {
            assert_eq!(count(&store, table, &id), 0, "{table} emptied");
        }
    }

    #[test]
    fn repair_notice_is_not_marked_shown_when_the_update_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let c = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        store.remember_repair(&c.id, true, false).unwrap();
        exec(
            &store,
            "CREATE TRIGGER no_shown BEFORE UPDATE ON secret_repairs
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        assert!(store.take_repair_notice().is_err());
        exec(&store, "DROP TRIGGER no_shown");
        assert_eq!(store.take_repair_notice().unwrap().repaired, ["a"], "still due");
        assert!(store.take_repair_notice().unwrap().repaired.is_empty(), "then shown once");
    }

    #[test]
    fn form_save_is_one_transaction_and_a_new_one_leaves_no_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let c = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        store.remember_rebuilt(&c.id, true, false, Some("new.example")).unwrap();
        exec(
            &store,
            "CREATE TRIGGER no_clear BEFORE UPDATE ON secret_repairs
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        // The row is written first, then the flag cleared: the failure must undo the row.
        let mut edited = c.clone();
        edited.name = "edited".into();
        assert!(save_connection(&store, &sec, edited, None, None).is_err());
        assert_eq!(store.get(&c.id).unwrap().name, "a", "the row is as it was");
        assert!(store.is_rebuilt(&c.id).unwrap());

        // A new connection whose row cannot be written leaves no secret under its new id.
        exec(
            &store,
            "CREATE TRIGGER no_insert BEFORE INSERT ON connections
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
        let fresh = cfg("b", PasswordMode::Keyring);
        assert!(save_connection(&store, &sec, fresh, Some("pw".into()), None).is_err());
        assert!(sec.is_empty(), "the secret written before the row is removed again");
    }

    /// A fake keyring that fails on demand (#751): every write of a `refused` kind, every
    /// `set` while `sets_refused` (a user who clicks Deny), the writes `script` says (`false`
    /// fails, one entry per write; empty script: all pass), and an entry of an `unreadable`
    /// kind cannot be read back.
    #[derive(Default)]
    struct Flaky {
        inner: MemorySecretStore,
        refused: Mutex<Vec<SecretKind>>,
        sets_refused: Mutex<bool>,
        script: Mutex<std::collections::VecDeque<bool>>,
        unreadable: Mutex<Vec<SecretKind>>,
    }

    impl Flaky {
        fn refuse(&self, kind: SecretKind) {
            self.refused.lock().unwrap().push(kind);
        }
        fn refuse_sets(&self) {
            *self.sets_refused.lock().unwrap() = true;
        }
        fn script(&self, writes: &[bool]) {
            *self.script.lock().unwrap() = writes.iter().copied().collect();
        }
        fn write(&self, key: &SecretKey, set: bool) -> AppResult<()> {
            let refused = self.refused.lock().unwrap().contains(&key.kind)
                || (set && *self.sets_refused.lock().unwrap());
            let scripted = self.script.lock().unwrap().pop_front().unwrap_or(true);
            if refused || !scripted {
                return Err(AppError::new(ErrorKind::Secret, "keyring set failed: injected"));
            }
            Ok(())
        }
        fn value(&self, id: &str, kind: SecretKind) -> Option<String> {
            self.inner.get(&SecretKey::new(id, kind)).unwrap()
        }
    }

    impl SecretStore for Flaky {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
            self.write(key, true)?;
            self.inner.set(key, value)
        }
        fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
            if self.unreadable.lock().unwrap().contains(&key.kind) && self.inner.get(key)?.is_some() {
                return Err(AppError::new(ErrorKind::Secret, "keyring get failed: injected bad data"));
            }
            self.inner.get(key)
        }
        fn read_previous(&self, key: &SecretKey) -> AppResult<crate::secrets::Stored> {
            if self.unreadable.lock().unwrap().contains(&key.kind) && self.inner.get(key)?.is_some() {
                return Ok(crate::secrets::Stored::Unreadable);
            }
            Ok(self.inner.get(key)?.map_or(crate::secrets::Stored::Nothing, crate::secrets::Stored::Value))
        }
        fn delete(&self, key: &SecretKey) -> AppResult<()> {
            self.write(key, false)?;
            self.inner.delete(key)
        }
    }

    /// Makes every later write of a connection row fail, as a full disk or a lock would.
    fn refuse_row_writes(store: &ConnectionStore) {
        exec(
            store,
            "CREATE TRIGGER no_update BEFORE UPDATE ON connections
             BEGIN SELECT RAISE(ABORT, 'injected'); END;
             CREATE TRIGGER no_insert BEFORE INSERT ON connections
             BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        );
    }

    /// A saved tunnelled connection with every secret of `auth` in the keyring.
    fn saved_with_secrets(store: &ConnectionStore, sec: &dyn SecretStore, auth: SshAuth) -> ConnectionConfig {
        save_connection(store, sec, ssh_cfg(auth), Some("old-db".into()), Some("old-ssh".into())).unwrap()
    }

    #[test]
    fn failed_row_write_of_an_edit_keeps_the_previous_secrets() {
        for auth in [SshAuth::Password, SshAuth::Key] {
            let dir = tempfile::tempdir().unwrap();
            let store = open(&dir);
            let sec = Flaky::default();
            let saved = saved_with_secrets(&store, &sec, auth);
            let ssh_kind = saved.ssh.as_ref().unwrap().secret_kind().unwrap();
            refuse_row_writes(&store);
            let mut edited = saved.clone();
            edited.name = "edited".into();
            // A new DB password alone, a new SSH secret alone, then both.
            for (pw, ssh) in [(Some("new-db"), None), (None, Some("new-ssh")), (Some("new-db"), Some("new-ssh"))] {
                let err = save_connection(&store, &sec, edited.clone(), pw.map(Into::into), ssh.map(Into::into))
                    .unwrap_err();
                assert_eq!(err.kind, ErrorKind::Io, "{auth:?}: the row write's own error");
                assert_eq!(store.get(&saved.id).unwrap(), saved, "{auth:?}: the row is as it was");
                assert_eq!(sec.value(&saved.id, SecretKind::DbPassword).as_deref(), Some("old-db"));
                assert_eq!(sec.value(&saved.id, ssh_kind).as_deref(), Some("old-ssh"), "{auth:?}");
            }
        }
    }

    #[test]
    fn failed_row_write_of_a_password_mode_switch_keeps_the_previous_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let in_keyring = saved_with_secrets(&store, &sec, SshAuth::Password);
        let mut asking = cfg("asking", PasswordMode::Ask);
        asking.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Ask));
        let asking = save_connection(&store, &sec, asking, None, None).unwrap();
        refuse_row_writes(&store);

        // Keyring → ask every time: the stored secrets are not removed.
        let mut to_ask = in_keyring.clone();
        to_ask.password_mode = PasswordMode::Ask;
        to_ask.ssh.as_mut().unwrap().secret_mode = PasswordMode::Ask;
        assert!(save_connection(&store, &sec, to_ask, None, None).is_err());
        assert_eq!(store.get(&in_keyring.id).unwrap(), in_keyring);
        assert_eq!(sec.value(&in_keyring.id, SecretKind::DbPassword).as_deref(), Some("old-db"));
        assert_eq!(sec.value(&in_keyring.id, SecretKind::SshPassword).as_deref(), Some("old-ssh"));

        // Ask → keyring with typed secrets: nothing is left in the keyring.
        let mut to_keyring = asking.clone();
        to_keyring.password_mode = PasswordMode::Keyring;
        to_keyring.ssh.as_mut().unwrap().secret_mode = PasswordMode::Keyring;
        assert!(save_connection(&store, &sec, to_keyring, Some("db".into()), Some("ssh".into())).is_err());
        assert_eq!(store.get(&asking.id).unwrap(), asking);
        for kind in SecretKind::ALL {
            assert_eq!(sec.value(&asking.id, kind), None, "{kind:?}");
        }
    }

    #[test]
    fn failed_keyring_write_changes_neither_row_nor_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let saved = saved_with_secrets(&store, &sec, SshAuth::Password);
        // The DB password is written, then the SSH one is refused.
        sec.refuse(SecretKind::SshPassword);
        let mut edited = saved.clone();
        edited.name = "edited".into();
        let err = save_connection(&store, &sec, edited, Some("new-db".into()), Some("new-ssh".into())).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword).as_deref(), Some("old-db"));
        assert_eq!(sec.value(&saved.id, SecretKind::SshPassword).as_deref(), Some("old-ssh"));

        // A new connection whose second secret is refused leaves no secret behind.
        let other = Flaky::default();
        other.refuse(SecretKind::SshPassword);
        let fresh = ssh_cfg(SshAuth::Password);
        assert!(save_connection(&store, &other, fresh, Some("db".into()), Some("ssh".into())).is_err());
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(other.inner.is_empty(), "the DB password written first is removed again");
    }

    #[test]
    fn a_refused_set_never_removes_the_previous_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let saved = saved_with_secrets(&store, &sec, SshAuth::Password);
        // The keyring refuses to store anything but would remove (a user who clicks Deny).
        sec.refuse_sets();
        let mut edited = saved.clone();
        edited.name = "edited".into();
        let err = save_connection(&store, &sec, edited, Some("new-db".into()), Some("new-ssh".into())).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(!err.message.contains("again"), "nothing was lost: {}", err.message);
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword).as_deref(), Some("old-db"));
        assert_eq!(sec.value(&saved.id, SecretKind::SshPassword).as_deref(), Some("old-ssh"));
    }

    /// Edits `saved` with new DB and SSH passwords while rows cannot be written and the
    /// keyring writes follow `script`; the error message.
    fn failed_edit(store: &ConnectionStore, sec: &Flaky, saved: &ConnectionConfig, script: &[bool]) -> String {
        sec.script(script);
        let err = save_connection(store, sec, saved.clone(), Some("new-db".into()), Some("new-ssh".into())).unwrap_err();
        assert_eq!(store.get(&saved.id).unwrap(), *saved, "the row is as it was");
        assert!(!err.message.contains("new-") && !err.message.contains("old-"), "no value: {}", err.message);
        err.message
    }

    #[test]
    fn a_secret_that_cannot_be_put_back_is_said_plainly() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let saved = saved_with_secrets(&store, &sec, SshAuth::Password);
        refuse_row_writes(&store);
        let (db, ssh) = (SecretKind::DbPassword, SecretKind::SshPassword);

        // Writes: new DB, new SSH, then the restore: old DB, old SSH (refused), its removal.
        // The first goes back, the second is removed: typed again at the next connect.
        let message = failed_edit(&store, &sec, &saved, &[true, true, true, false, true]);
        assert_eq!(sec.value(&saved.id, db).as_deref(), Some("old-db"));
        assert_eq!(sec.value(&saved.id, ssh), None);
        assert!(message.contains("SSH password") && message.contains("type it again"), "{message}");
        assert!(!message.contains("saved password"), "the DB password is back: {message}");

        // Restore and removal both refused: the keyring keeps the typed value, said as it is.
        sec.inner.set(&SecretKey::new(saved.id.clone(), ssh), "old-ssh").unwrap();
        let message = failed_edit(&store, &sec, &saved, &[true, true, true, false, false]);
        assert_eq!(sec.value(&saved.id, db).as_deref(), Some("old-db"));
        assert_eq!(sec.value(&saved.id, ssh).as_deref(), Some("new-ssh"));
        assert!(message.contains("SSH password you just typed"), "{message}");
        assert!(!message.contains("type it again"), "the next connect will not ask: {message}");
    }

    /// #850: Ask -> Keyring whose row write fails and whose typed password cannot be removed:
    /// the row stays Ask, so nothing uses the entry; the message does not tell the user to save
    /// again (that no longer cleans it), it says it is left and will be removed.
    #[test]
    fn a_typed_password_left_for_a_row_that_does_not_use_it_is_said_so() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let saved = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        refuse_row_writes(&store);
        let mut edited = saved.clone();
        edited.password_mode = PasswordMode::Keyring;
        // Writes: the typed password (kept), then its removal during the restore (refused).
        sec.script(&[true, false]);
        let message = save_connection(&store, &sec, edited, Some("new-db".into()), None).unwrap_err().message;
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword).as_deref(), Some("new-db"));
        assert!(!message.contains("new-db"), "no value: {message}");
        assert!(!message.contains("save it again"), "{message}");
        assert!(!message.contains("next connect will send"), "the row does not use it: {message}");
        assert!(message.contains("next cleanup") && message.contains("keyring manager"), "{message}");
    }

    #[test]
    fn an_unreadable_previous_secret_does_not_block_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Flaky::default();
        let saved = save_connection(&store, &sec, cfg("a", PasswordMode::Keyring), Some("old-db".into()), None).unwrap();
        sec.unreadable.lock().unwrap().push(SecretKind::DbPassword);
        // A new password repairs it.
        save_connection(&store, &sec, saved.clone(), Some("new-db".into()), None).unwrap();
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword).as_deref(), Some("new-db"));
        // So does a switch to ask every time, which removes it.
        let mut ask = saved.clone();
        ask.password_mode = PasswordMode::Ask;
        save_connection(&store, &sec, ask, None, None).unwrap();
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword), None);

        // When the row then fails there is nothing to put back: the typed one is removed.
        sec.inner.set(&SecretKey::new(saved.id.clone(), SecretKind::DbPassword), "old-db").unwrap();
        refuse_row_writes(&store);
        let err = save_connection(&store, &sec, saved.clone(), Some("new-db".into()), None).unwrap_err();
        assert_eq!(sec.value(&saved.id, SecretKind::DbPassword), None);
        assert!(err.message.contains("type it again"), "{}", err.message);
    }

    #[test]
    fn previous_secrets_debug_is_redacted() {
        let sec = MemorySecretStore::new();
        sec.set(&SecretKey::new("c", SecretKind::DbPassword), "old-db").unwrap();
        let held = PreviousSecrets::read(&sec, "c", &[SecretKind::DbPassword]).unwrap();
        let shown = format!("{held:?}");
        assert!(!shown.contains("old-db") && shown.contains("redacted"), "{shown}");
    }

    #[test]
    fn write_tx_takes_the_write_lock_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let other = Connection::open(dir.path().join("sub").join("app.db")).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        store
            .with_conn(|conn| {
                let tx = ConnectionStore::write_tx(conn)?;
                // A second writer is refused when it starts, before it did anything.
                assert!(other.execute_batch("BEGIN IMMEDIATE").is_err());
                drop(tx); // dropped without commit: rolled back, lock released
                Ok(())
            })
            .unwrap();
        other.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
    }

    #[test]
    fn save_roundtrip_and_sorted_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let b = save_connection(&store, &sec, cfg("b", PasswordMode::Ask), None, None).unwrap();
        let a = save_connection(&store, &sec, cfg("A", PasswordMode::Ask), None, None).unwrap();
        assert!(!a.id.is_empty() && a.id != b.id);
        let names: Vec<_> = store.list().unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["A", "b"]);
        assert_eq!(store.get(&b.id).unwrap(), b);
    }

    /// A dotfiles setup: app.db is a symbolic link to a synced folder. The store opens and
    /// writes through the link as before; only the chmod does not follow it (#440).
    #[cfg(unix)]
    #[test]
    fn a_symlinked_app_db_opens_and_works_and_its_target_keeps_its_mode() {
        use std::os::unix::fs::PermissionsExt;
        let synced = tempfile::tempdir().unwrap();
        let target = synced.path().join("app.db");
        let sec = MemorySecretStore::new();
        let before = {
            let store = ConnectionStore::open(&target).unwrap();
            save_connection(&store, &sec, cfg("kept", PasswordMode::Ask), None, None).unwrap()
        };
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        let data = tempfile::tempdir().unwrap();
        let link = data.path().join("app.db");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let store = ConnectionStore::open_or_degraded(&link).unwrap();
        assert!(store.problem().is_none(), "no data-folder notice: {:?}", store.problem());
        save_connection(&store, &sec, cfg("new", PasswordMode::Ask), None, None).unwrap();
        let names: Vec<_> = store.list().unwrap().into_iter().map(|c| c.name).collect();
        assert!(names.contains(&before.name) && names.contains(&"new".to_string()), "{names:?}");
        let mode = std::fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "the link's target is not the app's to chmod");
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    }

    #[test]
    fn password_goes_to_secret_store_not_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("s3cr3t-PW".into()),
            None,
        )
        .unwrap();
        assert_eq!(
            sec.get(&SecretKey::new(saved.id.clone(), SecretKind::DbPassword))
                .unwrap()
                .as_deref(),
            Some("s3cr3t-PW")
        );
        drop(store);
        let needle = b"s3cr3t-PW";
        let mut files = 0;
        for e in std::fs::read_dir(path.parent().unwrap()).unwrap() {
            let bytes = std::fs::read(e.unwrap().path()).unwrap();
            files += 1;
            assert!(!bytes.windows(needle.len()).any(|w| w == needle));
        }
        assert!(files >= 1);
    }

    #[test]
    fn keyring_mode_without_password_keeps_existing_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let mut again = saved.clone();
        again.name = "renamed".into();
        save_connection(&store, &sec, again, None, None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        assert_eq!(store.get(&saved.id).unwrap().name, "renamed");
    }

    #[test]
    fn save_connection_with_changed_identity_requires_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        type Edit = fn(&mut ConnectionConfig);
        let edits: [Edit; 7] = [
            |c| c.host = "127.0.0.2".into(),
            |c| c.port = 5433,
            |c| c.user = "other".into(),
            |c| c.database = Some("other".into()),
            |c| c.kind = DriverKind::MySql,
            |c| c.sqlite_path = Some("/tmp/x.db".into()),
            // A weaker TLS mode not lowered by the user must not reuse the stored password.
            |c| c.ssl.mode = SslMode::Disable,
        ];
        for edit in edits {
            let mut changed = saved.clone();
            changed.name = "renamed".into();
            edit(&mut changed);
            let err = save_connection(&store, &sec, changed, None, None).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Auth);
            assert_eq!(err.message, "password required");
            assert_eq!(
                store.get(&saved.id).unwrap(),
                saved,
                "row must be unchanged"
            );
            assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        }
        // With a new password the edit goes through and the secret is replaced.
        let mut changed = saved.clone();
        changed.host = "127.0.0.2".into();
        save_connection(&store, &sec, changed.clone(), Some("pw2".into()), None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), changed);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw2"));
    }

    #[test]
    fn switching_to_ask_mode_deletes_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let mut ask = saved.clone();
        ask.password_mode = PasswordMode::Ask;
        save_connection(&store, &sec, ask, None, None).unwrap();
        assert_eq!(
            sec.get(&SecretKey::new(saved.id, SecretKind::DbPassword))
                .unwrap(),
            None
        );
    }

    /// A keyring write that timed out may still take effect (#386): the sweep gets its id,
    /// for a new connection (no row) as for a saved one.
    #[test]
    fn a_timed_out_keyring_write_is_noted_for_the_sweep() {
        use crate::secrets::{BoundedSecretStore, testing::GatedSecretStore};
        use std::sync::Arc;
        use std::time::Duration;
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let gate = Arc::new(GatedSecretStore::new());
        gate.close();
        let sec = BoundedSecretStore::with_timeouts(gate.clone(), Duration::from_millis(50), Duration::from_millis(50));
        let err = save_connection(&store, &sec, cfg("x", PasswordMode::Keyring), Some("tablemax".into()), None).unwrap_err();
        assert_eq!(err.keyring, Some(crate::error::KeyringUnanswered::TimedOut));
        assert!(store.list().unwrap().is_empty());
        let noted: i64 = store
            .with_conn(|c| c.query_row("SELECT COUNT(*) FROM keyring_leftovers", [], |r| r.get(0)).map_err(|e| AppError::new(ErrorKind::Io, e.to_string())))
            .unwrap();
        assert_eq!(noted, 1);
        gate.open();
    }

    // ---- #895: the mark of a late set whose undo failed survives a restart ----

    /// A keyring without time limits whose `set` can act as one that timed out and then took
    /// effect late with its undo failed: the value is written, the call returns `TimedOut`.
    #[derive(Default)]
    struct LateSets {
        inner: MemorySecretStore,
        /// `set` writes, then answers `TimedOut`.
        late: std::sync::atomic::AtomicBool,
        /// `delete` fails.
        fail_deletes: std::sync::atomic::AtomicBool,
    }

    impl LateSets {
        fn flag(flag: &std::sync::atomic::AtomicBool, on: bool) {
            flag.store(on, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl SecretStore for LateSets {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
            self.inner.set(key, value)?;
            if self.late.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AppError::new(ErrorKind::Secret, "keyring set timed out")
                    .with_keyring(crate::error::KeyringUnanswered::TimedOut));
            }
            Ok(())
        }
        fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
            self.inner.get(key)
        }
        fn delete(&self, key: &SecretKey) -> AppResult<()> {
            if self.fail_deletes.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AppError::new(ErrorKind::Secret, "keyring delete failed: refused"));
            }
            self.inner.delete(key)
        }
    }

    /// A saved connection whose edit (to another host) timed out in its keyring set, which
    /// took effect late while its undo failed: the entry holds the value typed for the edit,
    /// the row still the previous host. Returns the saved row.
    fn typed_left_behind(store: &ConnectionStore, sec: &LateSets) -> ConnectionConfig {
        let saved = save_connection(store, sec, cfg("x", PasswordMode::Keyring), Some("old-pw".into()), None).unwrap();
        LateSets::flag(&sec.late, true);
        LateSets::flag(&sec.fail_deletes, true);
        let edit = ConnectionConfig { host: "other.example".into(), ..saved.clone() };
        let err = save_connection(store, sec, edit, Some("typed-pw".into()), None).unwrap_err();
        assert_eq!(err.keyring, Some(crate::error::KeyringUnanswered::TimedOut));
        assert!(!err.message.contains("could not record"), "{}", err.message);
        LateSets::flag(&sec.late, false);
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(sec.inner.get(&key).unwrap().as_deref(), Some("typed-pw"));
        assert_eq!(store.get(&saved.id).unwrap().host, saved.host, "the row was not saved");
        saved
    }

    #[test]
    fn a_late_set_left_over_is_never_read_for_a_connect_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let sec = LateSets::default();
        let saved = typed_left_behind(&open(&dir), &sec);
        // Restart: a new store (the keyring keeps its entries).
        let store = open(&dir);
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert!(typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
        let e = read_keyring_secret(&store, &sec, &key).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Secret);
        assert!(e.message.contains("save it again with the right password"), "{}", e.message);
        assert!(!e.message.contains("typed-pw") && !e.message.contains("old-pw"));
        assert!(typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap(), "kept while it cannot be removed");
        // Once the entry can be removed, the connect removes it and finds nothing to send.
        LateSets::flag(&sec.fail_deletes, false);
        assert_eq!(read_keyring_secret(&store, &sec, &key).unwrap(), None);
        assert_eq!(sec.inner.get(&key).unwrap(), None);
        assert!(!typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
        // An unmarked entry is read as before.
        sec.set(&key, "new-pw").unwrap();
        assert_eq!(read_keyring_secret(&store, &sec, &key).unwrap().as_deref(), Some("new-pw"));
    }

    /// The same through the real time limit: only the edit's set has the short limit (its
    /// `read_previous` read a value under the long one), and the late set's undo fails.
    #[test]
    fn a_timed_out_set_whose_undo_fails_is_marked() {
        use crate::secrets::{BoundedSecretStore, testing::GatedSecretStore};
        use std::sync::atomic::Ordering::SeqCst;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let gate = std::sync::Arc::new(GatedSecretStore::new());
        let saved = save_connection(&store, gate.as_ref(), cfg("x", PasswordMode::Keyring), Some("old-pw".into()), None).unwrap();
        let sec = BoundedSecretStore::with_timeouts(gate.clone(), Duration::from_secs(60), Duration::from_millis(50));
        gate.sets_only.store(true, SeqCst);
        gate.fail_deletes.store(true, SeqCst);
        gate.close();
        let edit = ConnectionConfig { host: "other.example".into(), ..saved.clone() };
        let err = save_connection(&store, &sec, edit, Some("typed-pw".into()), None).unwrap_err();
        assert_eq!(err.keyring, Some(crate::error::KeyringUnanswered::TimedOut));
        assert!(err.message.contains("the next connect asks for the password"), "{}", err.message);
        gate.open();
        let start = Instant::now();
        while gate.deletes.load(SeqCst) < 1 {
            assert!(start.elapsed() < Duration::from_secs(60), "the late set was never undone");
            std::thread::sleep(Duration::from_millis(5));
        }
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(gate.inner.get(&key).unwrap().as_deref(), Some("typed-pw"), "the undo failed");
        // Restart, without time limits.
        let store = open(&dir);
        assert!(read_keyring_secret(&store, gate.as_ref(), &key).unwrap_err().message.contains("save it again"));
    }

    #[test]
    fn a_save_that_settles_the_entry_clears_the_mark() {
        let dir = tempfile::tempdir().unwrap();
        let sec = LateSets::default();
        let saved = typed_left_behind(&open(&dir), &sec);
        let store = open(&dir);
        LateSets::flag(&sec.fail_deletes, false);
        save_connection(&store, &sec, saved.clone(), Some("right-pw".into()), None).unwrap();
        assert!(!typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(read_keyring_secret(&store, &sec, &key).unwrap().as_deref(), Some("right-pw"));
        // A save that keeps the stored secret (none typed) settles nothing: the mark stays.
        let dir = tempfile::tempdir().unwrap();
        let sec = LateSets::default();
        let saved = typed_left_behind(&open(&dir), &sec);
        let store = open(&dir);
        save_connection(&store, &sec, ConnectionConfig { name: "renamed".into(), ..saved.clone() }, None, None).unwrap();
        assert!(typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
    }

    /// A mark that cannot be cleared after a save is said: the next connect removes the
    /// secret just saved.
    #[test]
    fn a_mark_that_cannot_be_cleared_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let sec = LateSets::default();
        let store = open(&dir);
        let saved = typed_left_behind(&store, &sec);
        LateSets::flag(&sec.fail_deletes, false);
        store
            .with_conn(|c| {
                c.execute_batch(
                    "CREATE TRIGGER keep_marks BEFORE DELETE ON keyring_typed_left BEGIN SELECT RAISE(ABORT, 'kept'); END;",
                )
                .map_err(io_err)
            })
            .unwrap();
        let err = save_connection(&store, &sec, saved.clone(), Some("right-pw".into()), None).unwrap_err();
        assert!(err.message.starts_with("The connection was saved"), "{}", err.message);
        assert!(err.message.contains("Type the password again"), "{}", err.message);
        assert!(!err.message.contains("right-pw"));
    }

    #[test]
    fn a_delete_clears_the_marks() {
        let dir = tempfile::tempdir().unwrap();
        let sec = LateSets::default();
        let saved = typed_left_behind(&open(&dir), &sec);
        let store = open(&dir);
        LateSets::flag(&sec.fail_deletes, false);
        delete_connection(&store, &sec, &saved.id).unwrap();
        assert!(!typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
        // A row deleted while its removals fail (it holds no keyring secret) loses its marks
        // too, and marks of an id without a row go at the next start.
        let saved = typed_left_behind(&store, &sec);
        let ask = ConnectionConfig { password_mode: PasswordMode::Ask, ..store.get(&saved.id).unwrap() };
        store.upsert(&ask).unwrap();
        LateSets::flag(&sec.fail_deletes, true);
        delete_connection(&store, &sec, &saved.id).unwrap();
        assert!(!typed_left_marked(&store, &saved.id, SecretKind::DbPassword).unwrap());
        mark_typed_left(&store, "gone", SecretKind::DbPassword).unwrap();
        drop(store);
        assert!(!typed_left_marked(&open(&dir), "gone", SecretKind::DbPassword).unwrap());
    }

    /// Only an entry a row may use is marked: a new connection's timed-out set is not.
    #[test]
    fn a_new_connection_is_not_marked() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = LateSets::default();
        LateSets::flag(&sec.late, true);
        assert!(save_connection(&store, &sec, cfg("x", PasswordMode::Keyring), Some("typed-pw".into()), None).is_err());
        let marks: i64 = store
            .with_conn(|c| c.query_row("SELECT COUNT(*) FROM keyring_typed_left", [], |r| r.get(0)).map_err(io_err))
            .unwrap();
        assert_eq!(marks, 0);
    }

    /// Fail closed: a mark that cannot be written is said in the save's error.
    #[test]
    fn a_mark_that_cannot_be_written_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = LateSets::default();
        let saved = save_connection(&store, &sec, cfg("x", PasswordMode::Keyring), Some("old-pw".into()), None).unwrap();
        store.with_conn(|c| c.execute_batch("DROP TABLE keyring_typed_left").map_err(io_err)).unwrap();
        LateSets::flag(&sec.late, true);
        let err = save_connection(&store, &sec, saved, Some("typed-pw".into()), None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(err.message.contains("TableMax could not record that the keyring may still save this password"), "{}", err.message);
        assert!(!err.message.contains("typed-pw"));
    }

    #[test]
    fn delete_connection_removes_all_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        for k in SecretKind::ALL {
            sec.set(&SecretKey::new(saved.id.clone(), k), "v").unwrap();
        }
        delete_connection(&store, &sec, &saved.id).unwrap();
        for k in SecretKind::ALL {
            assert_eq!(sec.get(&SecretKey::new(saved.id.clone(), k)).unwrap(), None);
        }
        assert_eq!(store.get(&saved.id).unwrap_err().kind, ErrorKind::NotFound);
    }

    // Unix only: Windows has no file modes and make_file_private does no chmod there (the
    // profile's ACLs keep the files private, spec distribution §5, decision 5).
    #[cfg(unix)]
    #[test]
    fn chmod_refused_by_the_file_system_is_tolerated() {
        use std::io::{Error, ErrorKind as IoKind};
        assert!(tolerate_no_chmod(Err(Error::from_raw_os_error(1))).is_ok());
        // This system's ENOTSUP: 95 on Linux, 45 on macOS.
        assert!(tolerate_no_chmod(Err(Error::from_raw_os_error(libc::ENOTSUP))).is_ok());
        assert!(tolerate_no_chmod(Err(Error::from(IoKind::Unsupported))).is_ok());
        assert!(tolerate_no_chmod(Ok(())).is_ok());
        // Not found, EACCES, EIO... stay fatal.
        for code in [2, 13, 5] {
            assert!(
                tolerate_no_chmod(Err(Error::from_raw_os_error(code))).is_err(),
                "{code}"
            );
        }
    }

    #[test]
    fn get_missing_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        assert_eq!(store.get("nope").unwrap_err().kind, ErrorKind::NotFound);
    }

    #[test]
    fn serde_shape_is_camel_case_without_secrets() {
        let v = serde_json::to_value(cfg("x", PasswordMode::Keyring)).unwrap();
        assert_eq!(v["envTag"], "dev");
        assert_eq!(v["passwordMode"], "keyring");
        assert_eq!(v["kind"], "postgres");
        assert!(v.get("password").is_none());
    }

    struct FailingDelete {
        inner: MemorySecretStore,
        fail: SecretKind,
        attempted: Mutex<Vec<SecretKind>>,
    }

    impl SecretStore for FailingDelete {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)
        }
        fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
            self.inner.get(k)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.attempted.lock().unwrap().push(k.kind);
            if k.kind == self.fail {
                return Err(AppError::new(ErrorKind::Secret, "boom"));
            }
            self.inner.delete(k)
        }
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

    fn sqlite_cfg(mode: PasswordMode) -> ConnectionConfig {
        let mut c = cfg("lite", mode);
        c.kind = DriverKind::Sqlite;
        c.host = String::new();
        c.port = 0;
        c.user = String::new();
        c.database = None;
        c.sqlite_path = Some("/tmp/x.db".into());
        c
    }

    #[test]
    fn sqlite_save_never_needs_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        // Even a keyring-mode config with a typed password: nothing is stored.
        let saved = save_connection(
            &store,
            &BrokenSecrets,
            sqlite_cfg(PasswordMode::Keyring),
            Some("ignored".into()),
            None,
        )
        .unwrap();
        assert_eq!(saved.password_mode, PasswordMode::None);
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        // Re-saving an existing SQLite connection (also with a changed path) works too.
        let mut again = saved.clone();
        again.sqlite_path = Some("/tmp/y.db".into());
        again.password_mode = PasswordMode::Keyring;
        let again = save_connection(&store, &BrokenSecrets, again, None, None).unwrap();
        assert_eq!(again.password_mode, PasswordMode::None);
        assert_eq!(
            store.get(&saved.id).unwrap().sqlite_path.as_deref(),
            Some("/tmp/y.db")
        );
    }

    #[test]
    fn sqlite_save_drops_a_stale_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = sqlite_cfg(PasswordMode::None);
        c.id = "lite-id".into();
        let key = SecretKey::new("lite-id", SecretKind::DbPassword);
        sec.set(&key, "stale").unwrap();
        save_connection(&store, &sec, c, Some("typed".into()), None).unwrap();
        assert_eq!(sec.get(&key).unwrap(), None);
    }

    #[test]
    fn delete_connection_keeps_row_when_secret_delete_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = FailingDelete {
            inner: MemorySecretStore::new(),
            fail: SecretKind::DbPassword,
            attempted: Mutex::new(vec![]),
        };
        let mut saved = cfg("x", PasswordMode::Keyring);
        saved.id = "fixed-id".into();
        store.upsert(&saved).unwrap();
        for k in SecretKind::ALL {
            sec.inner
                .set(&SecretKey::new(saved.id.clone(), k), "v")
                .unwrap();
        }
        let err = delete_connection(&store, &sec, &saved.id).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(store.get(&saved.id).is_ok());
        assert_eq!(*sec.attempted.lock().unwrap(), SecretKind::ALL.to_vec());
        assert_eq!(
            sec.inner
                .get(&SecretKey::new(saved.id.clone(), SecretKind::SshPassword))
                .unwrap(),
            None
        );
    }

    #[test]
    fn delete_connection_without_keyring_secret_works_with_a_failing_keyring() {
        for mode in [PasswordMode::Ask, PasswordMode::None] {
            let dir = tempfile::tempdir().unwrap();
            let store = open(&dir);
            let sec = BrokenSecrets;
            let mut saved = cfg("x", mode);
            saved.id = "fixed-id".into();
            store.upsert(&saved).unwrap();
            delete_connection(&store, &sec, &saved.id).unwrap();
            assert!(store.get(&saved.id).is_err());
        }
    }

    #[test]
    fn delete_connection_with_ssh_keyring_secret_is_refused_when_keyring_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut saved = cfg("x", PasswordMode::Ask);
        saved.id = "fixed-id".into();
        saved.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Keyring));
        store.upsert(&saved).unwrap();
        assert!(delete_connection(&store, &BrokenSecrets, &saved.id).is_err());
        assert!(store.get(&saved.id).is_ok());
    }

    #[test]
    fn plan1_config_json_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let legacy = |id: &str, host: &str| {
            format!(
                r##"{{"id":"{id}","name":"old","color":"#888","envTag":"dev","kind":"postgres",
                "host":"{host}","port":5432,"user":"u","database":null,"sqlitePath":null,
                "passwordMode":"keyring","group":null}}"##
            )
        };
        let conn = store.lock().unwrap();
        for (id, host) in [("local", "localhost"), ("remote", "db.example.com")] {
            conn.execute(
                "INSERT INTO connections(id, name, config_json) VALUES(?1, 'old', ?2)",
                params![id, legacy(id, host)],
            )
            .unwrap();
        }
        drop(conn);
        // A legacy local host keeps Prefer; a legacy remote host is verified, never
        // silently downgraded to unverified TLS.
        let local = store.get("local").unwrap();
        assert_eq!(local.ssl, SslConfig::default());
        assert_eq!(local.ssl.mode, SslMode::Prefer);
        assert_eq!(local.ssh, None);
        let remote = store.get("remote").unwrap();
        assert_eq!(remote.ssl.mode, SslMode::VerifyFull);
        assert_eq!(remote.ssl.ca_file, None);
        assert_eq!(remote.ssh, None);
        let listed: Vec<_> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|c| c.ssl.mode)
            .collect();
        assert!(listed.contains(&SslMode::VerifyFull), "{listed:?}");

        // An explicit mode is never rewritten.
        let mut explicit = cfg("explicit", PasswordMode::Ask);
        explicit.host = "db.example.com".into();
        explicit.ssl.mode = SslMode::Require;
        let saved =
            save_connection(&store, &MemorySecretStore::new(), explicit, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap().ssl.mode, SslMode::Require);
    }

    #[test]
    fn ssh_settings_serde_shape_is_camel_case() {
        let v = serde_json::to_value(ssh_cfg(SshAuth::Key)).unwrap();
        assert_eq!(v["ssl"]["mode"], "prefer");
        assert_eq!(v["ssh"]["auth"], "key");
        assert_eq!(v["ssh"]["keyFile"], "/home/u/.ssh/id_ed25519");
        assert_eq!(v["ssh"]["secretMode"], "keyring");
        let back: ConnectionConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back, ssh_cfg(SshAuth::Key));
    }

    #[test]
    fn ssh_secret_follows_auth_kind() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let pw_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        let pp_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassphrase);
        assert_eq!(sec.get(&pw_key).unwrap().as_deref(), Some("ssh-pw"));
        assert_eq!(sec.get(&pp_key).unwrap(), None);

        let mut key = saved.clone();
        key.ssh = Some(ssh_settings(SshAuth::Key, PasswordMode::Keyring));
        save_connection(
            &store,
            &sec,
            key,
            Some("db-pw".into()),
            Some("key-pass".into()),
        )
        .unwrap();
        assert_eq!(sec.get(&pp_key).unwrap().as_deref(), Some("key-pass"));
        assert_eq!(sec.get(&pw_key).unwrap(), None);
        // The DB password is untouched by SSH changes.
        let db_key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(sec.get(&db_key).unwrap().as_deref(), Some("db-pw"));

        // Agent: no SSH secret at all, and the mode is forced to None.
        let mut agent = saved.clone();
        agent.ssh = Some(ssh_settings(SshAuth::Agent, PasswordMode::Keyring));
        let agent = save_connection(
            &store,
            &sec,
            agent,
            Some("db-pw".into()),
            Some("ignored".into()),
        )
        .unwrap();
        assert_eq!(agent.ssh.unwrap().secret_mode, PasswordMode::None);
        assert_eq!(sec.get(&pp_key).unwrap(), None);
        assert_eq!(sec.get(&pw_key).unwrap(), None);
    }

    #[test]
    fn removing_ssh_deletes_both_ssh_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        sec.set(
            &SecretKey::new(saved.id.clone(), SecretKind::SshPassphrase),
            "stale",
        )
        .unwrap();
        let mut direct = saved.clone();
        direct.ssh = None;
        save_connection(&store, &sec, direct, Some("db-pw".into()), None).unwrap();
        for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
            assert_eq!(
                sec.get(&SecretKey::new(saved.id.clone(), kind)).unwrap(),
                None
            );
        }
    }

    #[test]
    fn ssh_secret_ask_mode_is_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = ssh_cfg(SshAuth::Password);
        c.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Ask));
        let saved =
            save_connection(&store, &sec, c, Some("db-pw".into()), Some("typed".into())).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        assert_eq!(sec.get(&key).unwrap(), None);
    }

    #[test]
    fn keyring_ssh_secret_is_kept_when_identity_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let mut renamed = saved.clone();
        renamed.name = "renamed".into();
        save_connection(&store, &sec, renamed, None, None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("ssh-pw"));
        assert_eq!(store.get(&saved.id).unwrap().name, "renamed");
    }

    #[test]
    fn changing_ssh_host_requires_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let ssh_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        let db_key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        let unchanged = |store: &ConnectionStore| {
            assert_eq!(
                store.get(&saved.id).unwrap(),
                saved,
                "row must be unchanged"
            );
            assert_eq!(sec.get(&db_key).unwrap().as_deref(), Some("db-pw"));
            assert_eq!(sec.get(&ssh_key).unwrap().as_deref(), Some("ssh-pw"));
        };
        let mut moved = saved.clone();
        moved.ssh.as_mut().unwrap().host = "other-bastion".into();
        let err = save_connection(&store, &sec, moved.clone(), None, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "password required");
        unchanged(&store);

        // A new DB password alone is not enough: the SSH secret must be typed again too.
        let err =
            save_connection(&store, &sec, moved.clone(), Some("db-pw2".into()), None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "ssh password required");
        unchanged(&store);

        type Edit = fn(&mut SshSettings);
        let edits: [Edit; 4] = [
            |s| s.port = Some(2222),
            |s| s.user = Some("root".into()),
            |s| s.key_file = Some("/other/key".into()),
            |s| s.port = None,
        ];
        for edit in edits {
            let mut changed = saved.clone();
            edit(changed.ssh.as_mut().unwrap());
            let err =
                save_connection(&store, &sec, changed, Some("db-pw".into()), None).unwrap_err();
            assert_eq!(err.message, "ssh password required");
            unchanged(&store);
        }
        // Key auth reports the passphrase as the missing secret.
        let mut key = saved.clone();
        key.ssh = Some(ssh_settings(SshAuth::Key, PasswordMode::Keyring));
        let err = save_connection(&store, &sec, key, Some("db-pw".into()), None).unwrap_err();
        assert_eq!(err.message, "ssh passphrase required");
        unchanged(&store);

        // With both secrets the edit goes through.
        save_connection(
            &store,
            &sec,
            moved.clone(),
            Some("db-pw2".into()),
            Some("ssh-pw2".into()),
        )
        .unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), moved);
        assert_eq!(sec.get(&ssh_key).unwrap().as_deref(), Some("ssh-pw2"));
    }

    #[test]
    fn same_identity_covers_ssh_target() {
        let a = ssh_cfg(SshAuth::Password);
        let mut b = a.clone();
        b.name = "other name".into();
        b.ssh.as_mut().unwrap().secret_mode = PasswordMode::Ask;
        assert!(same_identity(&a, &b));
        // TLS settings are part of the identity: a downgrade needs the secrets again.
        let mut tls = a.clone();
        tls.ssl.mode = SslMode::VerifyFull;
        assert!(!same_identity(&a, &tls));
        let mut c = a.clone();
        c.ssh.as_mut().unwrap().auth = SshAuth::Agent;
        assert!(!same_identity(&a, &c));
        let mut d = a.clone();
        d.ssh = None;
        assert!(!same_identity(&a, &d));
    }

    /// #768: the target id is the same exactly when `same_target` holds: every field it
    /// compares changes the id, and nothing else (name, color, tag, TLS, secret modes,
    /// safe mode, Mongo auth source) does.
    #[test]
    fn target_id_follows_same_target() {
        let base = ConnectionConfig {
            database: Some("app".into()),
            ..ssh_cfg(SshAuth::Key)
        };
        type Edit = fn(&mut ConnectionConfig);
        let other: [Edit; 13] = [
            |c| c.host = "db2.example.com".into(),
            |c| c.port += 1,
            |c| c.user = "other".into(),
            |c| c.database = Some("app2".into()),
            |c| c.database = None,
            |c| c.sqlite_path = Some("/tmp/x.db".into()),
            |c| c.kind = DriverKind::MySql,
            |c| c.ssh = None,
            |c| c.ssh.as_mut().unwrap().host = "bastion2".into(),
            |c| c.ssh.as_mut().unwrap().port = Some(2222),
            |c| c.ssh.as_mut().unwrap().user = Some("u2".into()),
            |c| c.ssh.as_mut().unwrap().auth = SshAuth::Agent,
            |c| c.ssh.as_mut().unwrap().key_file = Some("/tmp/other_key".into()),
        ];
        let same: [Edit; 6] = [
            |c| c.name = "renamed".into(),
            |c| c.color = "#000".into(),
            |c| c.env_tag = EnvTag::Prod,
            |c| c.ssl.mode = SslMode::VerifyFull,
            |c| c.password_mode = PasswordMode::Ask,
            |c| c.ssh.as_mut().unwrap().secret_mode = PasswordMode::Ask,
        ];
        let id = target_id(&base);
        assert_eq!(id.len(), 64);
        for (i, edit) in other.iter().enumerate() {
            let mut c = base.clone();
            edit(&mut c);
            assert!(!same_target(&base, &c), "other {i}");
            assert_ne!(target_id(&c), id, "other {i}");
        }
        for (i, edit) in same.iter().enumerate() {
            let mut c = base.clone();
            edit(&mut c);
            assert!(same_target(&base, &c), "same {i}");
            assert_eq!(target_id(&c), id, "same {i}");
        }
        // Two fields never stand for each other: user "a" + host "b" is not user "ab".
        let mut x = base.clone();
        (x.host, x.user) = ("ab".into(), String::new());
        let mut y = base.clone();
        (y.host, y.user) = ("a".into(), "b".into());
        assert_ne!(target_id(&x), target_id(&y));
    }

    const MODES: [SslMode; 5] = [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyCa,
        SslMode::VerifyFull,
    ];

    /// #597: every pair of TLS modes (stored → edited). The DB password follows an equal
    /// or stronger mode, never a weaker one; an SSH secret follows whatever the TLS mode.
    #[test]
    fn secret_follows_every_pair_of_tls_modes() {
        for (i, from) in MODES.iter().enumerate() {
            for (j, to) in MODES.iter().enumerate() {
                let stored = SslConfig { mode: *from, ..SslConfig::default() };
                let edited = SslConfig { mode: *to, ..SslConfig::default() };
                let a = ConnectionConfig { ssl: stored, ..ssh_cfg(SshAuth::Password) };
                let b = ConnectionConfig { ssl: edited, ..a.clone() };
                let pair = format!("{from:?} -> {to:?}");
                assert_eq!(secret_follows(&a, &b, SecretKind::DbPassword), j >= i, "{pair}");
                for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
                    assert!(secret_follows(&a, &b, kind), "{pair} {kind:?}");
                }
            }
        }
    }

    /// The CA file: another one (or the system roots instead of one) while the stored mode
    /// verifies certificates trusts other servers, so the DB password is asked again; under
    /// a mode that checks no certificate it changes nothing. A client certificate or key
    /// never matters. Another target never keeps a secret.
    /// MongoDB: an added host, a switch to or from SRV, or another authentication mechanism
    /// (PLAIN sends the password in clear) is another target: no stored secret follows it.
    /// The other Mongo settings (auth source, replica set, options) keep it.
    #[test]
    fn secret_follows_mongo_topology_by_rule() {
        let mut base = cfg("m", PasswordMode::Keyring);
        base.kind = DriverKind::MongoDb;
        base.mongo = Some(MongoSettings {
            srv: false,
            extra_hosts: vec!["h2:27017".into()],
            auth_source: None,
            auth_mechanism: MongoAuth::Default,
            replica_set: None,
            options: vec![],
        });
        type Edit = fn(&mut MongoSettings);
        let other_target: [Edit; 4] = [
            |m| m.srv = true,
            |m| m.extra_hosts.push("evil.example:27017".into()),
            |m| m.extra_hosts.clear(),
            |m| m.auth_mechanism = MongoAuth::Plain,
        ];
        for edit in other_target {
            let mut b = base.clone();
            edit(b.mongo.as_mut().unwrap());
            for kind in SecretKind::ALL {
                assert!(!secret_follows(&base, &b, kind), "{:?} {kind:?}", b.mongo);
            }
        }
        let same_target: [Edit; 3] = [
            |m| m.auth_source = Some("admin".into()),
            |m| m.replica_set = Some("rs0".into()),
            |m| m.options.push(("appName".into(), "tm".into())),
        ];
        for edit in same_target {
            let mut b = base.clone();
            edit(b.mongo.as_mut().unwrap());
            assert!(secret_follows(&base, &b, SecretKind::DbPassword), "{:?}", b.mongo);
        }
    }

    /// A MongoDB row stored without settings (`mongo: None`, an old row) and sent back by the
    /// form with the default settings is the same target (#991): its secret follows, so the
    /// password is not asked a second time. A real topology change still is another target.
    #[test]
    fn secret_follows_a_mongo_row_without_settings_as_the_defaults() {
        let mut stored = cfg("m", PasswordMode::Keyring);
        stored.kind = DriverKind::MongoDb;
        stored.mongo = None;
        let defaults = MongoSettings {
            srv: false,
            extra_hosts: vec![],
            auth_source: None,
            auth_mechanism: MongoAuth::Default,
            replica_set: None,
            options: vec![],
        };
        let mut sent = stored.clone();
        sent.mongo = Some(defaults.clone());
        for kind in SecretKind::ALL {
            assert!(secret_follows(&stored, &sent, kind), "{kind:?}");
            assert!(secret_follows(&sent, &stored, kind), "{kind:?}");
        }
        assert_eq!(target_id(&stored), target_id(&sent));
        for edit in [
            (|m: &mut MongoSettings| m.srv = true) as fn(&mut MongoSettings),
            |m| m.extra_hosts.push("evil.example:27017".into()),
            |m| m.auth_mechanism = MongoAuth::Plain,
        ] {
            let mut other = sent.clone();
            edit(other.mongo.as_mut().unwrap());
            assert!(!secret_follows(&stored, &other, SecretKind::DbPassword), "{:?}", other.mongo);
        }
    }

    #[test]
    fn secret_follows_tls_files_and_never_another_target() {
        let ca = |mode, ca_file: Option<&str>| SslConfig {
            mode,
            ca_file: ca_file.map(Into::into),
            ..SslConfig::default()
        };
        let base = ssh_cfg(SshAuth::Password);
        let follows = |from: SslConfig, to: SslConfig| {
            let a = ConnectionConfig { ssl: from, ..base.clone() };
            let b = ConnectionConfig { ssl: to, ..base.clone() };
            assert!(secret_follows(&a, &b, SecretKind::SshPassword));
            secret_follows(&a, &b, SecretKind::DbPassword)
        };
        use SslMode::{Prefer, Require, VerifyCa, VerifyFull};
        let x = Some("/ca/x.pem");
        let y = Some("/ca/y.pem");
        for verify in [VerifyCa, VerifyFull] {
            assert!(!follows(ca(verify, x), ca(VerifyFull, y)), "{verify:?}: another CA");
            assert!(!follows(ca(verify, None), ca(VerifyFull, x)), "{verify:?}: a CA instead of the system roots");
            assert!(!follows(ca(verify, x), ca(VerifyFull, None)), "{verify:?}: the system roots instead of a CA");
            assert!(follows(ca(verify, x), ca(VerifyFull, x)), "{verify:?}: same CA, stronger or equal");
        }
        for unverified in [Prefer, Require] {
            assert!(follows(ca(unverified, x), ca(VerifyFull, y)), "{unverified:?} checked no certificate");
            assert!(follows(ca(unverified, None), ca(unverified, x)), "{unverified:?}");
        }
        let mut client = ca(VerifyFull, x);
        client.cert_file = Some("/other/client.pem".into());
        client.key_file = Some("/other/client.key".into());
        assert!(follows(ca(VerifyFull, x), client));
        type Edit = fn(&mut ConnectionConfig);
        let targets: [Edit; 5] = [
            |c| c.host = "elsewhere".into(),
            |c| c.user = "other".into(),
            |c| c.database = Some("other".into()),
            |c| c.ssh.as_mut().unwrap().host = "other-bastion".into(),
            |c| c.ssh = None,
        ];
        for edit in targets {
            let mut b = base.clone();
            edit(&mut b);
            for kind in SecretKind::ALL {
                assert!(!secret_follows(&base, &b, kind), "{kind:?}");
            }
        }
    }

    /// Save keeps the stored password through a stronger mode and a new client certificate;
    /// a weaker mode needs it again (nothing changed), then takes the one typed.
    #[test]
    fn save_keeps_password_through_tls_changes_by_rule() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = cfg("x", PasswordMode::Keyring);
        c.ssl.mode = SslMode::Require;
        let saved = save_connection(&store, &sec, c, Some("pw".into()), None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        let with = |mode| ConnectionConfig {
            ssl: SslConfig { mode, ..saved.ssl.clone() },
            ..saved.clone()
        };
        let err = save_connection(&store, &sec, with(SslMode::Disable), None, None).unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Auth, "password required"));
        assert_eq!(store.get(&saved.id).unwrap(), saved, "row must be unchanged");
        let mut stricter = with(SslMode::VerifyFull);
        stricter.ssl.cert_file = Some("/c/client.pem".into());
        let stricter = save_connection(&store, &sec, stricter, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), stricter);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        let lowered = with(SslMode::Disable);
        save_connection(&store, &sec, lowered.clone(), Some("pw2".into()), None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), lowered);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw2"));
    }

    #[test]
    fn config_json_has_no_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("DB-s3cret".into()),
            Some("SSH-s3cret".into()),
        )
        .unwrap();
        let json: String = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT config_json FROM connections WHERE id = ?1",
                params![saved.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(json.contains("bastion.example.com"), "{json}");
        assert!(!json.contains("DB-s3cret"), "{json}");
        assert!(!json.contains("SSH-s3cret"), "{json}");
    }

    #[test]
    fn sqlite_save_drops_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = sqlite_cfg(PasswordMode::None);
        c.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Keyring));
        let saved = save_connection(&store, &BrokenSecrets, c, None, Some("x".into())).unwrap();
        assert_eq!(saved.ssh, None);
        assert_eq!(store.get(&saved.id).unwrap().ssh, None);
    }

    #[test]
    fn new_connection_without_secrets_needs_no_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = ssh_cfg(SshAuth::Key);
        c.password_mode = PasswordMode::Ask;
        c.ssh.as_mut().unwrap().secret_mode = PasswordMode::None;
        // A fresh id owns no secret: nothing to remove, so the keyring is not touched.
        let saved = save_connection(&store, &BrokenSecrets, c, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        // Editing it keeps no secret and removes none: still no keyring (#778).
        let mut edited = saved.clone();
        edited.name = "renamed".into();
        save_connection(&store, &BrokenSecrets, edited.clone(), None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), edited);
    }

    #[test]
    fn legacy_sqlite_config_keeps_default_ssl() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let json = r##"{"id":"lite","name":"old","color":"#888","envTag":"dev","kind":"sqlite",
            "host":"","port":0,"user":"","database":null,"sqlitePath":"/tmp/x.db",
            "passwordMode":"none","group":null}"##;
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO connections(id, name, config_json) VALUES('lite', 'old', ?1)",
                params![json],
            )
            .unwrap();
        // An empty host is not "local": without the SQLite exception it would get VerifyFull.
        assert_eq!(store.get("lite").unwrap().ssl, SslConfig::default());
    }

    #[test]
    fn old_config_has_no_mongo_settings() {
        let json = r##"{"id":"pg","name":"old","color":"#888","envTag":"dev","kind":"postgres",
            "host":"h","port":5432,"user":"u","database":null,"sqlitePath":null,
            "passwordMode":"keyring","group":null}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.mongo, None);
    }

    #[test]
    fn old_config_has_no_redis_settings() {
        let json = r##"{"id":"pg","name":"old","color":"#888","envTag":"dev","kind":"postgres",
            "host":"h","port":5432,"user":"u","database":null,"sqlitePath":null,
            "passwordMode":"keyring","group":null}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.redis, None);
        // A Redis config: the settings round-trip; a missing separator is ":".
        let json = r##"{"id":"r","name":"cache","color":"#888","envTag":"dev","kind":"redis",
            "host":"h","port":6379,"user":"","database":"3","sqlitePath":null,
            "passwordMode":"none","group":null,
            "ssl":{"mode":"verifyFull","caFile":null,"certFile":null,"keyFile":null},
            "redis":{"separator":"/"}}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.kind, DriverKind::Redis);
        assert_eq!(
            cfg.redis,
            Some(RedisSettings {
                separator: "/".into()
            })
        );
        let v = serde_json::to_value(&cfg).unwrap();
        assert_eq!(v["redis"], serde_json::json!({"separator": "/"}));
        assert_eq!(v["kind"], "redis");
        let defaults: RedisSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.separator, ":");
        assert_eq!(RedisSettings::default(), defaults);
    }

    #[test]
    fn legacy_redis_config_without_ssl_gets_a_redis_mode() {
        let json = |host: &str| {
            format!(
                r##"{{"id":"r","name":"n","color":"#888","envTag":"dev","kind":"redis",
                "host":"{host}","port":6379,"user":"","database":null,"sqlitePath":null,
                "passwordMode":"none","group":null}}"##
            )
        };
        assert_eq!(
            ConnectionStore::parse(&json("localhost")).unwrap().ssl.mode,
            SslMode::Disable
        );
        assert_eq!(
            ConnectionStore::parse(&json("cache.example.com"))
                .unwrap()
                .ssl
                .mode,
            SslMode::VerifyFull
        );
    }

    #[test]
    fn mongo_settings_wire_shape() {
        let m = MongoSettings {
            srv: true,
            extra_hosts: vec!["h2:27018".into()],
            auth_source: Some("admin".into()),
            auth_mechanism: MongoAuth::ScramSha256,
            replica_set: None,
            options: vec![("appName".into(), "tm".into())],
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "srv": true, "extraHosts": ["h2:27018"], "authSource": "admin",
                "authMechanism": "scramSha256", "replicaSet": null,
                "options": [["appName", "tm"]]
            })
        );
        assert_eq!(serde_json::from_value::<MongoSettings>(v).unwrap(), m);
        assert_eq!(
            serde_json::to_value(DriverKind::MongoDb).unwrap(),
            serde_json::json!("mongoDb")
        );
    }

    /// Every table and index of the file, sorted.
    fn schema(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT type || ' ' || name FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY 1",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn every_older_version_migrates_to_the_latest() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.db");
        drop(ConnectionStore::open(&fresh).unwrap());
        let latest = schema(&Connection::open(&fresh).unwrap());
        assert_eq!(SCHEMA_VERSION, MIGRATIONS.len() as i64);
        for table in [
            "connections",
            "query_history",
            "session_state",
            "boards",
            "mongo_queries",
        ] {
            assert!(latest.contains(&format!("table {table}")), "{latest:?}");
        }
        for k in 0..MIGRATIONS.len() {
            // A file written by the build whose last migration was number k.
            let path = dir.path().join(format!("v{k}.db"));
            {
                let c = Connection::open(&path).unwrap();
                for sql in &MIGRATIONS[..k] {
                    c.execute_batch(sql).unwrap();
                }
                c.pragma_update(None, "user_version", k as i64).unwrap();
            }
            drop(ConnectionStore::open(&path).unwrap());
            let c = Connection::open(&path).unwrap();
            assert_eq!(user_version(&c), SCHEMA_VERSION, "from {k}");
            assert_eq!(schema(&c), latest, "from {k}");
        }
    }

    /// A file of the build before `mongo_queries` (version 3) keeps its data and gains the
    /// table; a query recorded afterwards is listed.
    #[test]
    fn migration_from_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 3).unwrap();
            c.execute_batch(
                r##"INSERT INTO connections VALUES('c', 'c', '{"id":"c","name":"c","color":"#888","envTag":"local","kind":"mongoDb","host":"h","port":27017,"user":"u","database":null,"sqlitePath":null,"passwordMode":"none","group":null}');
                   INSERT INTO query_history(connection_id, sql, executed_at) VALUES('c', 'select 1', 1);
                   INSERT INTO boards VALUES('b', 'c', 'Board', '{}', 1);"##,
            )
            .unwrap();
        }
        let store = ConnectionStore::open(&path).unwrap();
        let q = crate::driver::mongo::query::DocumentQuery {
            filter: "{a: 1}".into(),
            ..Default::default()
        };
        assert!(crate::mongo_queries::record(&store, "c", "db", "coll", &q).unwrap());
        drop(store);
        let c = Connection::open(&path).unwrap();
        assert_eq!(user_version(&c), SCHEMA_VERSION);
        assert!(MIGRATIONS[3].contains("CREATE TABLE IF NOT EXISTS mongo_queries("));
        let count = |table: &str| -> i64 {
            c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        for table in ["connections", "query_history", "boards", "mongo_queries"] {
            assert_eq!(count(table), 1, "{table}");
        }
    }

    #[test]
    fn deleting_connection_deletes_its_queries() {
        use crate::driver::mongo::query::DocumentQuery;
        use crate::mongo_queries::{list, record, set_favorite};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        let sec = MemorySecretStore::new();
        let a = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        let b = save_connection(&store, &sec, cfg("b", PasswordMode::Ask), None, None).unwrap();
        let q = |f: &str| DocumentQuery {
            filter: f.into(),
            ..Default::default()
        };
        for id in [&a.id, &b.id] {
            record(&store, id, "db", "coll", &q("{email: 'ann@example.com'}")).unwrap();
            record(&store, id, "db", "coll", &q("{n: 1}")).unwrap();
            let fav = list(&store, id, "db", "coll").unwrap()[0].id;
            set_favorite(&store, id, fav, Some("Mine")).unwrap();
        }
        delete_connection(&store, &sec, &a.id).unwrap();
        // Favorites included; the other connection keeps its queries.
        assert!(list(&store, &a.id, "db", "coll").unwrap().is_empty());
        assert_eq!(list(&store, &b.id, "db", "coll").unwrap().len(), 2);
        let left: i64 = store
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM mongo_queries WHERE connection_id = ?1",
                    params![a.id],
                    |r| r.get(0),
                )
                .map_err(io_err)
            })
            .unwrap();
        assert_eq!(left, 0);
        // Rows an older build left behind for a deleted connection go at the next open.
        store
            .with_conn(|c| {
                c.execute(
                    "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, used_at)
                     VALUES('gone', 'db', 'coll', '{}', 1)",
                    [],
                )
                .map_err(io_err)
            })
            .unwrap();
        drop(store);
        let store = ConnectionStore::open(&path).unwrap();
        assert!(list(&store, "gone", "db", "coll").unwrap().is_empty());
        assert_eq!(list(&store, &b.id, "db", "coll").unwrap().len(), 2);
    }

    #[test]
    fn a_newer_version_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE later(x);").unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 5)
                .unwrap();
        }
        drop(ConnectionStore::open(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        assert_eq!(user_version(&c), SCHEMA_VERSION + 5);
        assert_eq!(schema(&c), ["table later"]);
    }

    // ---- #483: no password in a saved field ----

    const PW: &str = "fixture-pass";

    /// Whether any file under `dir` (app.db and its journal or WAL) holds `needle`.
    fn files_hold(dir: &Path, needle: &str) -> bool {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                stack.extend(std::fs::read_dir(&p).unwrap().map(|e| e.unwrap().path()));
            } else if let Ok(bytes) = std::fs::read(&p)
                && bytes.windows(needle.len()).any(|w| w == needle.as_bytes())
            {
                return true;
            }
        }
        false
    }

    /// A connection of `kind` as the URL import builds it (its password apart).
    fn imported(kind: DriverKind) -> ConnectionConfig {
        let mut c = cfg("db.example.com", PasswordMode::Keyring);
        c.kind = kind;
        c.host = "db.example.com".into();
        c.user = "app".into();
        c.database = Some(if kind == DriverKind::Redis { "2" } else { "shop" }.into());
        c.mongo = (kind == DriverKind::MongoDb).then(|| MongoSettings {
            srv: false,
            extra_hosts: vec!["db2.example.com:27018".into()],
            auth_source: None,
            auth_mechanism: MongoAuth::Default,
            replica_set: None,
            options: vec![("appName".into(), "tablemax".into())],
        });
        c.redis = (kind == DriverKind::Redis).then(RedisSettings::default);
        c
    }

    const ENGINES: [DriverKind; 7] = [
        DriverKind::Postgres,
        DriverKind::MySql,
        DriverKind::MariaDb,
        DriverKind::SqlServer,
        DriverKind::ClickHouse,
        DriverKind::MongoDb,
        DriverKind::Redis,
    ];

    #[test]
    fn an_imported_connection_is_saved_without_its_password_in_any_byte() {
        for kind in ENGINES {
            let dir = tempfile::tempdir().unwrap();
            let store = open(&dir);
            let sec = MemorySecretStore::new();
            let saved = save_connection(&store, &sec, imported(kind), Some(PW.into()), None).unwrap();
            let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
            assert_eq!(sec.get(&key).unwrap().as_deref(), Some(PW), "{kind:?}: in the keyring");
            assert!(!format!("{saved:?}").contains("fixture"), "{kind:?}: Debug");
            assert!(!format!("{:?}", store.list().unwrap()).contains("fixture"));
            drop(store);
            assert!(!files_hold(dir.path(), "fixture"), "{kind:?}: on disk");
        }
    }

    #[test]
    fn a_host_holding_a_url_user_info_or_a_parameter_is_never_saved() {
        for kind in ENGINES {
            for host in [
                format!("postgres://app:{PW}@db.example.com/shop"),
                format!("app:{PW}@db.example.com"),
                format!(":{PW}@db.example.com"),
                format!("db.example.com;password={PW}"),
                format!("Server=db.example.com;Pwd={PW}"),
                format!("db.example.com?password={PW}"),
                "db.example.com/shop".into(),
                "db example.com".into(),
                "db.example.com\0".into(),
            ] {
                let dir = tempfile::tempdir().unwrap();
                let store = open(&dir);
                let mut c = imported(kind);
                c.host = host.clone();
                assert_eq!(host_problem(&c), Some(HOST_ONLY), "{kind:?} {host:?}");
                let err = save_connection(&store, &MemorySecretStore::new(), c, None, None).unwrap_err();
                assert_eq!(err.kind, ErrorKind::Invalid, "{kind:?} {host:?}");
                assert!(!err.message.contains("fixture") && !err.message.contains("example"));
                assert!(store.list().unwrap().is_empty());
                drop(store);
                assert!(!files_hold(dir.path(), "fixture"), "{kind:?} {host:?}: on disk");
            }
            for host in ["db.example.com", "10.0.0.5", "::1", "db_1"] {
                let mut c = imported(kind);
                c.host = host.into();
                assert_eq!(host_problem(&c), None, "{kind:?} {host:?}");
            }
        }
        // PostgreSQL's socket directory; SQLite has no host.
        let mut pg = imported(DriverKind::Postgres);
        pg.host = "/var/run/postgresql".into();
        assert_eq!(host_problem(&pg), None);
        pg.host = format!("/tmp/app:{PW}@x");
        assert_eq!(host_problem(&pg), Some(HOST_ONLY));
        let mut my = imported(DriverKind::MySql);
        my.host = "/var/run/mysqld".into();
        assert_eq!(host_problem(&my), Some(HOST_ONLY));
        let mut lite = sqlite_cfg(PasswordMode::None);
        lite.host = format!("app:{PW}@x");
        assert_eq!(host_problem(&lite), None);
        // An SSH host and MongoDB's other hosts are hosts too.
        let mut tunnel = ssh_cfg(SshAuth::Password);
        tunnel.ssh.as_mut().unwrap().host = "deploy:tunnel-pass@bastion".into();
        assert_eq!(host_problem(&tunnel), Some(SSH_HOST_ONLY));
        let mut mongo = imported(DriverKind::MongoDb);
        mongo.mongo.as_mut().unwrap().extra_hosts = vec![format!("app:{PW}@db2.example.com:27018")];
        assert_eq!(host_problem(&mongo), Some(MONGO_HOSTS_ONLY));
        for m in [HOST_ONLY, SSH_HOST_ONLY, MONGO_HOSTS_ONLY] {
            assert!(!m.contains("fixture") && !m.contains("tunnel-pass"));
        }
    }

    /// Writes `c` as an earlier build did, without the checks of `save_connection`.
    fn stored_as_before(store: &ConnectionStore, id: &str, mut c: ConnectionConfig) -> ConnectionConfig {
        c.id = id.into();
        store.upsert(&c).unwrap();
        c
    }

    #[test]
    fn a_password_found_in_a_saved_field_moves_to_the_keyring_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut url_host = imported(DriverKind::Postgres);
        url_host.host = format!("postgresql://app:{}@db.example.com:5433/shop", "fixture%40pass");
        url_host.user = String::new();
        url_host.database = None;
        stored_as_before(&store, "url-host", url_host);
        let mut info_host = imported(DriverKind::MySql);
        info_host.host = format!("app:{PW}@db.example.com");
        stored_as_before(&store, "info-host", info_host);
        let mut ado = imported(DriverKind::SqlServer);
        ado.host = format!("db.example.com;Pwd={PW}");
        stored_as_before(&store, "ado", ado);
        let mut named = imported(DriverKind::Postgres);
        named.name = format!("postgres://app:{PW}@db.example.com/shop");
        named.database = Some(format!("shop;password={PW}"));
        stored_as_before(&store, "named", named);
        let mut mongo = imported(DriverKind::MongoDb);
        mongo.mongo.as_mut().unwrap().extra_hosts = vec![format!("app:{PW}@db2.example.com:27018")];
        stored_as_before(&store, "mongo", mongo);
        let mut tunnel = ssh_cfg(SshAuth::Password);
        tunnel.ssh.as_mut().unwrap().host = "deploy:tunnel-pass@bastion.example.com:2222".into();
        tunnel.ssh.as_mut().unwrap().user = None;
        stored_as_before(&store, "tunnel", tunnel);
        let clean = stored_as_before(&store, "clean", imported(DriverKind::Redis));
        // The probe sees what an earlier build left on disk.
        assert!(files_hold(dir.path(), "fixture") && files_hold(dir.path(), "tunnel-pass"));

        assert_eq!(repair_leaked_secrets(&store, &sec).unwrap().repaired.len(), 6);
        let got = |id: &str| store.get(id).unwrap();
        let secret = |id: &str, kind| sec.get(&SecretKey::new(id, kind)).unwrap();

        let c = got("url-host");
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("db.example.com", 5433, "app"));
        assert_eq!(c.database.as_deref(), Some("shop"));
        assert_eq!(c.password_mode, PasswordMode::Keyring);
        assert_eq!(secret("url-host", SecretKind::DbPassword).as_deref(), Some("fixture@pass"));
        let c = got("info-host");
        assert_eq!((c.host.as_str(), c.user.as_str()), ("db.example.com", "app"));
        assert_eq!(secret("info-host", SecretKind::DbPassword).as_deref(), Some(PW));
        assert_eq!(secret("ado", SecretKind::DbPassword).as_deref(), Some(PW));
        assert_eq!(got("named").name, "postgres://app@db.example.com/shop");
        assert_eq!(got("named").database.as_deref(), Some("shop"));
        assert_eq!(got("mongo").mongo.unwrap().extra_hosts, ["db2.example.com:27018"]);
        let ssh = got("tunnel").ssh.unwrap();
        assert_eq!((ssh.host.as_str(), ssh.port, ssh.user.as_deref()), ("bastion.example.com", Some(2222), Some("deploy")));
        assert_eq!(secret("tunnel", SecretKind::SshPassword).as_deref(), Some("tunnel-pass"));
        assert_eq!(got("clean"), clean);
        for c in store.list().unwrap() {
            assert_eq!(host_problem(&c), None, "{}", c.id);
            assert!(!format!("{c:?}").contains("fixture") && !format!("{c:?}").contains("tunnel-pass"));
        }
        // Once repaired, nothing is left to do.
        assert_eq!(repair_leaked_secrets(&store, &sec).unwrap(), LeakRepair::default());
        drop(store);
        assert!(!files_hold(dir.path(), "fixture"), "on disk");
        assert!(!files_hold(dir.path(), "tunnel-pass"), "on disk");
    }

    #[test]
    fn without_a_keyring_a_found_password_is_dropped_and_asked_at_connect() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = imported(DriverKind::Postgres);
        c.host = format!("app:{PW}@db.example.com");
        stored_as_before(&store, "a", c);
        assert_eq!(repair_leaked_secrets(&store, &BrokenSecrets).unwrap().repaired, ["a"]);
        let c = store.get("a").unwrap();
        assert_eq!((c.host.as_str(), c.password_mode), ("db.example.com", PasswordMode::Ask));
        drop(store);
        assert!(!files_hold(dir.path(), "fixture"));
    }

    #[test]
    fn a_stored_secret_and_an_ask_storage_are_kept_by_the_repair() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut kept = imported(DriverKind::Postgres);
        kept.host = format!("app:{PW}@db.example.com");
        stored_as_before(&store, "kept", kept);
        sec.set(&SecretKey::new("kept", SecretKind::DbPassword), "typed-later").unwrap();
        let mut ask = imported(DriverKind::Postgres);
        ask.host = format!("app:{PW}@db.example.com");
        ask.password_mode = PasswordMode::Ask;
        stored_as_before(&store, "ask", ask);
        assert_eq!(repair_leaked_secrets(&store, &sec).unwrap().repaired.len(), 2);
        let key = |id: &str| SecretKey::new(id, SecretKind::DbPassword);
        assert_eq!(sec.get(&key("kept")).unwrap().as_deref(), Some("typed-later"));
        assert_eq!(store.get("kept").unwrap().password_mode, PasswordMode::Keyring);
        assert_eq!(sec.get(&key("ask")).unwrap(), None);
        assert_eq!(store.get("ask").unwrap().password_mode, PasswordMode::Ask);
    }

    /// The cases `src/lib/urlParts.test.ts` reads too: both sides split a text the same way.
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SharedCases {
        user_info: Vec<UserInfoCase>,
        secret_names: SecretNames,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct UserInfoCase {
        text: String,
        user_info: Option<String>,
        host: String,
        password: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SecretNames {
        secret: Vec<String>,
        not_secret: Vec<String>,
    }
    fn shared_cases() -> SharedCases {
        serde_json::from_str(include_str!("../../src/lib/user-info-cases.json")).unwrap()
    }

    #[test]
    fn the_repair_splits_a_text_as_the_url_import_does() {
        for case in shared_cases().user_info {
            let rest = without_scheme(&case.text);
            let found = user_info_end(rest).map(|at| rest[..at].to_string());
            assert_eq!(found, case.user_info, "{}", case.text);
            let parts = host_text(&case.text).unwrap();
            assert_eq!(parts.host, case.host, "{}", case.text);
            assert_eq!(parts.password, case.password, "{}", case.text);
        }
    }

    #[test]
    fn secret_parameter_names_are_whole_words_on_both_sides() {
        let names = shared_cases().secret_names;
        for n in names.secret {
            assert!(is_secret_name(&n), "{n}");
        }
        for n in names.not_secret {
            assert!(!is_secret_name(&n), "{n}");
        }
    }

    #[test]
    fn an_at_after_a_host_never_moves_a_connection_nor_its_stored_password() {
        // Review of #586: the first "@" after a host:port is a parameter's, never a password's end.
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut pg = imported(DriverKind::Postgres);
        pg.host = "postgres://db.example.com/shop?ssh=deploy@bastion".into();
        pg.database = None;
        stored_as_before(&store, "pg", pg);
        let mut mongo = imported(DriverKind::MongoDb);
        mongo.host = "mongodb://h:27017/?appName=a@b".into();
        stored_as_before(&store, "mongo", mongo);
        for id in ["pg", "mongo"] {
            sec.set(&SecretKey::new(id, SecretKind::DbPassword), "Tablemax-test-1").unwrap();
        }
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!(done, LeakRepair::default(), "no password found: nothing to say");
        let pg = store.get("pg").unwrap();
        assert_eq!((pg.host.as_str(), pg.port, pg.database.as_deref()), ("db.example.com", 5432, Some("shop")));
        let mongo = store.get("mongo").unwrap();
        assert_eq!((mongo.host.as_str(), mongo.port), ("h", 27017));
        for id in ["pg", "mongo"] {
            assert_eq!(store.get(id).unwrap().password_mode, PasswordMode::Keyring);
            let key = SecretKey::new(id, SecretKind::DbPassword);
            assert_eq!(sec.get(&key).unwrap().as_deref(), Some("Tablemax-test-1"), "{id}: untouched");
        }
    }

    #[test]
    fn a_name_or_a_group_loses_only_a_url_password_and_never_moves_the_storage() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut words = imported(DriverKind::Redis);
        words.name = "Analytics & Passport=EU".into();
        words.group = Some("Bypass=legacy".into());
        words.password_mode = PasswordMode::None;
        let words = stored_as_before(&store, "words", words);
        let mut url = imported(DriverKind::Redis);
        url.name = format!("redis://app:{PW}@db.example.com");
        url.password_mode = PasswordMode::None;
        stored_as_before(&store, "url", url);
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!(done.repaired, ["url"]);
        assert_eq!(store.get("words").unwrap(), words);
        let url = store.get("url").unwrap();
        assert_eq!((url.name.as_str(), url.password_mode), ("redis://app@db.example.com", PasswordMode::None));
        for id in ["words", "url"] {
            assert_eq!(sec.get(&SecretKey::new(id, SecretKind::DbPassword)).unwrap(), None, "{id}");
        }
    }

    #[test]
    fn the_trace_of_a_password_cut_short_by_an_earlier_import_is_read_back() {
        // `postgres://app:1234/fixture-pass@db.example.com/shop` imported before #483.
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut cut = imported(DriverKind::Postgres);
        (cut.host, cut.port, cut.user) = ("app".into(), 1234, String::new());
        cut.database = Some(format!("{PW}@db.example.com/shop"));
        stored_as_before(&store, "cut", cut);
        // `sqlite://app:1234/fixture-pass@x/tmp/x.db`: no file there, the path is read back.
        let mut lite = sqlite_cfg(PasswordMode::None);
        lite.sqlite_path = Some(format!("/{PW}@x/nowhere-483/x.db"));
        stored_as_before(&store, "lite", lite);
        // The same shape on a file that exists is a real path: left, named to check.
        let real = dir.path().join("me@corp");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("x.db"), b"").unwrap();
        let mut kept = sqlite_cfg(PasswordMode::None);
        kept.sqlite_path = Some(real.join("x.db").to_string_lossy().into_owned());
        let kept_path = kept.sqlite_path.clone();
        stored_as_before(&store, "kept", kept);
        // A database holding an "@" without a server after it: left, named to check.
        let mut team = imported(DriverKind::Postgres);
        team.user = String::new();
        team.database = Some("team@corp".into());
        let team = stored_as_before(&store, "team", team);

        let done = repair_leaked_secrets(&store, &sec).unwrap();
        let cut = store.get("cut").unwrap();
        assert_eq!(
            (cut.host.as_str(), cut.port, cut.user.as_str(), cut.database.as_deref()),
            ("db.example.com", 5432, "app", Some("shop"))
        );
        let key = SecretKey::new("cut", SecretKind::DbPassword);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("1234/fixture-pass"));
        assert_eq!(store.get("lite").unwrap().sqlite_path.as_deref(), Some("/nowhere-483/x.db"));
        assert_eq!(store.get("kept").unwrap().sqlite_path, kept_path);
        assert_eq!(store.get("team").unwrap(), team);
        assert_eq!(done.repaired, ["cut", "lite"]);
        // A real path with "@" in a later part never looks like that trace.
        assert_eq!(done.check, ["team"]);
        // The notice names them once, never a value; a deleted connection leaves it.
        let notice = store.take_repair_notice().unwrap();
        assert_eq!(notice.repaired, ["db.example.com", "lite"]);
        assert_eq!(notice.check, ["db.example.com"]);
        assert!(!format!("{notice:?}").contains("fixture"));
        assert_eq!(store.take_repair_notice().unwrap(), RepairNotice::default());
        // Checked rows are said once: the next start is quiet.
        repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!(store.take_repair_notice().unwrap(), RepairNotice::default());
        store.delete("team").unwrap();
        let left: i64 = store
            .with_conn(|c| c.query_row("SELECT COUNT(*) FROM secret_repairs WHERE connection_id = 'team'", [], |r| r.get(0)).map_err(io_err))
            .unwrap();
        assert_eq!(left, 0);
        drop(store);
        assert!(!files_hold(dir.path(), "fixture"));
    }

    #[test]
    fn a_working_connection_with_an_at_in_its_database_is_never_moved() {
        // Second pass on #586: host localhost, no user, database ops@example.com, a stored
        // password. Moving it would send that password to example.com.
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut ops = imported(DriverKind::Postgres);
        (ops.host, ops.user) = ("localhost".into(), String::new());
        ops.database = Some("ops@example.com".into());
        let ops = stored_as_before(&store, "ops", ops);
        sec.set(&SecretKey::new("ops", SecretKind::DbPassword), "Tablemax-test-1").unwrap();
        // The shape of an earlier cut-short import, but a password is stored: only named.
        let mut cut = imported(DriverKind::Postgres);
        (cut.host, cut.port, cut.user) = ("app".into(), 1234, String::new());
        cut.database = Some(format!("{PW}@db.example.com/shop"));
        let cut = stored_as_before(&store, "cut", cut);
        sec.set(&SecretKey::new("cut", SecretKind::DbPassword), "Tablemax-test-1").unwrap();
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!(done, LeakRepair { check: vec!["cut".into(), "ops".into()], ..Default::default() });
        assert_eq!(store.get("ops").unwrap(), ops);
        assert_eq!(store.get("cut").unwrap(), cut);
        for id in ["ops", "cut"] {
            let key = SecretKey::new(id, SecretKind::DbPassword);
            assert_eq!(sec.get(&key).unwrap().as_deref(), Some("Tablemax-test-1"), "{id}");
        }
    }

    #[test]
    fn a_host_read_from_a_text_cut_short_is_named_at_once_and_no_longer_uses_the_stored_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut m = imported(DriverKind::MongoDb);
        m.host = "mongodb://alice:12/cretz@dbhost".into();
        (m.user, m.database) = (String::new(), None);
        stored_as_before(&store, "m", m);
        sec.set(&SecretKey::new("m", SecretKind::DbPassword), "Tablemax-test-1").unwrap();
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!(done.check, ["m"], "named in the same start");
        let m = store.get("m").unwrap();
        assert!(!m.host.contains('@') && host_problem(&m).is_none());
        // The host is a guess: the stored password is not sent there without asking.
        assert_eq!(m.password_mode, PasswordMode::Ask);
        assert_eq!(store.take_repair_notice().unwrap().check.len(), 1);
    }

    /// A keyring that says yes to a write and keeps nothing (locked, cancelled unlock prompt).
    struct ForgetfulSecrets;

    impl SecretStore for ForgetfulSecrets {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, _: &SecretKey, _: &str) -> AppResult<()> {
            Ok(())
        }
        fn get(&self, _: &SecretKey) -> AppResult<Option<String>> {
            Ok(None)
        }
        fn delete(&self, _: &SecretKey) -> AppResult<()> {
            Ok(())
        }
    }

    #[test]
    fn a_keyring_that_does_not_keep_the_password_leaves_the_connection_asking() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = imported(DriverKind::Postgres);
        c.host = format!("app:{PW}@db.example.com");
        stored_as_before(&store, "a", c);
        assert_eq!(repair_leaked_secrets(&store, &ForgetfulSecrets).unwrap().repaired, ["a"]);
        let c = store.get("a").unwrap();
        assert_eq!((c.host.as_str(), c.password_mode), ("db.example.com", PasswordMode::Ask));
        drop(store);
        assert!(!files_hold(dir.path(), "fixture"));
    }

    #[test]
    fn a_connection_that_asks_for_its_password_is_never_rebuilt() {
        // Third pass on #586: under Ask the password typed at the next connect would go to the
        // rebuilt host. Any host, `LOCALHOST` in capitals too.
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let hosts = ["db", "pg-prod", "intranet", "DB-PROD", "db_1", "LOCALHOST"];
        let mut before = Vec::new();
        for (i, host) in hosts.iter().enumerate() {
            let mut c = imported(DriverKind::Postgres);
            (c.host, c.user, c.password_mode) = (host.to_string(), String::new(), PasswordMode::Ask);
            c.database = Some("ops@example.com".into());
            before.push(stored_as_before(&store, &format!("ask{i}"), c));
        }
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert!(done.repaired.is_empty() && done.rebuilt.is_empty());
        assert_eq!(done.check.len(), hosts.len());
        for c in before {
            assert_eq!(store.get(&c.id).unwrap(), c, "{}", c.host);
            assert!(!store.is_rebuilt(&c.id).unwrap());
        }
        assert!(store.take_repair_notice().unwrap().rebuilt.is_empty());
    }

    #[test]
    fn a_rebuilt_connection_is_named_with_its_new_host_and_waits_for_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = imported(DriverKind::Postgres);
        (c.host, c.port, c.user) = ("app".into(), 1234, String::new());
        c.database = Some("fixture-db@db.example.com/shop".into());
        c.name = "Old import".into();
        stored_as_before(&store, "old", c);
        let done = repair_leaked_secrets(&store, &sec).unwrap();
        assert_eq!((done.repaired.as_slice(), done.rebuilt.as_slice()), (&["old".to_string()][..], &["old".to_string()][..]));
        let fixed = store.get("old").unwrap();
        assert_eq!((fixed.host.as_str(), fixed.user.as_str()), ("db.example.com", "app"));
        assert!(store.is_rebuilt("old").unwrap());
        let notice = store.take_repair_notice().unwrap();
        assert_eq!(notice.rebuilt, [RebuiltConnection { name: "Old import".into(), host: "db.example.com".into() }]);
        assert_eq!(notice.repaired, ["Old import"]);
        assert!(!format!("{notice:?}").contains("fixture"));
        // Saved from its form: checked, it connects again.
        save_connection(&store, &sec, fixed, None, None).unwrap();
        assert!(!store.is_rebuilt("old").unwrap());
    }

    /// Counts every keyring call, and can be made unavailable (every call fails).
    #[derive(Default)]
    struct Spy {
        inner: MemorySecretStore,
        down: std::sync::atomic::AtomicBool,
        calls: Mutex<[usize; 4]>,
    }

    impl Spy {
        fn hit(&self, i: usize) -> AppResult<()> {
            self.calls.lock().unwrap()[i] += 1;
            if self.down.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AppError::new(ErrorKind::Secret, "keyring get failed: no Secret Service"));
            }
            Ok(())
        }
        fn set_down(&self, down: bool) {
            self.down.store(down, std::sync::atomic::Ordering::SeqCst);
        }
        /// (reads, sets, deletes) since the last call; reads are `get` + `read_previous`.
        fn take(&self) -> (usize, usize, usize) {
            let c = std::mem::take(&mut *self.calls.lock().unwrap());
            (c[0] + c[1], c[2], c[3])
        }
    }

    impl SecretStore for Spy {
        fn available(&self) -> bool {
            !self.down.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
            self.hit(2)?;
            self.inner.set(key, value)
        }
        fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
            self.hit(0)?;
            self.inner.get(key)
        }
        fn read_previous(&self, key: &SecretKey) -> AppResult<crate::secrets::Stored> {
            self.hit(1)?;
            Ok(self.inner.get(key)?.map_or(crate::secrets::Stored::Nothing, crate::secrets::Stored::Value))
        }
        fn delete(&self, key: &SecretKey) -> AppResult<()> {
            self.hit(3)?;
            self.inner.delete(key)
        }
    }

    /// #778: a save that sets and removes no secret never touches the keyring, so a
    /// connection that stores none can be edited where there is no keyring.
    #[test]
    fn a_save_without_secret_changes_never_touches_the_keyring() {
        let mut sqlite = cfg("lite", PasswordMode::None);
        (sqlite.kind, sqlite.sqlite_path) = (DriverKind::Sqlite, Some("/tmp/a.db".into()));
        let mut tunnel_ask = cfg("tunnel", PasswordMode::Ask);
        tunnel_ask.ssh = Some(ssh_settings(SshAuth::Agent, PasswordMode::None));
        for (label, base) in [
            ("sqlite", sqlite),
            ("ask", cfg("ask", PasswordMode::Ask)),
            ("none", cfg("none", PasswordMode::None)),
            ("ask + agent tunnel", tunnel_ask),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = open(&dir);
            let sec = Spy::default();
            let saved = save_connection(&store, &sec, base, None, None).unwrap();
            assert_eq!(sec.take(), (0, 0, 0), "{label}: a new connection");
            sec.set_down(true);
            let mut edited = saved.clone();
            edited.name = "renamed".into();
            edited.color = "#123456".into();
            let again = save_connection(&store, &sec, edited.clone(), None, None).unwrap_or_else(|e| panic!("{label}: {e:?}"));
            assert_eq!(store.get(&again.id).unwrap(), edited, "{label}");
            assert_eq!(sec.take(), (0, 0, 0), "{label}: an edit");
        }
    }

    /// A kept keyring password with no tunnel: a rename or a colour never reads it.
    #[test]
    fn a_rename_of_a_keyring_connection_needs_no_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Spy::default();
        let saved = save_connection(&store, &sec, cfg("db", PasswordMode::Keyring), Some("pw".into()), None).unwrap();
        sec.take();
        sec.set_down(true);
        let mut edited = saved.clone();
        edited.name = "renamed".into();
        save_connection(&store, &sec, edited.clone(), None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), edited);
        assert_eq!(sec.take(), (0, 0, 0));
        sec.set_down(false);
        assert_eq!(sec.inner.get(&SecretKey::new(&saved.id, SecretKind::DbPassword)).unwrap().as_deref(), Some("pw"));
    }

    /// What a keyring-mode connection needs from the keyring is unchanged: a new password
    /// reads the previous one and sets the new one; removing a secret reads it, then deletes
    /// it, and a keyring that is unavailable then still refuses the save with the row as it was.
    #[test]
    fn keyring_calls_of_the_saves_that_do_change_a_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Spy::default();
        let saved = save_connection(&store, &sec, cfg("db", PasswordMode::Keyring), Some("pw".into()), None).unwrap();
        assert_eq!(sec.take(), (0, 1, 0), "a new connection");
        let mut host = saved.clone();
        host.host = "other.example.com".into();
        save_connection(&store, &sec, host.clone(), None, None).unwrap_err();
        assert_eq!(sec.take(), (0, 0, 0), "another host without a password is refused, no keyring");
        let host = save_connection(&store, &sec, host, Some("pw2".into()), None).unwrap();
        assert_eq!(sec.take(), (1, 1, 0), "another host with its password");
        save_connection(&store, &sec, host.clone(), Some("pw3".into()), None).unwrap();
        assert_eq!(sec.take(), (1, 1, 0), "a new password");
        let mut ask = host.clone();
        ask.password_mode = PasswordMode::Ask;
        sec.set_down(true);
        let err = save_connection(&store, &sec, ask.clone(), None, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret, "removing the secret needs the keyring");
        assert_eq!(store.get(&host.id).unwrap(), host);
        sec.set_down(false);
        sec.take();
        save_connection(&store, &sec, ask, None, None).unwrap();
        assert_eq!(sec.take(), (1, 0, 1), "switch to ask each time");
        assert!(sec.inner.get(&SecretKey::new(&host.id, SecretKind::DbPassword)).unwrap().is_none());
    }

    /// A tunnel secret that is no longer kept (agent auth) is removed.
    #[test]
    fn a_tunnel_secret_no_longer_kept_is_still_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = Spy::default();
        let saved = saved_with_secrets_spy(&store, &sec);
        sec.take();
        let mut edited = saved.clone();
        edited.ssh.as_mut().unwrap().auth = SshAuth::Agent;
        // Another SSH target: the DB password is typed again.
        save_connection(&store, &sec, edited, Some("db2".into()), None).unwrap();
        assert_eq!(sec.take(), (3, 1, 1));
        let id = &saved.id;
        assert!(sec.inner.get(&SecretKey::new(id, SecretKind::SshPassword)).unwrap().is_none());
        assert_eq!(sec.inner.get(&SecretKey::new(id, SecretKind::DbPassword)).unwrap().as_deref(), Some("db2"));
    }

    fn saved_with_secrets_spy(store: &ConnectionStore, sec: &Spy) -> ConnectionConfig {
        save_connection(store, sec, ssh_cfg(SshAuth::Password), Some("db".into()), Some("ssh".into())).unwrap()
    }

    /// #778: an entry no row accounts for (an old failed save left it) is never kept by a
    /// switch from Ask to keyring with no password typed.
    #[test]
    fn a_stale_entry_is_not_kept_when_a_row_switches_to_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut base = ssh_cfg(SshAuth::Password);
        base.password_mode = PasswordMode::Ask;
        base.ssh.as_mut().unwrap().secret_mode = PasswordMode::Ask;
        let saved = save_connection(&store, &sec, base, None, None).unwrap();
        for kind in [SecretKind::DbPassword, SecretKind::SshPassword] {
            sec.set(&SecretKey::new(&saved.id, kind), "planted").unwrap();
        }
        let mut db = saved.clone();
        db.password_mode = PasswordMode::Keyring;
        let err = save_connection(&store, &sec, db, None, None).unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Auth, "password required"));
        let mut tunnel = saved.clone();
        tunnel.ssh.as_mut().unwrap().secret_mode = PasswordMode::Keyring;
        let err = save_connection(&store, &sec, tunnel.clone(), None, None).unwrap_err();
        assert_eq!(err.message, "ssh password required");
        assert_eq!(store.get(&saved.id).unwrap(), saved, "refused: the row is as it was");
        // Typed once, it is saved and replaces the planted entry.
        save_connection(&store, &sec, tunnel, None, Some("typed".into())).unwrap();
        assert_eq!(sec.get(&SecretKey::new(&saved.id, SecretKind::SshPassword)).unwrap().as_deref(), Some("typed"));
    }
}
