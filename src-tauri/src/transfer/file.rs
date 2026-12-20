//! The file an export writes: a hidden part file next to the chosen one
//! (`.<name>.<8 hex>.tablemax-part`, owner-only on Unix), written by a blocking thread fed
//! through a bounded channel, synced and moved to the chosen name only once complete.
//! Abort, error or a sink dropped without commit remove the part file.
//!
//! Replacing: a file that existed under the chosen name when the sink was created was
//! confirmed by the save dialog, and the final rename replaces it. One that did not exist
//! then is never replaced: the part is hard-linked to the chosen name, which fails when
//! a file appeared there meanwhile (another export of the same table, …).
//!
//! [`write_whole`] writes bytes already in memory (a diagram image) the same way, in one
//! blocking call: same part file, same move.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::jobs::{Job, PartPaths};
use super::ledger::PART_SUFFIX;
use crate::driver::Held;
use crate::error::{AppError, AppResult, ErrorKind};
use crate::private_fs;

/// Size of the pieces a formatter hands to the writer.
pub const CHUNK_BYTES: usize = 64 * 1024;
/// Pieces waiting for the writer thread.
pub const CHUNK_QUEUE: usize = 8;
/// How long [`FileSink::commit`] waits for the writer thread (flush, `sync_all`, move)
/// before it gives up on a disk that does not answer.
pub const COMMIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Most bytes of the target's name the part file's name keeps: the dot, the tag and the
/// suffix (24 bytes) come on top, and the whole must fit the 255-byte name limit of common
/// file systems. A name the user typed in the dialog can be longer than that.
const PART_NAME_BYTES: usize = 200;

/// The part file of `target`: hidden, in the same folder (so the final move stays on one
/// file system), with a random 8-hex-digit tag.
pub fn part_path(target: &Path) -> AppResult<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| AppError::new(ErrorKind::Invalid, "the chosen file has no name"))?;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut part = OsString::from(".");
    if name.len() > PART_NAME_BYTES {
        // Only the hidden part file gets a shorter name; the target keeps the typed one.
        let lossy = name.to_string_lossy();
        let mut cut = PART_NAME_BYTES;
        while !lossy.is_char_boundary(cut) {
            cut -= 1;
        }
        part.push(&lossy[..cut]);
    } else {
        part.push(name);
    }
    part.push(format!(".{}{PART_SUFFIX}", &tag[..8]));
    Ok(target.with_file_name(part))
}

fn io_err(what: &str, e: std::io::Error) -> AppError {
    AppError::new(ErrorKind::Io, format!("{what}: {e}"))
}

fn writer_gone() -> AppError {
    AppError::new(ErrorKind::Io, "the file writer stopped")
}

fn timed_out() -> AppError {
    AppError::new(
        ErrorKind::Io,
        "could not save the file: the disk did not answer in time, the export was stopped",
    )
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "export cancelled")
}

fn shown_name(target: &Path) -> String {
    target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn appeared(target: &Path) -> AppError {
    let name = shown_name(target);
    AppError::new(
        ErrorKind::Io,
        format!("could not save the file: {name} was created meanwhile, it was kept"),
    )
}

fn exists(target: &Path) -> AppError {
    let name = shown_name(target);
    AppError::new(
        ErrorKind::Io,
        format!("could not save the file: {name} already exists, it was kept"),
    )
}

/// How the complete part becomes the chosen file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Finish {
    /// A file existed under the chosen name: the save dialog confirmed replacing it.
    Replace,
    /// None existed: a file that appeared meanwhile is kept.
    Keep,
}

/// Moves the complete `part` to `target` (see [`Finish`]), then syncs the folder.
fn finish(part: &Path, target: &Path, how: Finish) -> AppResult<()> {
    let save_err = |e| io_err("could not save the file", e);
    match how {
        Finish::Replace => fs::rename(part, target).map_err(save_err)?,
        // A hard link never replaces: it fails when the name is taken.
        Finish::Keep => match fs::hard_link(part, target) {
            Ok(()) => {
                let _ = fs::remove_file(part);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(appeared(target));
            }
            // No hard links on this file system (FAT, some network shares): look, then
            // rename (a file created in between would be replaced).
            Err(_) => {
                if fs::symlink_metadata(target).is_ok() {
                    return Err(appeared(target));
                }
                fs::rename(part, target).map_err(save_err)?;
            }
        },
    }
    if let Some(dir) = target.parent() {
        private_fs::sync_dir(dir);
    }
    Ok(())
}

/// Creates `part` for `target` (exclusive, never through a link, 0600 on Unix) and says how
/// it will become `target`: a file there now was confirmed by the save dialog (see
/// [`Finish`]), unless `confirmed` is false (a name the dialog never showed): then a file
/// there is kept and nothing is created. Blocking.
fn create_part(part: &Path, target: &Path, confirmed: bool) -> AppResult<(File, Finish)> {
    let how = match fs::symlink_metadata(target) {
        Ok(_) if confirmed => Finish::Replace,
        Ok(_) => return Err(exists(target)),
        Err(_) => Finish::Keep,
    };
    let file = private_fs::create_new_private_file(part)
        .map_err(|e| io_err("could not create the file", e))?;
    Ok((file, how))
}

/// Writes `bytes` to `target` through a part file (created like [`FileSink`]'s, written,
/// `sync_all`, then moved by the same rule as [`FileSink::commit`]); returns the bytes
/// written. Blocking: call it through `spawn_blocking`. On any error the part file is
/// removed, and a file that was at `target` is left as it was.
pub fn write_whole(target: &Path, bytes: &[u8]) -> AppResult<u64> {
    write_whole_then(target, bytes, true, || {})
}

/// [`write_whole`] to a name the save dialog did not show (the chosen name with an
/// extension added): a file already there is never replaced (`Io`).
pub fn write_whole_new(target: &Path, bytes: &[u8]) -> AppResult<u64> {
    write_whole_then(target, bytes, false, || {})
}

/// [`write_whole`] (`confirmed`) or [`write_whole_new`], running `before_move` once the
/// part is complete (tests use it to make a file appear meanwhile).
fn write_whole_then(
    target: &Path,
    bytes: &[u8],
    confirmed: bool,
    before_move: impl FnOnce(),
) -> AppResult<u64> {
    let part = part_path(target)?;
    let (file, how) = create_part(&part, target, confirmed)?;
    let moved = write_and_sync(file, bytes).and_then(|()| {
        before_move();
        finish(&part, target, how)
    });
    if let Err(e) = moved {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    Ok(bytes.len() as u64)
}

/// Writes `bytes`, syncs and closes `file`.
fn write_and_sync(mut file: File, bytes: &[u8]) -> AppResult<()> {
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| io_err("could not write the file", e))
}

enum Cmd {
    /// Bytes to write, and the stream budget they hold: given back once written.
    Chunk(Vec<u8>, Option<Held>),
    Commit,
}

/// Writes the chunks until `Commit` (then flush, `sync_all`, [`finish`]: `Some(bytes)`)
/// or until the channel closes (`None`: aborted).
fn write_all(
    file: File,
    rx: &mut mpsc::Receiver<Cmd>,
    part: &Path,
    target: &Path,
    how: Finish,
    abandoned: &AtomicBool,
) -> AppResult<Option<u64>> {
    let mut out = BufWriter::with_capacity(CHUNK_BYTES, file);
    let mut written = 0u64;
    while let Some(cmd) = rx.blocking_recv() {
        match cmd {
            Cmd::Chunk(bytes, held) => {
                out.write_all(&bytes)
                    .map_err(|e| io_err("could not write the file", e))?;
                written += bytes.len() as u64;
                // In the file's buffer or on disk now: the bytes in flight go back.
                drop(bytes);
                drop(held);
            }
            Cmd::Commit => {
                let file = out
                    .into_inner()
                    .map_err(|e| io_err("could not write the file", e.into_error()))?;
                file.sync_all()
                    .map_err(|e| io_err("could not write the file", e))?;
                drop(file);
                // The commit gave up on this thread while the disk did not answer: the
                // export was reported as failed, so the file must not appear now.
                if abandoned.load(Ordering::SeqCst) {
                    return Err(timed_out());
                }
                finish(part, target, how)?;
                return Ok(Some(written));
            }
        }
    }
    Ok(None)
}

/// What the writer thread works on.
struct Writer {
    part: PathBuf,
    target: PathBuf,
    how: Finish,
    parts: PartPaths,
    failure: Arc<Mutex<Option<AppError>>>,
    /// Set when the commit stopped waiting for this thread.
    abandoned: Arc<AtomicBool>,
}

impl Writer {
    /// The writer thread: its error is stored in `failure` before the channel closes, so
    /// a `write` that finds the channel closed reports it. The part file is gone (moved or
    /// removed) when it returns, and no longer registered on the job.
    fn run(self, file: File, mut rx: mpsc::Receiver<Cmd>) -> AppResult<u64> {
        let outcome = write_all(
            file,
            &mut rx,
            &self.part,
            &self.target,
            self.how,
            &self.abandoned,
        );
        if let Err(e) = &outcome {
            *self.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
        }
        drop(rx);
        let result = match outcome {
            Ok(Some(written)) => Ok(written),
            other => {
                let _ = fs::remove_file(&self.part);
                Err(other.err().unwrap_or_else(cancelled))
            }
        };
        self.parts.remove(&self.part);
        result
    }
}

/// An export's output file. Dropped without [`Self::commit`], it closes its channel and
/// the writer thread removes the part file.
pub struct FileSink {
    tx: mpsc::Sender<Cmd>,
    writer: JoinHandle<AppResult<u64>>,
    failure: Arc<Mutex<Option<AppError>>>,
    abandoned: Arc<AtomicBool>,
}

impl FileSink {
    /// Creates the part file of `target` (exclusive, never through a link, 0600 on Unix)
    /// and starts its writer thread. The part is registered on `job` (removed at app
    /// exit) until it is moved or removed. Notes whether `target` exists now (the save
    /// dialog confirmed replacing it; see the module doc). A cancelled job creates
    /// nothing (`Cancelled`).
    pub async fn create(target: PathBuf, job: &Job) -> AppResult<FileSink> {
        if job.is_cancelled() {
            return Err(cancelled());
        }
        let part = part_path(&target)?;
        let parts = job.part_paths();
        // Registered first: an app exit while the file is being created still removes it.
        parts.add(part.clone());
        let (open, look, ledger) = (part.clone(), target.clone(), parts.clone());
        let opened = tokio::task::spawn_blocking(move || {
            let made = create_part(&open, &look, true)?;
            // Recorded for the next start's sweep, should the app crash (#984).
            ledger.created(&open, &made.0);
            Ok(made)
        })
            .await
            .unwrap_or_else(|e| Err(e.into()));
        let (file, how) = match opened {
            Ok(opened) => opened,
            Err(e) => {
                parts.remove(&part);
                return Err(e);
            }
        };
        // Cancelled (or the app exiting) while the file was being created.
        if job.is_cancelled() {
            drop(file);
            let gone = part.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_file(gone)).await;
            parts.remove(&part);
            return Err(cancelled());
        }
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let failure = Arc::new(Mutex::new(None));
        let abandoned = Arc::new(AtomicBool::new(false));
        let writer = Writer {
            part,
            target,
            how,
            parts,
            failure: failure.clone(),
            abandoned: abandoned.clone(),
        };
        let writer = tokio::task::spawn_blocking(move || writer.run(file, rx));
        Ok(FileSink {
            tx,
            writer,
            failure,
            abandoned,
        })
    }

    /// Queues `chunk` (waits while [`CHUNK_QUEUE`] chunks are pending). A failed writer
    /// thread is reported here as `Io` (possibly one call after the failing write).
    pub async fn write(&self, chunk: Vec<u8>) -> AppResult<()> {
        self.write_holding(chunk, None).await
    }

    /// [`Self::write`], keeping `held` (bytes of a stream budget) until the chunk is
    /// written: what the chunk was made from counts as in flight until then.
    pub async fn write_holding(&self, chunk: Vec<u8>, held: Option<Held>) -> AppResult<()> {
        if self.tx.send(Cmd::Chunk(chunk, held)).await.is_ok() {
            return Ok(());
        }
        Err(self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(writer_gone))
    }

    /// Writes what is queued, flushes, syncs and moves the part file to the chosen name;
    /// returns the bytes written. On error the part file is removed.
    pub async fn commit(self) -> AppResult<u64> {
        self.commit_within(COMMIT_TIMEOUT).await
    }

    /// [`Self::commit`], giving up after `limit` (`Io`, "did not answer"): a disk that hangs
    /// in `sync_all` must not hold the export's final event back for ever. The writer
    /// thread cannot be stopped; it is told not to move the file if it ever gets there,
    /// and its part file stays registered on the job (removed at exit).
    pub async fn commit_within(self, limit: Duration) -> AppResult<u64> {
        let FileSink {
            tx,
            writer,
            abandoned,
            ..
        } = self;
        let work = async {
            // A closed channel means the writer already failed: its error comes from `writer`.
            let _ = tx.send(Cmd::Commit).await;
            drop(tx);
            writer.await.map_err(AppError::from)?
        };
        match tokio::time::timeout(limit, work).await {
            Ok(done) => done,
            Err(_) => {
                abandoned.store(true, Ordering::SeqCst);
                Err(timed_out())
            }
        }
    }

    /// Stops writing and waits until the part file is removed.
    pub async fn abort(self) {
        let FileSink { tx, writer, .. } = self;
        drop(tx);
        let _ = writer.await;
    }
}

/// A part file written through a handle the app holds (a dump tool given it as stdout, a
/// compressor), reserved next to the target like [`FileSink`]'s (same name rule, exclusive,
/// never through a link, owner-only on Unix, registered on the job for app exit) and moved to
/// the target only by [`PartFile::commit`]. Dropped without it, the file is removed.
///
/// The handle opened by the exclusive create is kept and is the only way the file is
/// written, read back, synced and made owner-only: a process that swaps the name for a link
/// or another file meanwhile never gets anything written through it, and `commit` refuses
/// to move a name that no longer is this file (Unix: same device and inode). What `commit`
/// cannot rule out: a swap between that check and the rename (the link would be moved to
/// the target name; nothing is written through it).
///
/// How the part becomes the target ([`Finish`]) is decided once, when the first part is
/// reserved right after the save dialog; a [`PartFile::sibling`] (the gzip) inherits it.
/// A crash (not a quit: `Transfers::shutdown` removes the parts) leaves the hidden,
/// owner-only `.<name>.<tag>.tablemax-part` next to the target, until the next start removes
/// it from its record in the part ledger (`super::ledger`, #984).
pub struct PartFile {
    /// Held until the move or the removal (Windows: closed right before them, as it does
    /// not share delete).
    file: Option<File>,
    path: PathBuf,
    target: PathBuf,
    how: Finish,
    parts: PartPaths,
    committed: bool,
}

/// Creates a part of `target` with `how` already decided. Blocking.
fn reserve_part(target: &Path, how: Option<Finish>, job: &Job) -> AppResult<PartFile> {
    if job.is_cancelled() {
        return Err(cancelled());
    }
    let path = part_path(target)?;
    let parts = job.part_paths();
    parts.add(path.clone());
    let how = match how {
        Some(how) => Ok(how),
        None => match fs::symlink_metadata(target) {
            Ok(_) => Ok(Finish::Replace),
            Err(_) => Ok(Finish::Keep),
        },
    };
    let made = how.and_then(|how| {
        private_fs::create_new_private_rw(&path)
            .map(|file| {
                // Recorded for the next start's sweep, should the app crash (#984).
                parts.created(&path, &file);
                (file, how)
            })
            .map_err(|e| io_err("could not create the file", e))
    });
    match made {
        Ok((file, how)) => Ok(PartFile {
            file: Some(file),
            path,
            target: target.to_path_buf(),
            how,
            parts,
            committed: false,
        }),
        Err(e) => {
            parts.remove(&path);
            Err(e)
        }
    }
}

/// The name still is the file of `file`: a regular file, not a link, same device and inode.
#[cfg(unix)]
fn same_file(path: &Path, file: &File) -> AppResult<()> {
    use std::os::unix::fs::MetadataExt;
    let swapped = || AppError::new(ErrorKind::Io, "could not save the file: its part file was replaced meanwhile");
    let named = fs::symlink_metadata(path).map_err(|_| swapped())?;
    let held = file.metadata().map_err(|e| io_err("could not write the file", e))?;
    if !named.file_type().is_file() || named.dev() != held.dev() || named.ino() != held.ino() {
        return Err(swapped());
    }
    Ok(())
}

/// Volume serial number and file index of an open handle.
#[cfg(windows)]
pub(crate) fn file_id(file: &File) -> Option<(u32, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is the open `file`'s, and `info` a valid out-parameter.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    Some((info.dwVolumeSerialNumber, index))
}

/// The name still is the file of `file`: not a link (the name is opened as itself, never
/// followed), same volume and file index.
#[cfg(windows)]
fn same_file(path: &Path, file: &File) -> AppResult<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE,
    };
    let swapped = || AppError::new(ErrorKind::Io, "could not save the file: its part file was replaced meanwhile");
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => {}
        _ => return Err(swapped()),
    }
    let named = fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .map_err(|_| swapped())?;
    match (file_id(&named), file_id(file)) {
        (Some(a), Some(b)) if a == b => Ok(()),
        _ => Err(swapped()),
    }
}

#[cfg(not(any(unix, windows)))]
fn same_file(path: &Path, _file: &File) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => Ok(()),
        _ => Err(AppError::new(ErrorKind::Io, "could not save the file: its part file was replaced meanwhile")),
    }
}

impl PartFile {
    /// Reserves the empty part file of `target` for `job`, right after the save dialog: a
    /// file at `target` now is the one the dialog confirmed replacing. Blocking: call it
    /// through `spawn_blocking`. A cancelled job reserves nothing (`Cancelled`).
    pub fn reserve(target: &Path, job: &Job) -> AppResult<PartFile> {
        reserve_part(target, None, job)
    }

    /// A second part of the same target (a compressed copy), which will be moved by the
    /// first one's rule: a file that appeared at the target since the dialog is kept.
    /// Blocking.
    pub fn sibling(&self, job: &Job) -> AppResult<PartFile> {
        reserve_part(&self.target, Some(self.how), job)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The held handle (read and write).
    pub fn file(&self) -> &File {
        self.file.as_ref().expect("held until the move or the removal")
    }

    /// Its size now, read on the held handle (0 when it cannot be read).
    pub fn size(&self) -> u64 {
        self.file().metadata().map_or(0, |m| m.len())
    }

    /// Syncs the held handle, makes it owner-only through it, checks the name still is this
    /// file, then moves it to the target (the rule of [`FileSink::commit`]); returns its
    /// size. Gives up after [`COMMIT_TIMEOUT`] on a disk that does not answer (the part is
    /// then not moved, and removed at exit). On error the part is removed.
    pub async fn commit(self) -> AppResult<u64> {
        self.commit_within(COMMIT_TIMEOUT).await
    }

    /// [`Self::commit`] with another time limit (tests).
    pub async fn commit_within(self, limit: Duration) -> AppResult<u64> {
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = abandoned.clone();
        let work = tokio::task::spawn_blocking(move || self.commit_now(&flag));
        match tokio::time::timeout(limit, work).await {
            Ok(done) => done?,
            Err(_) => {
                abandoned.store(true, Ordering::SeqCst);
                Err(timed_out())
            }
        }
    }

    fn commit_now(mut self, abandoned: &AtomicBool) -> AppResult<u64> {
        let write_err = |e| io_err("could not write the file", e);
        self.file().sync_all().map_err(write_err)?;
        private_fs::restrict_open_file(self.file(), 0o600).map_err(write_err)?;
        let size = self.size();
        if abandoned.load(Ordering::SeqCst) {
            return Err(timed_out());
        }
        same_file(&self.path, self.file())?;
        // Closed before the move: Windows refuses to rename a file open without delete
        // sharing (the window this leaves there, between the check and the move, is the one
        // the type's docs name).
        drop(self.file.take());
        finish(&self.path, &self.target, self.how)?;
        self.committed = true;
        self.parts.remove(&self.path);
        Ok(size)
    }
}

impl std::fmt::Debug for PartFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PartFile")
            .field("path", &self.path)
            .field("committed", &self.committed)
            .finish_non_exhaustive()
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.file.take());
            // Only the name this part still has: a link swapped in is removed, never followed.
            let _ = fs::remove_file(&self.path);
            self.parts.remove(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::transfer::jobs::{JobKind, Transfers};

    /// The file names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn is_part_of(name: &str, target: &str) -> bool {
        let Some(rest) = name
            .strip_prefix(&format!(".{target}."))
            .and_then(|r| r.strip_suffix(PART_SUFFIX))
        else {
            return false;
        };
        rest.len() == 8 && rest.chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn part_path_is_hidden_next_to_the_target() {
        let target = Path::new("/data/exports/items.csv");
        let part = part_path(target).unwrap();
        assert_eq!(part.parent(), target.parent());
        let name = part.file_name().unwrap().to_str().unwrap();
        assert!(is_part_of(name, "items.csv"), "{name}");
        assert_ne!(part_path(target).unwrap(), part, "random tag");
        assert_eq!(
            part_path(Path::new("/")).unwrap_err().kind,
            ErrorKind::Invalid
        );
    }

    /// A name the user typed in the dialog can be as long as the file system allows: the
    /// hidden part file adds a dot, a tag and a suffix, and must still fit 255 bytes.
    #[test]
    fn part_path_of_a_long_name_still_fits_the_file_system() {
        for name in [
            format!("{}.csv", "a".repeat(251)),
            format!("{}.csv", "é".repeat(125)),
            format!("{}.csv", "😀".repeat(63)),
        ] {
            assert!(name.len() > 250, "{}", name.len());
            let target = Path::new("/d").join(&name);
            let part = part_path(&target).unwrap();
            let got = part.file_name().unwrap().to_str().unwrap();
            assert!(got.len() <= 255, "{} bytes", got.len());
            assert!(got.starts_with('.') && got.ends_with(PART_SUFFIX), "{got}");
            assert_eq!(part.parent(), target.parent());
        }
    }

    #[tokio::test]
    async fn part_file_is_renamed_on_commit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out.csv");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        let listed = names(dir.path());
        assert_eq!(listed.len(), 1);
        assert!(is_part_of(&listed[0], "out.csv"), "{listed:?}");
        assert_eq!(job.part_paths().list(), vec![dir.path().join(&listed[0])]);
        sink.write(b"a,b\r\n".to_vec()).await.unwrap();
        sink.write(b"1,2\r\n".to_vec()).await.unwrap();
        assert!(!target.exists(), "nothing under the chosen name before commit");
        assert_eq!(sink.commit().await.unwrap(), 10);
        assert_eq!(fs::read_to_string(&target).unwrap(), "a,b\r\n1,2\r\n");
        assert_eq!(names(dir.path()), vec!["out.csv"]);
        assert!(job.part_paths().list().is_empty(), "no part left to clean up");
    }

    /// A writer thread stuck in the disk (here: asleep) does not hold `commit` for ever, and
    /// the file it would move later is not moved.
    #[tokio::test]
    async fn commit_gives_up_on_a_hung_disk() {
        let (tx, mut rx) = mpsc::channel(CHUNK_QUEUE);
        let abandoned = Arc::new(AtomicBool::new(false));
        let flag = abandoned.clone();
        let writer = tokio::task::spawn_blocking(move || {
            // Takes the commit order, then hangs the way a `sync_all` can.
            let _ = rx.blocking_recv();
            std::thread::sleep(Duration::from_millis(600));
            if flag.load(Ordering::SeqCst) {
                Err(timed_out())
            } else {
                Ok(1)
            }
        });
        let sink = FileSink {
            tx,
            writer,
            failure: Arc::new(Mutex::new(None)),
            abandoned: abandoned.clone(),
        };
        let started = std::time::Instant::now();
        let e = sink
            .commit_within(Duration::from_millis(100))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.contains("did not answer"), "{}", e.message);
        assert!(started.elapsed() < Duration::from_millis(500));
        assert!(abandoned.load(Ordering::SeqCst), "the thread is told");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn part_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();
        let targets = [
            (dir.path().join("new.csv"), false),
            (dir.path().join("old.csv"), true),
        ];
        for (target, existed) in targets {
            if existed {
                fs::write(&target, "old").unwrap();
                fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
            }
            let sink = FileSink::create(target.clone(), &job).await.unwrap();
            let part = job.part_paths().list().pop().unwrap();
            assert_eq!(mode(&part), 0o600, "{}", part.display());
            sink.write(b"x".to_vec()).await.unwrap();
            sink.commit().await.unwrap();
            assert_eq!(mode(&target), 0o600, "{}", target.display());
        }
    }

    #[tokio::test]
    async fn part_file_is_removed_on_abort_and_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out.json");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"[\n".to_vec()).await.unwrap();
        sink.abort().await;
        assert!(names(dir.path()).is_empty());
        assert!(job.part_paths().list().is_empty());

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"[\n".to_vec()).await.unwrap();
        drop(sink);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !names(dir.path()).is_empty() || !job.part_paths().list().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the dropped sink's part file is removed");

        // A cancelled job creates no file.
        let cancelled = t.begin("w", JobKind::Export).unwrap();
        t.shutdown();
        let err = FileSink::create(target, &cancelled).await.err().unwrap();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert!(names(dir.path()).is_empty());
        assert!(cancelled.part_paths().list().is_empty());
    }

    #[tokio::test]
    async fn existing_target_is_replaced_only_at_commit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out.sql");
        fs::write(&target, "old").unwrap();
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"new".to_vec()).await.unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        sink.abort().await;
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(dir.path()), vec!["out.sql"]);

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"new".to_vec()).await.unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        sink.commit().await.unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(names(dir.path()), vec!["out.sql"]);
    }

    /// Two exports of `items` both propose `items.csv`, and the dialog asked neither time
    /// (no file yet): the second to finish must not replace the first.
    #[tokio::test]
    async fn target_created_meanwhile_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("items.csv");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();
        let first = FileSink::create(target.clone(), &job).await.unwrap();
        let second = FileSink::create(target.clone(), &job).await.unwrap();
        first.write(b"first".to_vec()).await.unwrap();
        second.write(b"second".to_vec()).await.unwrap();
        assert_eq!(second.commit().await.unwrap(), 6);
        let err = first.commit().await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert!(err.message.contains("items.csv"), "{}", err.message);
        assert_eq!(fs::read_to_string(&target).unwrap(), "second");
        assert_eq!(names(dir.path()), vec!["items.csv"], "no part left");
        assert!(job.part_paths().list().is_empty());
    }

    #[test]
    fn write_whole_replaces_only_at_rename_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("shop-diagram.png");
        assert_eq!(write_whole(&target, b"first").unwrap(), 5);
        assert_eq!(fs::read(&target).unwrap(), b"first");
        assert_eq!(names(dir.path()), vec!["shop-diagram.png"]);

        // A file the dialog confirmed replacing stays as it was until the final move.
        let mut before_move = None;
        let written = write_whole_then(&target, b"second", true, || {
            before_move = Some((fs::read(&target).unwrap(), names(dir.path())));
        });
        assert_eq!(written.unwrap(), 6);
        let (old, listed) = before_move.unwrap();
        assert_eq!(old, b"first");
        assert_eq!(listed.len(), 2, "the complete part, next to the old file: {listed:?}");
        assert!(listed.iter().any(|n| is_part_of(n, "shop-diagram.png")), "{listed:?}");
        assert_eq!(fs::read(&target).unwrap(), b"second");
        assert_eq!(names(dir.path()), vec!["shop-diagram.png"]);

        // No file under the chosen name when the dialog closed, one created meanwhile: it is
        // kept, the part removed.
        let late = dir.path().join("late.svg");
        let err = write_whole_then(&late, b"mine", true, || fs::write(&late, "theirs").unwrap())
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(
            err.message,
            "could not save the file: late.svg was created meanwhile, it was kept"
        );
        assert_eq!(fs::read_to_string(&late).unwrap(), "theirs");
        assert_eq!(names(dir.path()), vec!["late.svg", "shop-diagram.png"]);

        // The move fails (a folder has that name): the folder and what it holds are intact,
        // and no part is left.
        let busy = dir.path().join("busy.png");
        fs::create_dir(&busy).unwrap();
        fs::write(busy.join("inside.txt"), "kept").unwrap();
        let err = write_whole(&busy, b"image").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io, "{}", err.message);
        assert!(err.message.starts_with("could not save the file: "), "{}", err.message);
        assert_eq!(fs::read_to_string(busy.join("inside.txt")).unwrap(), "kept");
        assert_eq!(names(dir.path()), vec!["busy.png", "late.svg", "shop-diagram.png"]);
    }

    /// A name the dialog did not show never replaces a file, whether it was there before or
    /// appeared meanwhile.
    #[test]
    fn write_whole_new_never_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("x.html.png");
        assert_eq!(write_whole_new(&target, b"png").unwrap(), 3);
        assert_eq!(fs::read(&target).unwrap(), b"png");
        let err = write_whole_new(&target, b"other").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(err.message, "could not save the file: x.html.png already exists, it was kept");
        assert_eq!(fs::read(&target).unwrap(), b"png");
        let late = dir.path().join("y.svg");
        let err = write_whole_then(&late, b"mine", false, || fs::write(&late, "theirs").unwrap())
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert_eq!(fs::read_to_string(&late).unwrap(), "theirs");
        assert_eq!(names(dir.path()), vec!["x.html.png", "y.svg"], "no part left");
    }

    #[test]
    fn write_whole_reports_an_unusable_folder_without_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone").join("x.png");
        let err = write_whole(&gone, b"image").unwrap_err();
        assert_eq!(err.kind, ErrorKind::Io);
        assert!(err.message.starts_with("could not create the file: "), "{}", err.message);
        let shown = dir.path().to_string_lossy();
        assert!(!err.message.contains(shown.as_ref()), "{}", err.message);
        assert!(err.message.len() < 200, "{}", err.message);
        assert_eq!(write_whole(Path::new("/"), b"x").unwrap_err().kind, ErrorKind::Invalid);
        assert!(names(dir.path()).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let ro = dir.path().join("read-only");
            fs::create_dir(&ro).unwrap();
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
            let probe = ro.join("probe");
            if fs::write(&probe, "").is_ok() {
                eprintln!("skipped: running as root, mode 555 does not deny writes");
                let _ = fs::remove_file(&probe);
            } else {
                let err = write_whole(&ro.join("x.png"), b"image").unwrap_err();
                assert_eq!(err.kind, ErrorKind::Io);
                assert!(err.message.starts_with("could not create the file: "), "{}", err.message);
                assert!(names(&ro).is_empty());
            }
            fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// A link at the chosen name is replaced by the file (the dialog confirmed replacing
    /// it): what it points to is never written.
    #[cfg(unix)]
    #[test]
    fn write_whole_never_writes_through_a_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let victim = outside.path().join("victim.txt");
        fs::write(&victim, "kept").unwrap();
        let target = dir.path().join("x.png");
        symlink(&victim, &target).unwrap();
        write_whole(&target, b"image").unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "kept");
        let meta = fs::symlink_metadata(&target).unwrap();
        assert!(meta.file_type().is_file(), "the link itself was replaced");
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read(&target).unwrap(), b"image");

        let nowhere = outside.path().join("nowhere.png");
        let dangling = dir.path().join("y.svg");
        symlink(&nowhere, &dangling).unwrap();
        write_whole(&dangling, b"<svg/>").unwrap();
        assert!(fs::symlink_metadata(&nowhere).is_err(), "nothing created through the link");
        assert_eq!(fs::read(&dangling).unwrap(), b"<svg/>");
        assert_eq!(names(dir.path()), vec!["x.png", "y.svg"]);
        assert_eq!(names(outside.path()), vec!["victim.txt"]);
    }

    #[tokio::test]
    async fn writer_error_surfaces_as_io() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("exports");
        fs::create_dir(&dir).unwrap();
        let target = dir.join("out.csv");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(vec![b'x'; CHUNK_BYTES]).await.unwrap();
        // The folder disappears while the export runs.
        fs::remove_dir_all(&dir).unwrap();
        let mut result = Ok(());
        for _ in 0..4 {
            result = sink.write(vec![b'y'; CHUNK_BYTES]).await;
            if result.is_err() {
                break;
            }
        }
        let err = match result {
            Err(e) => e,
            Ok(()) => sink.commit().await.unwrap_err(),
        };
        assert_eq!(err.kind, ErrorKind::Io, "{}", err.message);
        assert!(!target.exists());
        assert!(!dir.exists());
    }

    /// A part file written through its held handle: reserved empty and owner-only next to
    /// the target, moved only by `commit` (replacing a file the dialog confirmed), removed
    /// when dropped.
    #[tokio::test]
    async fn part_file_reserve_commit_and_drop() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("shop.dump");
        fs::write(&target, "old").unwrap();
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Backup).unwrap();

        let part = PartFile::reserve(&target, &job).unwrap();
        let name = part.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(is_part_of(&name, "shop.dump"), "{name}");
        assert_eq!(part.size(), 0);
        assert_eq!(job.part_paths().list(), vec![part.path().to_path_buf()]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(part.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Written; dropped without commit: gone, the old file intact.
        part.file().write_all(b"half").unwrap();
        drop(part);
        assert_eq!(names(dir.path()), vec!["shop.dump"]);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert!(job.part_paths().list().is_empty());

        let part = PartFile::reserve(&target, &job).unwrap();
        part.file().write_all(b"dump!").unwrap();
        assert_eq!(part.size(), 5);
        assert_eq!(part.commit().await.unwrap(), 5);
        assert_eq!(fs::read_to_string(&target).unwrap(), "dump!");
        assert_eq!(names(dir.path()), vec!["shop.dump"]);
        assert!(job.part_paths().list().is_empty());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the backup is owner-only");
        }

        // A file created meanwhile under a name that did not exist is kept, and so it is for
        // a sibling part (the gzip) reserved after it appeared.
        let fresh = dir.path().join("new.sql");
        let part = PartFile::reserve(&fresh, &job).unwrap();
        fs::write(&fresh, "theirs").unwrap();
        let gz = part.sibling(&job).unwrap();
        drop(part);
        let e = gz.commit().await.unwrap_err();
        assert!(e.message.contains("was created meanwhile"), "{}", e.message);
        assert_eq!(fs::read_to_string(&fresh).unwrap(), "theirs");
        assert_eq!(names(dir.path()), vec!["new.sql", "shop.dump"]);

        // A cancelled job reserves nothing.
        t.shutdown();
        assert_eq!(PartFile::reserve(&target, &job).unwrap_err().kind, ErrorKind::Cancelled);
        assert_eq!(names(dir.path()), vec!["new.sql", "shop.dump"]);
    }

    /// The part's name swapped for a link (or another file) right after the reserve: nothing
    /// is written through it, the link's target is untouched, and commit refuses to move it.
    #[cfg(unix)]
    #[tokio::test]
    async fn part_swapped_for_a_link_is_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("authorized_keys");
        fs::write(&victim, "keep me").unwrap();
        let target = dir.path().join("shop.sql");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Backup).unwrap();
        let part = PartFile::reserve(&target, &job).unwrap();
        fs::remove_file(part.path()).unwrap();
        std::os::unix::fs::symlink(&victim, part.path()).unwrap();
        part.file().write_all(b"the dump").unwrap();
        assert_eq!(part.size(), 8);
        let e = part.commit().await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
        assert!(e.message.contains("replaced meanwhile"), "{}", e.message);
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me");
        assert!(!target.exists());
        assert_eq!(names(dir.path()), vec!["authorized_keys"], "the link is removed, not followed");

        // A foreign file swapped in is not moved either.
        let part = PartFile::reserve(&target, &job).unwrap();
        fs::remove_file(part.path()).unwrap();
        fs::write(part.path(), "foreign").unwrap();
        assert!(part.commit().await.is_err());
        assert!(!target.exists());
    }

    /// Windows: while the job holds the part, its name can be neither deleted nor renamed
    /// (no delete sharing), the tool can still open it to write, and the commit moves it.
    #[cfg(windows)]
    #[tokio::test]
    async fn windows_part_cannot_be_deleted_or_renamed_while_held() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("shop.sql");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Backup).unwrap();
        let part = PartFile::reserve(&target, &job).unwrap();
        assert!(fs::remove_file(part.path()).is_err(), "delete refused");
        assert!(fs::rename(part.path(), dir.path().join("moved")).is_err(), "rename refused");
        // A tool opening it by name to write (as `--result-file` does) still can.
        fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(part.path())
            .unwrap()
            .write_all(b"dump")
            .unwrap();
        assert_eq!(part.commit().await.unwrap(), 4);
        assert_eq!(fs::read_to_string(&target).unwrap(), "dump");
        assert_eq!(names(dir.path()), vec!["shop.sql"]);
    }
}
