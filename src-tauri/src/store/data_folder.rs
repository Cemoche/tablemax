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
    /// `app.db` has a valid header but damaged pages (`PRAGMA quick_check`, #752): nothing
    /// of it is read or shown, nothing is written over it, and TableMax keeps no backup.
    Damaged,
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

/// How long the start spends at most on `PRAGMA quick_check` (#752).
pub const CHECK_BUDGET: Duration = Duration::from_secs(3);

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
    /// The integrity check of the file ([`find_damage`]): past it, the check proves nothing.
    pub check: Duration,
}

impl Waits {
    pub const DEFAULT: Self = Self { write: READ_WAIT, read: READ_WAIT, locked_read: LOCKED_READ_WAIT, check: CHECK_BUDGET };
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
/// itself (`winLock` retries the PENDING byte with `Sleep(1)`, about 31 ms per try in all),
/// and a macOS CI runner oversleeps every short pause (1 ms took 10, 100 ms took 176). A
/// 500 ms timeout measured 0.87 s on Windows and 1.4 s on macOS, and the start's 5 s + 250 ms
/// took 10.5 s on macOS (#593). Here the deadline is read from the clock: the wait ends at
/// `wait` whatever the system, plus at most one pause and one try.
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

/// Whether `app.db`, whose header is valid, has damaged pages (#752): `PRAGMA quick_check(1)`
/// on its own read-only connection, BEFORE the store is opened for writing (a migration or
/// the write check must never touch a damaged file).
///
/// `quick_check` walks every b-tree page once and checks each page's structure, without the
/// index-against-table comparison that makes `integrity_check` several times slower; `(1)`
/// stops at the first problem (a healthy file is read whole either way: there is no page
/// limit). The cost is therefore one sequential read of the file, bounded by time instead:
/// past `budget` the check is interrupted and proves nothing (not damaged: the start goes on
/// as before). No lock wait either: a file held by another program is left to the normal
/// path, which reports it as locked. Only SQLite saying the pages are malformed, or a
/// `quick_check` answer other than `ok`, is damage; every other failure (not a database, no
/// permission, a journal to roll back) is left to the normal path too.
pub fn find_damage(path: &Path, budget: Duration, trace: &mut StartTrace) -> bool {
    let r = trace.step("quick check", None, || {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        let handle = conn.get_interrupt_handle();
        let (done, waiting) = std::sync::mpsc::channel::<()>();
        let timer = std::thread::spawn(move || {
            // Disconnected: the check finished first.
            if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = waiting.recv_timeout(budget) {
                handle.interrupt();
            }
        });
        let answer = conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0));
        drop(done);
        let _ = timer.join();
        answer.map(|first| first != "ok")
    });
    match r {
        Ok(damaged) => damaged,
        Err(e) => e.sqlite_error_code() == Some(ErrorCode::DatabaseCorrupt),
    }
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
        // Migration 7's marks (#895): none, and a connect reads the keyring as before.
        assert!(!crate::store::typed_left_marked(store, "team", SecretKind::DbPassword).unwrap());
        let held = MemorySecretStore::new();
        let key = SecretKey::new("team", SecretKind::DbPassword);
        held.set(&key, "Tablemax-test-1").unwrap();
        assert_eq!(crate::store::read_keyring_secret(store, &held, &key).unwrap().as_deref(), Some("Tablemax-test-1"));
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

    /// A store with many pages: connections, then history rows, until `app.db` is big enough
    /// to damage a page in its middle.
    fn big_store(path: &Path) -> u32 {
        store_at(path, MIGRATIONS.len());
        let c = Connection::open(path).unwrap();
        let text = "select * from t where x = 1; ".repeat(40);
        let tx = c.unchecked_transaction().unwrap();
        for i in 0..400 {
            tx.execute(
                "INSERT INTO query_history(connection_id, sql, executed_at) VALUES('team', ?1, ?2)",
                rusqlite::params![format!("{text}{i}"), i],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        c.query_row("PRAGMA page_count", [], |r| r.get(0)).unwrap()
    }

    /// Valid header, damaged page in the middle: on main the store opened writable with an
    /// empty list ("database disk image is malformed" at the first read) and a later save
    /// could write into the file. Now: opened degraded as damaged, empty list (the rows of a
    /// damaged file are not shown: a partial list would look complete and what is shown could
    /// be wrong), every change refused, the file's bytes unchanged.
    #[test]
    fn a_damaged_store_is_found_at_start_and_left_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        let pages = big_store(&path);
        assert!(pages > 20, "{pages} pages");
        let mut data = bytes(&path);
        let page_size = 4096;
        let page = (pages / 2) as usize;
        let at = (page - 1) * page_size;
        for (i, b) in data[at..at + page_size].iter_mut().enumerate() {
            *b = (i * 13 % 251) as u8;
        }
        std::fs::write(&path, &data).unwrap();
        let before = bytes(&path);
        let entries = files_in(tmp.path());

        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert_eq!(store.problem(), Some(StoreProblem::Damaged));
        assert!(store.list().unwrap().is_empty());
        assert_eq!(store.upsert(&ConnectionConfig { id: "x".into(), ..cfg("X") }).unwrap_err().message, NOT_SAVED_READ_ONLY);
        assert_eq!(
            save_connection(&store, &MemorySecretStore::new(), cfg("New"), None, None).unwrap_err().message,
            NOT_SAVED_READ_ONLY
        );
        assert_eq!(crate::history::record(&store, entry("team", "select 1")).unwrap_err().message, NOT_SAVED_READ_ONLY);
        assert_eq!(store.notice().unwrap().problem, StoreProblem::Damaged);
        drop(store);
        assert_eq!(bytes(&path), before, "the damaged file is byte for byte as found");
        assert_eq!(files_in(tmp.path()), entries, "no journal or other file left");
    }

    /// A healthy store pays one `quick_check` step, and opens writable with its rows.
    #[test]
    fn a_healthy_store_is_checked_once_and_opens_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        big_store(&path);
        let mut trace = StartTrace::default();
        let store = ConnectionStore::open_or_degraded_traced(&path, None, Waits::DEFAULT, &mut trace).unwrap();
        assert_eq!(store.problem(), None);
        assert_eq!(store.list().unwrap().len(), 1);
        let checks = trace.steps().iter().filter(|s| s.what == "quick check").count();
        assert_eq!(checks, 1, "{trace}");
    }

    /// Cost of the check on a store of 500 connections and a large history (printed, run with
    /// `--nocapture`; only the result is asserted, the machine is shared).
    #[test]
    fn the_check_of_a_large_healthy_store_is_cheap() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        store_at(&path, MIGRATIONS.len());
        let c = Connection::open(&path).unwrap();
        let tx = c.unchecked_transaction().unwrap();
        let json = serde_json::to_string(&cfg("C")).unwrap();
        for i in 0..500 {
            tx.execute("INSERT INTO connections(id, name, config_json) VALUES(?1, ?1, ?2)", rusqlite::params![format!("c{i}"), json]).unwrap();
        }
        let text = "select * from t where x = 1; ".repeat(20);
        for i in 0..10_000 {
            tx.execute(
                "INSERT INTO query_history(connection_id, sql, executed_at) VALUES(?1, ?2, ?3)",
                rusqlite::params![format!("c{}", i % 500), format!("{text}{i}"), i],
            )
            .unwrap();
        }
        tx.commit().unwrap();
        drop(c);
        let size = std::fs::metadata(&path).unwrap().len();
        let mut trace = StartTrace::default();
        let started = Instant::now();
        let store = ConnectionStore::open_or_degraded_traced(&path, None, Waits::DEFAULT, &mut trace).unwrap();
        eprintln!("MEASURE {} MiB: whole start {:?}; {trace}", size >> 20, started.elapsed());
        assert_eq!(store.problem(), None);
        assert_eq!(store.list().unwrap().len(), 501);
    }

    /// A check that runs out of its time budget proves nothing: the store opens as before.
    #[test]
    fn a_check_out_of_time_does_not_block_the_start() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("app.db");
        big_store(&path);
        let waits = Waits { check: Duration::ZERO, ..Waits::DEFAULT };
        let store = ConnectionStore::open_or_degraded_traced(&path, None, waits, &mut StartTrace::default()).unwrap();
        assert_eq!(store.problem(), None);
        assert_eq!(store.list().unwrap().len(), 1);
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
            ..Waits::DEFAULT
        };
        let mut trace = StartTrace::default();
        let started = Instant::now();
        let store = ConnectionStore::open_or_degraded_traced(&path, None, waits, &mut trace).unwrap();
        let waited = started.elapsed();
        let report = format!("{waited:?} in all; {trace}");
        assert_eq!(store.problem(), Some(StoreProblem::Locked), "{report}");
        // What the code did, from its trace: the write check met the lock and waited its
        // `write`, the read met it once more and waited only `locked_read`, no other step
        // waited (no second connection, no pragma that locks).
        let waited_for_lock: Vec<&str> =
            trace.steps().iter().filter(|s| s.lock_tries > 0).map(|s| s.what).collect();
        assert_eq!(waited_for_lock, ["write check", "missing tables"], "{report}");
        let took = |what: &str| trace.steps().iter().find(|s| s.what == what).unwrap().took;
        assert!(took("write check") >= waits.write, "the write did wait for the lock: {report}");
        // Bounded by the clock, not by SQLite's sum of the pauses it asked for: one wait, plus
        // at most one pause and one try. (With `busy_timeout`, 500 ms lasted 1.4 s on a macOS
        // runner that oversleeps every pause and 0.9 s on Windows, whose every try of a held
        // file sleeps two timer ticks: #593.)
        let slack = Duration::from_millis(300);
        assert!(took("write check") < waits.write + slack, "one bounded write wait: {report}");
        assert!(took("missing tables") < waits.locked_read + slack, "one short read wait: {report}");
        assert_eq!(store.upsert(&ConnectionConfig { id: "x".into(), ..cfg("X") }).unwrap_err().message, NOT_SAVED_READ_ONLY);
        drop(store);
        other.execute_batch("ROLLBACK").unwrap();
        drop(other);
        assert_eq!(bytes(&path), before, "the store file is unchanged");
        assert_eq!(files_in(tmp.path()), entries);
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
            (StoreProblem::Damaged, "\"damaged\""),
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
