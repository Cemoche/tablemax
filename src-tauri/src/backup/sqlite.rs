//! The SQLite backup (Task 9): a copy of the workspace's file made by `VACUUM INTO`.
//!
//! `VACUUM INTO` writes a new database, the same logical content fully vacuumed, as one
//! consistent snapshot of the source (a writer on another connection meanwhile is not seen
//! half-way), and needs its output to be missing or an empty file. It opens that output
//! BY NAME, as any SQLite file. Given the part file next to the target, a name in a folder
//! the user picked (maybe shared), a process able to replace that name between the part's
//! reservation and SQLite's open would make SQLite follow a link it put there: the rule of
//! the dump tools (#978) is that nothing opens the part by name. So the copy goes in two
//! steps:
//!
//! 1. `VACUUM INTO` a scratch file (`backup-<16 hex>.sqlite-tmp`) that this module creates
//!    first, empty and owner-only, in the job's private folder (`BackupState::scratch_dir`:
//!    0700, of this process, on disk, swept at start and removed at exit) and holds open;
//! 2. once SQLite closed it, a check that the name still is the held file (same device and
//!    inode; Windows: volume and index), then a copy from that held handle into the part
//!    file's held handle; then the part's commit (`PartFile::commit`: sync, owner-only, name
//!    checked, moved by the rule of #978).
//!
//! The cost: the database is written twice (the scratch on the app's disk, then the part
//! next to the target), and the scratch needs that much free space.
//!
//! The source is opened `SQLITE_OPEN_READ_ONLY` (nothing sent on it can write it); a WAL
//! source that a read-only connection cannot open (no `-shm` it may use) is opened read-write
//! with `PRAGMA query_only` instead, which can checkpoint its `-wal` at close when it is the
//! last connection (the content is the same, the bytes of the main file can change). A path
//! starting with `file:` is never read as a URI (the bundled SQLite has `SQLITE_USE_URI`).
//!
//! Cancel: the job's canceller is the source connection's `sqlite3_interrupt` (re-sent by
//! `Transfers` until the job ends: an interrupt before the statement started does nothing);
//! the copy into the part checks the job's flag between chunks. A writer of another program
//! that holds a rollback-journal source locked is waited for up to [`BUSY_TIMEOUT`] (a cancel
//! then waits as long), then the copy fails with [`LOCKED`].
//!
//! Progress: `total_bytes` = `page_count` × `page_size` of the source (an estimate made before
//! the snapshot: `bytes` is capped at it), step [`STEP_COPYING`] with the scratch file's size,
//! then [`STEP_WRITING`] with the bytes copied and the scratch's size as the total.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use async_trait::async_trait;
use rusqlite::{Connection, InterruptHandle, OpenFlags};

use super::job::{cancelled, progress, ticker};
use crate::driver::Canceller;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::private_fs;
use crate::transfer::EventSink;
use crate::transfer::file::{PartFile, same_file};
use crate::transfer::jobs::Job;

/// The step while SQLite writes the copy.
pub const STEP_COPYING: &str = "Copying";
/// The step while the copy is written next to the chosen file.
pub const STEP_WRITING: &str = "Writing";
/// Name of a scratch file: prefix, 16 hex digits, suffix.
pub const SCRATCH_PREFIX: &str = "backup-";
pub const SCRATCH_SUFFIX: &str = ".sqlite-tmp";
/// How long the copy waits for another program's write to end before it can read.
pub const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// The source stayed locked by a writer for [`BUSY_TIMEOUT`].
pub const LOCKED: &str = "could not copy the SQLite database: another program kept it locked, try again";
/// Bytes copied at once into the part file.
const COPY_CHUNK: usize = 1024 * 1024;

fn io_err(what: &str, e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Io, format!("{what}: {e}"))
}

fn sqlite_err(e: rusqlite::Error) -> AppError {
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.code == rusqlite::ErrorCode::OperationInterrupted
    {
        return cancelled();
    }
    if let rusqlite::Error::SqliteFailure(f, _) = &e
        && f.code == rusqlite::ErrorCode::DatabaseBusy
    {
        return AppError::new(ErrorKind::Query, LOCKED);
    }
    AppError::new(ErrorKind::Io, format!("could not copy the SQLite database: {e}"))
}

/// The path SQLite is given: one starting with `file:` gets a `./` (never a URI).
fn plain_path(path: &Path) -> PathBuf {
    if path.to_string_lossy().starts_with("file:") {
        Path::new(".").join(path)
    } else {
        path.to_path_buf()
    }
}

fn open_with(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // A writer on a rollback-journal database holds it for the length of its commit.
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Opening is lazy: read the schema so a file SQLite cannot read fails here.
    conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    Ok(conn)
}

/// Opens the source for the copy: read-only, or read-write with `query_only` when a
/// read-only connection cannot read it (see the module docs). Returns it and whether it is
/// read-only. Blocking.
pub fn open_source(source: &Path) -> AppResult<(Connection, bool)> {
    let path = plain_path(source);
    match open_with(&path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(conn) => Ok((conn, true)),
        Err(first) => {
            if !source.is_file() {
                return Err(AppError::new(
                    ErrorKind::NotFound,
                    format!("database file not found: {}", source.display()),
                ));
            }
            let conn = open_with(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)
                .and_then(|c| c.execute_batch("PRAGMA query_only = ON").map(|()| c))
                .map_err(|_| sqlite_err(first))?;
            Ok((conn, false))
        }
    }
}

/// `page_count` × `page_size` of the main database: the size of a copy, before vacuuming.
pub fn estimate_bytes(conn: &Connection) -> AppResult<u64> {
    let pages: i64 = conn
        .query_row("PRAGMA main.page_count", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    let size: i64 = conn
        .query_row("PRAGMA main.page_size", [], |r| r.get(0))
        .map_err(sqlite_err)?;
    Ok(u64::try_from(pages).unwrap_or(0).saturating_mul(u64::try_from(size).unwrap_or(0)))
}

/// `VACUUM INTO` the empty file at `into` (the path bound as a parameter). Blocking;
/// interrupted → `Cancelled`.
pub fn vacuum_into(conn: &Connection, into: &Path) -> AppResult<()> {
    let into = into
        .to_str()
        .ok_or_else(|| AppError::new(ErrorKind::Io, "the private folder's path is not valid UTF-8"))?;
    conn.execute("VACUUM INTO ?1", [into]).map(|_| ()).map_err(sqlite_err)
}

/// The scratch file: created empty, owner-only and exclusive in the private folder, held
/// open until it is dropped, then removed (closed first: Windows shares no delete).
pub struct Scratch {
    file: Option<File>,
    path: PathBuf,
}

impl Scratch {
    /// Blocking.
    pub fn create(dir: &Path) -> AppResult<Scratch> {
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let path = dir.join(format!("{SCRATCH_PREFIX}{}{SCRATCH_SUFFIX}", &tag[..16]));
        let file = private_fs::create_new_private_rw(&path)
            .map_err(|e| io_err("could not create the backup's private copy", e))?;
        Ok(Scratch { file: Some(file), path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file(&self) -> &File {
        self.file.as_ref().expect("held until dropped")
    }

    /// Its size, read on the held handle (0 when it cannot be read).
    pub fn size(&self) -> u64 {
        self.file().metadata().map_or(0, |m| m.len())
    }

    /// The name still is the held file (what SQLite wrote is what will be read).
    pub fn check(&self) -> AppResult<()> {
        same_file(&self.path, self.file()).map_err(|_| {
            AppError::new(ErrorKind::Io, "could not copy the SQLite database: its private copy was replaced meanwhile")
        })
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Copies all of `from` into `to` (both held handles, from the start), adding to `done`;
/// stops at a cancel. Blocking.
pub fn copy_held(from: &File, to: &File, job: &Job, done: &AtomicU64) -> AppResult<()> {
    let write_err = |e| io_err("could not write the file", e);
    let mut input = from;
    let mut output = to;
    input.seek(SeekFrom::Start(0)).map_err(write_err)?;
    output.seek(SeekFrom::Start(0)).map_err(write_err)?;
    output.set_len(0).map_err(write_err)?;
    let mut buf = vec![0u8; COPY_CHUNK];
    loop {
        if job.is_cancelled() {
            return Err(cancelled());
        }
        let n = input.read(&mut buf).map_err(write_err)?;
        if n == 0 {
            break;
        }
        output.write_all(&buf[..n]).map_err(write_err)?;
        done.fetch_add(n as u64, SeqCst);
    }
    output.flush().map_err(write_err)
}

/// The job's canceller: interrupts the source connection's statement.
struct Interrupt(Arc<InterruptHandle>);

#[async_trait]
impl Canceller for Interrupt {
    async fn cancel(&self) -> AppResult<()> {
        self.0.interrupt();
        Ok(())
    }
}

/// The SQLite job's work: the source copied into `part` through a scratch file of
/// `scratch_dir`, then `part` committed; returns the bytes of the file. Every path drops the
/// scratch file and an uncommitted part.
pub async fn copy(job: &Arc<Job>, source: PathBuf, scratch_dir: PathBuf, part: PartFile, sink: &EventSink) -> AppResult<u64> {
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let (conn, total, scratch) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let (conn, _read_only) = open_source(&source)?;
        let total = estimate_bytes(&conn)?;
        let scratch = Scratch::create(&scratch_dir)?;
        Ok((conn, total, scratch))
    })
    .await??;
    job.set_canceller(Arc::new(Interrupt(Arc::new(conn.get_interrupt_handle()))));
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let scratch = Arc::new(scratch);
    sink(progress(0, Some(total), STEP_COPYING));
    let work = {
        let scratch = Arc::clone(&scratch);
        tokio::task::spawn_blocking(move || {
            let done = vacuum_into(&conn, scratch.path());
            // Closed before the copy is read: SQLite has synced and released it.
            drop(conn);
            done
        })
    };
    tokio::pin!(work);
    let mut tick = ticker();
    loop {
        tokio::select! {
            done = &mut work => { done??; break; }
            _ = tick.tick() => sink(progress(scratch.size().min(total), Some(total), STEP_COPYING)),
        }
    }
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let size = scratch.size();
    let written = Arc::new(AtomicU64::new(0));
    sink(progress(0, Some(size), STEP_WRITING));
    let work = {
        let (job, written, scratch) = (Arc::clone(job), written.clone(), Arc::clone(&scratch));
        tokio::task::spawn_blocking(move || {
            scratch.check()?;
            copy_held(scratch.file(), part.file(), &job, &written)?;
            Ok::<_, AppError>(part)
        })
    };
    tokio::pin!(work);
    let part = loop {
        tokio::select! {
            done = &mut work => break done??,
            _ = tick.tick() => sink(progress(written.load(SeqCst).min(size), Some(size), STEP_WRITING)),
        }
    };
    drop(scratch);
    if job.is_cancelled() {
        return Err(cancelled());
    }
    part.commit().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::jobs::{JobKind, Transfers};

    fn seed(path: &Path) {
        let c = Connection::open(path).unwrap();
        c.execute_batch(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
             INSERT INTO t (v) SELECT 'row ' || i FROM n;",
        )
        .unwrap();
    }

    fn count(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM t", [], |r| r.get(0))
            .unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn private_dir(root: &Path) -> PathBuf {
        let dir = root.join("run");
        private_fs::create_private_dir_all(&dir).unwrap();
        dir
    }

    fn quiet() -> EventSink {
        Arc::new(|_| {})
    }

    /// The estimate is pages × page size; `VACUUM INTO` fills the held, empty, owner-only
    /// scratch file, which is gone once dropped.
    #[test]
    fn vacuum_into_fills_the_held_scratch_file() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("a.db");
        seed(&db);
        let (conn, read_only) = open_source(&db).unwrap();
        assert!(read_only);
        assert_eq!(estimate_bytes(&conn).unwrap(), std::fs::metadata(&db).unwrap().len());
        let dir = private_dir(tmp.path());
        let scratch = Scratch::create(&dir).unwrap();
        let name = scratch.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(SCRATCH_PREFIX) && name.ends_with(SCRATCH_SUFFIX), "{name}");
        assert_eq!(name.len(), SCRATCH_PREFIX.len() + 16 + SCRATCH_SUFFIX.len());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(scratch.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        vacuum_into(&conn, scratch.path()).unwrap();
        drop(conn);
        assert!(scratch.size() > 0);
        scratch.check().unwrap();
        assert_eq!(count(scratch.path()), 2000);
        drop(scratch);
        assert!(names(&dir).is_empty());
    }

    /// A WAL source with no other connection: still readable (read-only or the
    /// `query_only` fallback), never written through.
    #[test]
    fn wal_source_without_other_connection_opens() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("w.db");
        seed(&db);
        Connection::open(&db)
            .unwrap()
            .execute_batch("PRAGMA journal_mode = WAL;")
            .unwrap();
        let (conn, read_only) = open_source(&db).unwrap();
        if !read_only {
            let e = conn.execute("INSERT INTO t (v) VALUES ('x')", []).unwrap_err();
            assert!(e.to_string().contains("readonly") || e.to_string().contains("query_only"), "{e}");
        }
        let scratch = Scratch::create(&private_dir(tmp.path())).unwrap();
        vacuum_into(&conn, scratch.path()).unwrap();
        drop(conn);
        assert_eq!(count(scratch.path()), 2000);
        assert_eq!(count(&db), 2000);
    }

    /// A missing file is `NotFound`; a file that is no database is refused; a path that looks
    /// like a URI is a plain path.
    #[test]
    fn bad_sources_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let e = open_source(&tmp.path().join("missing.db")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let junk = tmp.path().join("junk.db");
        std::fs::write(&junk, vec![b'x'; 4096]).unwrap();
        assert!(open_source(&junk).is_err());
        assert_eq!(plain_path(Path::new("file:a.db?mode=memory")), Path::new("./file:a.db?mode=memory"));
    }

    /// The scratch file's name cannot stand for another file when it is read. Unix: a name
    /// replaced after SQLite wrote it is refused. Windows: while held (no delete sharing)
    /// the name cannot be replaced at all, and the copy into it still completes.
    #[test]
    fn replaced_scratch_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = private_dir(tmp.path());
        let scratch = Scratch::create(&dir).unwrap();
        let moved = std::fs::rename(scratch.path(), dir.join("moved"));
        if cfg!(windows) {
            assert!(moved.is_err(), "a held scratch file was renamed");
            let db = tmp.path().join("a.db");
            seed(&db);
            let (conn, _) = open_source(&db).unwrap();
            vacuum_into(&conn, scratch.path()).unwrap();
            drop(conn);
            scratch.check().unwrap();
            assert_eq!(count(scratch.path()), 2000);
        } else {
            moved.unwrap();
            std::fs::write(scratch.path(), "other").unwrap();
            assert_eq!(scratch.check().unwrap_err().kind, ErrorKind::Io);
        }
    }

    /// The part's name swapped for a link to another file before the copy: nothing is
    /// written through the link (the copy goes through the held handle), the commit refuses
    /// the swapped name, no target appears, and the scratch file is gone.
    #[cfg(unix)]
    #[tokio::test]
    async fn swapped_part_is_never_written_through() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("a.db");
        seed(&db);
        let out = tmp.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        let victim = tmp.path().join("victim");
        std::fs::write(&victim, "").unwrap();
        let target = out.join("copy.sqlite");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Backup).unwrap();
        let part = PartFile::reserve(&target, &job).unwrap();
        std::fs::rename(part.path(), out.join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(&victim, part.path()).unwrap();
        let dir = private_dir(tmp.path());
        let job = Arc::clone(&*job);
        let e = copy(&job, db, dir.clone(), part, &quiet()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io, "{}", e.message);
        assert!(e.message.contains("replaced"), "{}", e.message);
        assert_eq!(std::fs::read(&victim).unwrap(), b"");
        assert!(!target.exists());
        assert!(names(&dir).is_empty());
    }

    /// A job cancelled before the copy starts creates nothing.
    #[tokio::test]
    async fn cancelled_before_start_creates_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("a.db");
        seed(&db);
        let target = tmp.path().join("copy.sqlite");
        let t = Transfers::new();
        let guard = t.begin("w", JobKind::Backup).unwrap();
        let part = PartFile::reserve(&target, &guard).unwrap();
        let job = Arc::clone(&*guard);
        t.shutdown();
        let dir = private_dir(tmp.path());
        let e = copy(&job, db, dir.clone(), part, &quiet()).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(names(&dir).is_empty());
        assert_eq!(names(tmp.path()), vec!["a.db", "run"]);
    }
}
