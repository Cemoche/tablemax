//! When the app store cannot be written (#593): a read-only data folder or file, a full
//! disk, a store locked by another program, or a store that cannot even be read.
//!
//! The app still starts. [`ConnectionStore::open_or_degraded`] opens `app.db` read-only when
//! it cannot be written (or an empty store in memory when it cannot be read either), refuses
//! every change with a plain message, never writes, truncates or migrates the file, and keeps
//! a notice any window can ask for ([`DataFolderNotice`]).
//!
//! How the refusals work: the file is opened with `SQLITE_OPEN_READONLY`, so SQLite itself
//! refuses any write to it with `SQLITE_READONLY`. Tables a pending migration would have added
//! are created empty as TEMP tables (kept in memory), so that reads find them; then
//! `PRAGMA query_only` refuses writes to those too. Paths that touch something outside the
//! store before writing it (the keyring for a connection) ask [`ConnectionStore::ensure_writable`]
//! first.

use std::any::Any;
use std::fmt::Display;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::Serialize;

use super::MIGRATIONS;
use crate::error::{AppError, ErrorKind};

/// Why the app store was not opened for writing at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StoreProblem {
    /// The data folder or `app.db` cannot be written: read-only, or not this user's.
    ReadOnly,
    /// No space left (or a quota reached) on the disk that holds the data folder.
    DiskFull,
    /// `app.db` stayed locked by another program for the whole busy timeout.
    Locked,
    /// `app.db` exists but cannot be read (not a database, damaged, no read permission):
    /// nothing of it is shown and nothing is written over it.
    Unreadable,
}

/// The one-time notice of a store that could not be written at start: the problem and the
/// data folder it is about (shown locally, to the user whose folder it is).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DataFolderNotice {
    pub problem: StoreProblem,
    pub folder: String,
}

/// Refusal of a change while the store cannot be written: every change of a store opened
/// without writing, whatever the [`StoreProblem`] (the notice at start names it), and a write
/// SQLite refuses as read-only (fixed text).
pub const NOT_SAVED_READ_ONLY: &str = "not saved: TableMax cannot write to its data folder";
/// Refusal of a change when the disk filled up after the start (fixed text).
pub const NOT_SAVED_DISK_FULL: &str = "not saved: the disk that holds TableMax's data folder is full";

/// The refusal of a change to a store that cannot be written.
pub fn refusal() -> AppError {
    AppError::new(ErrorKind::Io, NOT_SAVED_READ_ONLY)
}

/// The cause of a failed SQLite call on the store, when it is one of [`StoreProblem`]'s.
pub fn sqlite_cause(e: &rusqlite::Error) -> Option<StoreProblem> {
    match e.sqlite_error_code()? {
        // SQLITE_READONLY (and its READONLY_DIRECTORY: no journal can be created next to the
        // file), SQLITE_CANTOPEN (a file, e.g. the journal, cannot be created), SQLITE_PERM.
        ErrorCode::ReadOnly | ErrorCode::CannotOpen | ErrorCode::PermissionDenied => Some(StoreProblem::ReadOnly),
        // SQLITE_FULL: ENOSPC on a write, or the page limit.
        ErrorCode::DiskFull => Some(StoreProblem::DiskFull),
        ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => Some(StoreProblem::Locked),
        _ => None,
    }
}

/// Why the file could not be read at start: held by another program (SQLite says busy or
/// locked) or, whatever else SQLite or the OS says, not readable.
pub fn read_failure(e: &rusqlite::Error) -> StoreProblem {
    match sqlite_cause(e) {
        Some(StoreProblem::Locked) => StoreProblem::Locked,
        _ => StoreProblem::Unreadable,
    }
}

/// How long the read of `app.db` waits for another program's lock (SQLite's own default).
pub const READ_WAIT: Duration = Duration::from_secs(5);
/// The same after the write already waited a full busy timeout on that lock: a short last try.
pub const LOCKED_READ_WAIT: Duration = Duration::from_millis(250);

/// The lock waits of the start, injectable so a test can use short ones. Each is wall-clock
/// time ([`wait_for_locks`]), not SQLite's `busy_timeout`.
#[derive(Clone, Copy)]
pub struct Waits {
    /// The write (migration check) waiting for another program's lock.
    pub write: Duration,
    /// The read of the file after a write that did not wait.
    pub read: Duration,
    /// The read after the write already waited a full `write` on that lock.
    pub locked_read: Duration,
}

impl Waits {
    pub const DEFAULT: Self = Self { write: READ_WAIT, read: READ_WAIT, locked_read: LOCKED_READ_WAIT };
}

/// The pauses between two tries of a lock (SQLite's own steps), the last one repeated.
const LOCK_RETRY_STEPS_MS: [u64; 12] = [1, 2, 5, 10, 15, 20, 25, 25, 25, 50, 50, 100];

/// How many times a connection found the file locked (its busy handler's calls).
#[derive(Clone, Default)]
pub struct LockTries(Arc<AtomicU32>);

impl LockTries {
    pub fn count(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
}

/// Makes `conn` wait at most `wait` of WALL-CLOCK time for another program's lock, per
/// locking event, then give up with `SQLITE_BUSY`.
///
/// Why not `busy_timeout`: SQLite's default handler adds up the pauses it ASKED for (1, 2,
/// 5 … 100 ms), not the time that went by. Every pause that oversleeps and every try of the
/// lock between two pauses is extra: on Windows each try of a held file also sleeps twice
/// itself (`winLock` retries the PENDING byte with `Sleep(1)`, a whole timer tick of about
/// 15.6 ms), and a busy macOS runner oversleeps every short pause. So a 5 s timeout lasted
/// 7 to 10 s there (#593). Here the deadline is read from the clock: the wait ends at `wait`
/// whatever the system, plus at most one pause and one try.
pub fn wait_for_locks(conn: &mut Connection, wait: Duration) -> rusqlite::Result<LockTries> {
    let tries = LockTries::default();
    let calls = Arc::clone(&tries.0);
    let mut since = Instant::now();
    conn.busy_handler(Some(move |count: i32| {
        calls.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        // SQLite numbers the calls of one locking event from 0 (it starts again for each
        // statement it prepares or runs).
        if count <= 0 {
            since = now;
        }
        let spent = now.saturating_duration_since(since);
        let Some(left) = wait.checked_sub(spent).filter(|d| !d.is_zero()) else {
            return false;
        };
        let i = usize::try_from(count).unwrap_or(0).min(LOCK_RETRY_STEPS_MS.len() - 1);
        std::thread::sleep(Duration::from_millis(LOCK_RETRY_STEPS_MS[i]).min(left));
        true
    }))?;
    Ok(tries)
}

/// One step of the start on `app.db`, as it went (#593): kept to tell why a start was slow
/// or degraded, in the log and in tests. No path, no SQL text, no data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartStep {
    pub what: &'static str,
    /// `None` when the step succeeded; SQLite's extended result code when it failed (-1: an
    /// error that is not SQLite's).
    pub code: Option<i32>,
    pub took: Duration,
    /// How many times the step found the file locked: 0, it never waited for a lock.
    pub lock_tries: u32,
}

/// The steps of one start on `app.db`, in order.
#[derive(Debug, Clone, Default)]
pub struct StartTrace(Vec<StartStep>);

impl StartTrace {
    pub fn steps(&self) -> &[StartStep] {
        &self.0
    }

    /// Runs one step and records it. `tries`: the lock tries of the step's connection, when
    /// it has one yet.
    pub fn step<T>(
        &mut self,
        what: &'static str,
        tries: Option<&LockTries>,
        f: impl FnOnce() -> rusqlite::Result<T>,
    ) -> rusqlite::Result<T> {
        let before = tries.map_or(0, LockTries::count);
        let started = Instant::now();
        let r = f();
        let took = started.elapsed();
        let code = r.as_ref().err().map(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) => f.extended_code,
            _ => -1,
        });
        let lock_tries = tries.map_or(0, LockTries::count).saturating_sub(before);
        self.0.push(StartStep { what, code, took, lock_tries });
        r
    }
}

impl Display for StartTrace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, s) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("; ")?;
            }
            match s.code {
                None => write!(f, "{} ok", s.what)?,
                Some(c) => write!(f, "{} failed ({c})", s.what)?,
            }
            write!(f, " in {:.3} s", s.took.as_secs_f64())?;
            if s.lock_tries > 0 {
                write!(f, ", {} lock tries", s.lock_tries)?;
            }
        }
        Ok(())
    }
}

/// The cause of a failed file operation on the data folder, when it is one of
/// [`StoreProblem`]'s.
pub fn io_cause(e: &std::io::Error) -> Option<StoreProblem> {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::PermissionDenied | K::ReadOnlyFilesystem => Some(StoreProblem::ReadOnly),
        K::StorageFull | K::QuotaExceeded => Some(StoreProblem::DiskFull),
        _ => None,
    }
}

/// The error of a store call: a write SQLite refused because the store is read-only (or
/// opened without writing) or the disk is full becomes a plain refusal; anything else keeps
/// its text after `area`. A store that is busy (`Locked`) keeps SQLite's text: it is worth a retry.
pub fn store_error<E: Display + 'static>(area: &str, e: E) -> AppError {
    if let Some(se) = (&e as &dyn Any).downcast_ref::<rusqlite::Error>() {
        match sqlite_cause(se) {
            Some(StoreProblem::ReadOnly) => return refusal(),
            Some(StoreProblem::DiskFull) => return AppError::new(ErrorKind::Io, NOT_SAVED_DISK_FULL),
            _ => {}
        }
    }
    AppError::new(ErrorKind::Io, format!("{area}: {e}"))
}

/// Opens an existing `app.db` without ever writing it: read-only, temporary objects in
/// memory, the tables of pending migrations as empty TEMP tables, then `query_only`. Fails
/// when the file cannot be read (missing, not a database, no permission). `wait`: how long
/// it waits for another program's lock, in all ([`wait_for_locks`]).
pub fn open_read_only(path: &Path, wait: Duration, trace: &mut StartTrace) -> rusqlite::Result<Connection> {
    let mut conn = trace.step("open read-only", None, || {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
    })?;
    let tries = wait_for_locks(&mut conn, wait)?;
    trace.step("temp store", Some(&tries), || conn.execute_batch("PRAGMA temp_store = MEMORY;"))?;
    // The first statement that reads the file (its schema): where a held lock is met.
    trace.step("missing tables", Some(&tries), || add_missing_tables(&conn))?;
    trace.step("query only", Some(&tries), || conn.execute_batch("PRAGMA query_only = ON;"))?;
    // Read the file for real: a damaged one fails here rather than at the first list.
    trace.step("read", Some(&tries), || {
        conn.query_row("SELECT COUNT(*) FROM connections", [], |r| r.get::<_, i64>(0))
    })?;
    Ok(conn)
}

/// An empty store in memory, every table present, every write refused: for a data folder
/// whose `app.db` could neither be written nor read.
pub fn open_empty() -> rusqlite::Result<Connection> {
    let conn = Connection::open_in_memory()?;
    for sql in MIGRATIONS {
        conn.execute_batch(sql)?;
    }
    conn.execute_batch("PRAGMA query_only = ON;")?;
    Ok(conn)
}

/// Creates, as empty TEMP tables, the tables of the latest schema that `conn`'s file does not
/// have (its pending migrations). The definitions come from the migrations themselves, run on
/// a scratch database in memory and read back from its schema table, whose text always
/// starts with `CREATE TABLE ` (SQLite normalises it). Indexes are left out: nothing is
/// written to these tables.
fn add_missing_tables(conn: &Connection) -> rusqlite::Result<()> {
    let scratch = Connection::open_in_memory()?;
    for sql in MIGRATIONS {
        scratch.execute_batch(sql)?;
    }
    let mut stmt = scratch.prepare(
        "SELECT name, sql FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let tables = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (name, sql) in tables {
        let present: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type = 'table' AND name = ?1)",
            [&name],
            |r| r.get(0),
        )?;
        if present {
            continue;
        }
        let Some(rest) = sql.strip_prefix("CREATE TABLE ") else {
            return Err(rusqlite::Error::InvalidQuery);
        };
        conn.execute_batch(&format!("CREATE TEMP TABLE {rest}"))?;
    }
    Ok(())
}

// ---- #593: a data folder that cannot be written ----
//
// How these reproduce it: permission bits on a temporary folder or file (a folder 0555, a
// file 0444 / 0000) for "read-only" and "unreadable"; they prove nothing when the tests run
// as root, who writes anyway, so those tests say so and return. A full disk is SQLite's own
// page limit (`max_page_count`, through `open_or_degraded_inner`): writes past it fail with
// SQLITE_FULL like ENOSPC does, but no real file system is filled. Garbage bytes stand for a
// damaged file. A read-only mount (EROFS), a real ENOSPC on the journal, Windows ACLs and
// macOS volumes are not reproduced here (`io_cause` is checked on the OS's own errors).

#[cfg(test)]
mod tests {
    use super::super::{ConnectionStore, MIGRATIONS, SCHEMA_VERSION, delete_connection, save_connection};
    use super::*;
    use crate::secrets::{MemorySecretStore, SecretKey, SecretKind, SecretStore};
    use crate::store::{ConnectionConfig, EnvTag, PasswordMode};

    fn cfg(name: &str) -> ConnectionConfig {
        ConnectionConfig {
            id: String::new(),
            name: name.into(),
            color: "#fff".into(),
            env_tag: EnvTag::Dev,
            kind: crate::driver::DriverKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: "u".into(),
            database: Some("d".into()),
            sqlite_path: None,
            password_mode: PasswordMode::Keyring,
            group: None,
            ssl: Default::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        }
    }

    /// A store at schema version `k` (the build whose last migration was number `k`) holding
    /// one saved connection, `team`.
    fn store_at(path: &Path, k: usize) {
        let c = Connection::open(path).unwrap();
        for sql in &MIGRATIONS[..k] {
            c.execute_batch(sql).unwrap();
        }
        c.pragma_update(None, "user_version", k as i64).unwrap();
        let json = serde_json::to_string(&ConnectionConfig { id: "team".into(), ..cfg("Team") }).unwrap();
        c.execute(
            "INSERT INTO connections(id, name, config_json) VALUES('team', 'Team', ?1)",
            [json],
        )
        .unwrap();
    }

    fn entry(connection_id: &str, sql: &str) -> crate::history::NewHistoryEntry {
        crate::history::NewHistoryEntry {
            connection_id: connection_id.into(),
            sql: sql.into(),
            executed_at: 1,
            elapsed_ms: None,
            rows: None,
            error: None,
        }
    }

    fn bytes(path: &Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    fn files_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// Every kind of change the app makes to its store, each refused with the plain message,
    /// and the reads the app needs at start that still answer.
    fn assert_reads_and_refuses(store: &ConnectionStore, listed: &[&str]) {
        let names: Vec<String> = store.list().unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, listed);
        // Tables of a pending migration are there, empty (`is_rebuilt` reads migration 5's).
        assert!(!store.is_rebuilt("team").unwrap());
        assert!(crate::history::list(store, "team", None, 10).unwrap().is_empty());
        assert!(crate::session_state::load_session(store).unwrap().is_none());
        assert!(crate::boards::list(store, "team").unwrap().is_empty());
        let sec = MemorySecretStore::new();
        let refused = [
            ("save", save_connection(store, &sec, cfg("New"), Some("tablemax".into()), None).map(|_| ())),
            ("upsert", store.upsert(&ConnectionConfig { id: "x".into(), ..cfg("X") })),
            ("delete", store.delete("team")),
            ("session", crate::session_state::save_session(store, "{}")),
            ("history", crate::history::record(store, entry("team", "select 1"))),
            ("history clear", crate::history::clear(store, "team")),
            // A table of a pending migration (a TEMP table here) refuses too.
            ("repair flag", store.remember_repair("team", true, false)),
        ];
        for (what, r) in refused {
            let e = r.expect_err(what);
            assert_eq!(e.kind, ErrorKind::Io, "{what}");
            assert_eq!(e.message, NOT_SAVED_READ_ONLY, "{what}");
        }
        // Nothing reached the keyring for the refused save.
        assert!(sec.is_empty());
    }

    /// Whether permission bits stop this process (not when it runs as root).
    #[cfg(unix)]
    fn permission_bits_apply(dir: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        let probe = dir.join("probe");
        std::fs::create_dir(&probe).unwrap();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o555)).unwrap();
        let refused = std::fs::write(probe.join("f"), b"x").is_err();
        std::fs::set_permissions(&probe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_dir_all(&probe).unwrap();
        if !refused {
            eprintln!("permission bits do not stop this user (root?): test not run");
        }
        refused
    }

    #[cfg(unix)]
    fn chmod(p: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_with_a_pending_migration_starts_read_only() {
        let tmp = tempfile::tempdir().unwrap();
        if !permission_bits_apply(tmp.path()) {
            return;
        }
        let dir = tmp.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("app.db");
        store_at(&path, 4);
        let before = bytes(&path);
        let entries = files_in(&dir);
        chmod(&dir, 0o555);
        // On main: `open` failed here ("attempt to write a readonly database"), and the app
        // with it.
        assert!(ConnectionStore::open(&path).is_err());
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::ReadOnly));
        assert_reads_and_refuses(&store, &["Team"]);
        drop(store);
        chmod(&dir, 0o755);
        assert_eq!(bytes(&path), before, "the store file is unchanged");
        assert_eq!(files_in(&dir), entries, "no journal or other file left");
        // Writable again: the next start migrates, all at once.
        drop(ConnectionStore::open(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        assert_eq!(c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), SCHEMA_VERSION);
    }

    /// Nothing pending: the start's write check finds the folder read-only (on main the store
    /// opened, and every change then failed with "unable to open database file").
    #[cfg(unix)]
    #[test]
    fn a_read_only_folder_is_found_at_start_even_when_nothing_is_pending() {
        let tmp = tempfile::tempdir().unwrap();
        if !permission_bits_apply(tmp.path()) {
            return;
        }
        let dir = tmp.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("app.db");
        store_at(&path, MIGRATIONS.len());
        let before = bytes(&path);
        chmod(&dir, 0o555);
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::ReadOnly));
        assert_reads_and_refuses(&store, &["Team"]);
        drop(store);
        chmod(&dir, 0o755);
        assert_eq!(bytes(&path), before);
    }

    /// A store file the user made read-only stays so (it used to be made 0600 and written).
    #[cfg(unix)]
    #[test]
    fn a_read_only_store_file_is_not_made_writable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        if !permission_bits_apply(tmp.path()) {
            return;
        }
        let path = tmp.path().join("app.db");
        store_at(&path, 4);
        let before = bytes(&path);
        chmod(&path, 0o444);
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::ReadOnly));
        assert_reads_and_refuses(&store, &["Team"]);
        drop(store);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o400, "tightened, never loosened");
        assert_eq!(bytes(&path), before);
    }

    /// Windows has no read-only directory (ACLs, not tested here), but a read-only FILE
    /// exists there: the store opens read-only and refuses changes, and the file is untouched.
    /// Not tested on Windows: a folder or file the ACLs deny; that stays on the "needs a real
    /// machine" list of #593.
    #[cfg(windows)]
    #[test]
    fn a_read_only_store_file_starts_read_only_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, 4);
        let before = bytes(&path);
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&path, perms).unwrap();
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::ReadOnly));
        assert_reads_and_refuses(&store, &["Team"]);
        drop(store);
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        assert_eq!(bytes(&path), before);
    }

    /// A full disk while a migration is due: nothing of it is kept (one transaction for all
    /// pending migrations), the store opens read-only, the file is unchanged.
    #[test]
    fn a_full_disk_starts_read_only_and_migrates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, 3);
        let pages: i64 = Connection::open(&path)
            .unwrap()
            .query_row("PRAGMA page_count", [], |r| r.get(0))
            .unwrap();
        let before = bytes(&path);
        // Room for a few pages only: not for every pending migration.
        let store = ConnectionStore::open_or_degraded_inner(&path, Some(pages + 3), Waits::DEFAULT).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::DiskFull));
        assert_reads_and_refuses(&store, &["Team"]);
        drop(store);
        assert_eq!(bytes(&path), before, "no migration kept, nothing written");
    }

    /// The same page limit on a store that opened fine: a change refused at run time says
    /// the disk is full.
    #[test]
    fn a_disk_that_fills_later_refuses_changes_plainly() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        let sec = MemorySecretStore::new();
        save_connection(&store, &sec, cfg("Team"), None, None).unwrap();
        store
            .with_conn(|c| {
                let n: i64 = c.query_row("PRAGMA page_count", [], |r| r.get(0)).map_err(super::super::io_err)?;
                c.pragma_update(None, "max_page_count", n).map_err(super::super::io_err)
            })
            .unwrap();
        let big = "x".repeat(64 * 1024);
        let e = crate::history::record(&store, entry("c", &big)).unwrap_err();
        assert_eq!(e.message, NOT_SAVED_DISK_FULL);
    }

    /// A store that cannot be read (not a database; no read permission): the app starts with
    /// no connection shown, refuses every change, and never writes over the file.
    #[test]
    fn an_unreadable_store_is_left_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        let garbage: Vec<u8> = (0..8192u32).map(|i| (i * 7 % 251) as u8).collect();
        std::fs::write(&path, &garbage).unwrap();
        // On main: `open` failed ("file is not a database"), and the app with it.
        assert!(ConnectionStore::open(&path).is_err());
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::Unreadable));
        assert!(store.list().unwrap().is_empty());
        assert_eq!(store.upsert(&ConnectionConfig { id: "x".into(), ..cfg("X") }).unwrap_err().message, NOT_SAVED_READ_ONLY);
        assert_eq!(
            save_connection(&store, &MemorySecretStore::new(), cfg("New"), None, None).unwrap_err().message,
            NOT_SAVED_READ_ONLY
        );
        drop(store);
        assert_eq!(bytes(&path), garbage);
        assert_eq!(files_in(tmp.path()), ["app.db"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_store_without_read_permission_is_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        if !permission_bits_apply(tmp.path()) {
            return;
        }
        let path = tmp.path().join("app.db");
        store_at(&path, MIGRATIONS.len());
        chmod(&path, 0o000);
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::Unreadable));
        assert!(store.list().unwrap().is_empty());
        drop(store);
        chmod(&path, 0o600);
        assert_eq!(Connection::open(&path).unwrap().query_row("SELECT COUNT(*) FROM connections", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    /// A data folder that cannot even be created (its parent is read-only): an empty store,
    /// nothing created.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_created_starts_empty() {
        let tmp = tempfile::tempdir().unwrap();
        if !permission_bits_apply(tmp.path()) {
            return;
        }
        let parent = tmp.path().join("share");
        std::fs::create_dir(&parent).unwrap();
        chmod(&parent, 0o555);
        let path = parent.join("app").join("app.db");
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::ReadOnly));
        assert_reads_and_refuses(&store, &[]);
        chmod(&parent, 0o755);
        assert!(files_in(&parent).is_empty());
    }

    /// A connection's secrets are not touched when its row cannot be written: deleting one
    /// would otherwise lose its password and keep the connection.
    #[test]
    fn a_refused_delete_keeps_the_secrets() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        std::fs::write(&path, b"not a database at all, and long enough to be read as one").unwrap();
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        let sec = MemorySecretStore::new();
        let key = SecretKey::new("team", SecretKind::DbPassword);
        sec.set(&key, "tablemax").unwrap();
        assert_eq!(delete_connection(&store, &sec, "team").unwrap_err().message, NOT_SAVED_READ_ONLY);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("tablemax"));
    }

    /// The notice is a state, not an event: asked twice (a StrictMode double effect, a reload,
    /// a second window) it is the same both times.
    #[test]
    fn the_notice_can_be_asked_any_number_of_times() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = ConnectionStore::open_or_degraded(&tmp.path().join("ok.db")).unwrap();
        assert_eq!(ok.problem(), None);
        assert_eq!(ok.notice(), None);
        let path = tmp.path().join("bad").join("app.db");
        std::fs::create_dir(tmp.path().join("bad")).unwrap();
        std::fs::write(&path, b"not a database at all, and long enough to be read as one").unwrap();
        let bad = ConnectionStore::open_or_degraded(&path).unwrap();
        let notice = bad.notice().unwrap();
        assert_eq!(notice.problem, StoreProblem::Unreadable);
        assert_eq!(notice.folder, tmp.path().join("bad").display().to_string());
        assert_eq!(bad.notice(), Some(notice.clone()), "asked again: still there");
        assert_eq!(bad.notice(), Some(notice));
    }

    /// Another connection holding the file (`BEGIN EXCLUSIVE`): reading it fails with BUSY.
    /// That is "in use", not "unreadable" (it said so, with an empty list, for the whole
    /// session). One bounded wait, not two busy timeouts (about 10 s before). The file is
    /// never written.
    #[test]
    fn a_store_held_by_another_connection_is_locked_not_unreadable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, MIGRATIONS.len());
        let before = bytes(&path);
        let entries = files_in(tmp.path());
        let other = Connection::open(&path).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        // Short waits, the same shape as the real ones (a full write wait, then a short read):
        // one bounded wait takes about `write` + `locked_read`; two full waits take 2 x `write`.
        let waits = Waits {
            write: Duration::from_millis(500),
            read: Duration::from_millis(500),
            locked_read: Duration::from_millis(20),
        };
        let mut trace = StartTrace::default();
        let started = Instant::now();
        let store = ConnectionStore::open_or_degraded_traced(&path, None, waits, &mut trace).unwrap();
        let waited = started.elapsed();
        let report = format!("{waited:?} in all; {trace}");
        assert_eq!(store.problem(), Some(StoreProblem::Locked), "{report}");
        assert!(waited >= waits.write, "the write did wait for the lock: {report}");
        assert!(waited < waits.write * 2, "one bounded wait, not two: {report}");
        assert_eq!(store.upsert(&ConnectionConfig { id: "x".into(), ..cfg("X") }).unwrap_err().message, NOT_SAVED_READ_ONLY);
        drop(store);
        other.execute_batch("ROLLBACK").unwrap();
        drop(other);
        assert_eq!(bytes(&path), before, "the store file is unchanged");
        assert_eq!(files_in(tmp.path()), entries);
    }

    /// TEMPORARY CI probe (#593), removed before review: what a lock wait costs on this
    /// system. Always fails, so that CI prints the report on every OS.
    #[test]
    fn zz_probe_lock_waits_on_this_system() {
        use std::fmt::Write as _;
        use std::sync::Mutex;
        let ms = Duration::from_millis;
        let code = |e: Option<rusqlite::Error>| match e {
            None => "ok".to_string(),
            Some(rusqlite::Error::SqliteFailure(f, _)) => format!("{:?}/{}", f.code, f.extended_code),
            Some(e) => format!("other: {e}"),
        };
        let mut r = String::from("\n=== #593 PROBE ===\n");
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, MIGRATIONS.len());
        let other = Connection::open(&path).unwrap();
        let jm: String = other.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        writeln!(r, "os={} sqlite={} journal_mode={jm}", std::env::consts::OS, rusqlite::version()).unwrap();
        for d in [1u64, 10, 100] {
            let t = Instant::now();
            for _ in 0..10 {
                std::thread::sleep(ms(d));
            }
            writeln!(r, "T sleep({d} ms) x10 = {:?}", t.elapsed()).unwrap();
        }
        // A: SQLite's own busy_timeout, the old start (write then read), several budgets.
        for (w, rd) in [(500u64, 20u64), (500, 500), (100, 0), (0, 0)] {
            let c = Connection::open(&path).unwrap();
            c.busy_timeout(ms(w)).unwrap();
            let t = Instant::now();
            let e = c.execute_batch("BEGIN IMMEDIATE").err();
            let tw = t.elapsed();
            let c = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            c.busy_timeout(ms(rd)).unwrap();
            let t2 = Instant::now();
            let e2 = c.query_row("SELECT COUNT(*) FROM connections", [], |r| r.get::<_, i64>(0)).err();
            writeln!(
                r,
                "A builtin busy_timeout write {w} ms: {:?} {}; read {rd} ms: {:?} {}",
                tw,
                code(e),
                t2.elapsed(),
                code(e2)
            )
            .unwrap();
        }
        // B: a handler doing what SQLite's default does (same steps, same NOMINAL budget),
        // stamping each call: sleep overshoot vs. time spent between calls (the lock tries).
        for w in [500i64, 100] {
            type Stamps = Vec<(i32, Instant, Instant, i64)>;
            let stamps: Arc<Mutex<Stamps>> = Arc::default();
            let s2 = Arc::clone(&stamps);
            let mut c = Connection::open(&path).unwrap();
            c.busy_handler(Some(move |count: i32| {
                let entry = Instant::now();
                let n = usize::try_from(count).unwrap_or(0);
                let (delay, prior) = if n < 12 {
                    (LOCK_RETRY_STEPS_MS[n] as i64, LOCK_RETRY_STEPS_MS[..n].iter().sum::<u64>() as i64)
                } else {
                    (100, 228 + 100 * (n as i64 - 11))
                };
                let delay = if prior + delay > w { w - prior } else { delay };
                if delay <= 0 {
                    s2.lock().unwrap().push((count, entry, Instant::now(), 0));
                    return false;
                }
                std::thread::sleep(ms(delay as u64));
                s2.lock().unwrap().push((count, entry, Instant::now(), delay));
                true
            }))
            .unwrap();
            let t = Instant::now();
            let e = c.execute_batch("BEGIN IMMEDIATE").err();
            let total = t.elapsed();
            let st = stamps.lock().unwrap();
            let nominal: i64 = st.iter().map(|s| s.3).sum();
            let slept: Duration = st.iter().map(|s| s.2 - s.1).sum();
            let mut gaps = Duration::ZERO;
            let mut max_gap = Duration::ZERO;
            for p in st.windows(2) {
                let g = p[1].1 - p[0].2;
                gaps += g;
                max_gap = max_gap.max(g);
            }
            let first = st.first().map(|s| s.1 - t);
            writeln!(
                r,
                "B default-like handler {w} ms: total {total:?} {}; calls {} counts {:?}; nominal {nominal} ms; slept {slept:?}; between calls {gaps:?} (max {max_gap:?}); before first call {first:?}",
                code(e),
                st.len(),
                st.iter().map(|s| s.0).collect::<Vec<_>>()
            )
            .unwrap();
        }
        // C: the read-only path without any wait: is the reader blocked at all?
        let mut c = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        c.busy_handler(None::<fn(i32) -> bool>).unwrap();
        let t = Instant::now();
        let e = c.query_row("SELECT COUNT(*) FROM connections", [], |r| r.get::<_, i64>(0)).err();
        writeln!(r, "C read, no busy handler: {:?} {}", t.elapsed(), code(e)).unwrap();
        // D: the new start (wall-clock waits), short and production-like waits.
        for (w, lr) in [(500u64, 20u64), (2000, 250)] {
            let waits = Waits { write: ms(w), read: ms(w), locked_read: ms(lr) };
            let mut trace = StartTrace::default();
            let t = Instant::now();
            let store = ConnectionStore::open_or_degraded_traced(&path, None, waits, &mut trace).unwrap();
            writeln!(r, "D new start {w}/{lr} ms: {:?} {:?}; {trace}", t.elapsed(), store.problem()).unwrap();
        }
        // E: SQLite's own busy_timeout through the OLD start shape, step by step.
        {
            let mut trace = StartTrace::default();
            let t = Instant::now();
            let c = trace.step("open", None, || Connection::open(&path)).unwrap();
            c.busy_timeout(ms(500)).unwrap();
            let _ = trace.step("secure delete", None, || c.execute_batch("PRAGMA secure_delete = ON;"));
            let _ = trace.step("write check", None, || c.execute_batch("BEGIN IMMEDIATE"));
            let c = trace
                .step("open read-only", None, || {
                    Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                })
                .unwrap();
            c.busy_timeout(ms(20)).unwrap();
            let _ = trace.step("temp store", None, || c.execute_batch("PRAGMA temp_store = MEMORY;"));
            let _ = trace.step("missing tables", None, || add_missing_tables(&c));
            writeln!(r, "E old start 500/20 ms: {:?}; {trace}", t.elapsed()).unwrap();
        }
        other.execute_batch("ROLLBACK").unwrap();
        panic!("{r}=== END PROBE ===");
    }

    /// A failed read is `Locked` only when SQLite says the file is busy or locked; every
    /// other failure is `Unreadable` (never a cause nobody measured).
    #[test]
    fn a_failed_read_is_classified_by_sqlite() {
        let fail = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        assert_eq!(read_failure(&fail(rusqlite::ffi::SQLITE_BUSY)), StoreProblem::Locked);
        assert_eq!(read_failure(&fail(rusqlite::ffi::SQLITE_LOCKED)), StoreProblem::Locked);
        assert_eq!(read_failure(&fail(rusqlite::ffi::SQLITE_NOTADB)), StoreProblem::Unreadable);
        assert_eq!(read_failure(&fail(rusqlite::ffi::SQLITE_CORRUPT)), StoreProblem::Unreadable);
        // Even a code that means "read-only" on a write is not "unreadable-because-read-only".
        assert_eq!(read_failure(&fail(rusqlite::ffi::SQLITE_CANTOPEN)), StoreProblem::Unreadable);
        assert_eq!(read_failure(&rusqlite::Error::InvalidQuery), StoreProblem::Unreadable);
    }

    /// The rule of `add_missing_tables`: it adds whole tables to the in-memory copy, nothing
    /// else. A migration that adds a COLUMN (or anything but a new table) to a table an older
    /// file already has would make degraded reads fail with "no such column".
    #[test]
    fn every_older_store_read_only_has_the_columns_of_the_latest_schema() {
        let latest = Connection::open_in_memory().unwrap();
        for sql in MIGRATIONS {
            latest.execute_batch(sql).unwrap();
        }
        // Every table of `schema` ("main" or "temp") with its columns, as text.
        let shape = |c: &Connection, schema: &str| -> Vec<(String, Vec<String>)> {
            let list = format!(
                "SELECT name FROM {schema}.sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name"
            );
            let tables: Vec<String> = c
                .prepare(&list)
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            tables
                .into_iter()
                .map(|t| {
                    let cols = c
                        .prepare("SELECT name || ' ' || type || ' ' || \"notnull\" || ' ' || ifnull(dflt_value, '') || ' ' || pk FROM pragma_table_info(?1) ORDER BY cid")
                        .unwrap()
                        .query_map([&t], |r| r.get(0))
                        .unwrap()
                        .collect::<Result<_, _>>()
                        .unwrap();
                    (t, cols)
                })
                .collect()
        };
        let want = shape(&latest, "main");
        for k in 1..=MIGRATIONS.len() {
            let tmp = tempfile::tempdir().unwrap();
            let path = tmp.path().join("app.db");
            store_at(&path, k);
            let conn = open_read_only(&path, READ_WAIT, &mut StartTrace::default()).unwrap();
            let mut got = shape(&conn, "main");
            got.extend(shape(&conn, "temp"));
            got.sort();
            assert_eq!(
                got, want,
                "a store at schema version {k}, opened read-only, differs from the latest schema. \
                 `add_missing_tables` only adds whole NEW tables (as TEMP tables): a migration must \
                 only create tables and indexes. If one adds a column, make `add_missing_tables` \
                 handle it, or the degraded start fails with \"no such column\"."
            );
        }
    }

    #[test]
    fn notice_serde_shape() {
        let n = DataFolderNotice { problem: StoreProblem::DiskFull, folder: "/home/demo/.local/share/app".into() };
        assert_eq!(
            serde_json::to_string(&n).unwrap(),
            r#"{"problem":"diskFull","folder":"/home/demo/.local/share/app"}"#
        );
        for (p, s) in [
            (StoreProblem::ReadOnly, "\"readOnly\""),
            (StoreProblem::Locked, "\"locked\""),
            (StoreProblem::Unreadable, "\"unreadable\""),
        ] {
            assert_eq!(serde_json::to_string(&p).unwrap(), s);
        }
    }

    /// A newer build's file stays untouched, the write check included (it is rolled back).
    #[test]
    fn a_newer_version_is_not_written_by_the_check() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, MIGRATIONS.len());
        Connection::open(&path).unwrap().pragma_update(None, "user_version", SCHEMA_VERSION + 5).unwrap();
        let before = bytes(&path);
        let store = ConnectionStore::open(&path).unwrap();
        assert_eq!(store.problem(), None);
        drop(store);
        assert_eq!(bytes(&path), before);
    }

    /// The OS's own errors (Linux numbers): EACCES, EROFS, ENOSPC, EDQUOT.
    #[cfg(target_os = "linux")]
    #[test]
    fn io_causes_from_the_os() {
        let e = |n| std::io::Error::from_raw_os_error(n);
        assert_eq!(io_cause(&e(13)), Some(StoreProblem::ReadOnly));
        assert_eq!(io_cause(&e(30)), Some(StoreProblem::ReadOnly));
        assert_eq!(io_cause(&e(28)), Some(StoreProblem::DiskFull));
        assert_eq!(io_cause(&e(122)), Some(StoreProblem::DiskFull));
        assert_eq!(io_cause(&e(2)), None);
        // A real ENOSPC from the kernel: /dev/full.
        use std::io::Write;
        let full = std::fs::OpenOptions::new().write(true).open("/dev/full").and_then(|mut f| f.write_all(b"x").and(f.flush()));
        assert_eq!(io_cause(&full.unwrap_err()), Some(StoreProblem::DiskFull));
    }

    /// Reads that are not refusals keep their text; only READONLY / FULL become the plain one.
    #[test]
    fn other_store_errors_keep_their_text() {
        let conn = Connection::open_in_memory().unwrap();
        let e = conn.execute("SELECT * FROM nowhere", []).unwrap_err();
        assert!(store_error("boards", e).message.starts_with("boards: no such table"));
        assert_eq!(store_error("boards", "x").message, "boards: x");
    }
}
