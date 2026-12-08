//! The file an export writes: a hidden part file next to the chosen one
//! (`.<name>.<8 hex>.tablemax-part`), written by a blocking thread fed through a bounded
//! channel, synced and renamed to the chosen name only once complete. Abort, error or a
//! sink dropped without commit remove the part file; an existing file with the chosen
//! name is replaced only by the final rename.

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::jobs::Job;
use crate::error::{AppError, AppResult, ErrorKind};

/// Size of the pieces a formatter hands to the writer.
pub const CHUNK_BYTES: usize = 64 * 1024;
/// Pieces waiting for the writer thread.
pub const CHUNK_QUEUE: usize = 8;
const PART_SUFFIX: &str = ".tablemax-part";

/// The part file of `target`: hidden, in the same folder (so the final rename stays on
/// one file system), with a random 8-hex-digit tag.
pub fn part_path(target: &Path) -> AppResult<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| AppError::new(ErrorKind::Invalid, "the chosen file has no name"))?;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let mut part = OsString::from(".");
    part.push(name);
    part.push(format!(".{}{PART_SUFFIX}", &tag[..8]));
    Ok(target.with_file_name(part))
}

fn io_err(what: &str, e: std::io::Error) -> AppError {
    AppError::new(ErrorKind::Io, format!("{what}: {e}"))
}

fn writer_gone() -> AppError {
    AppError::new(ErrorKind::Io, "the file writer stopped")
}

enum Cmd {
    Chunk(Vec<u8>),
    Commit,
}

/// Writes the chunks until `Commit` (then flush, `sync_all`, rename: `Some(bytes)`) or
/// until the channel closes (`None`: aborted).
fn write_all(
    file: File,
    rx: &mut mpsc::Receiver<Cmd>,
    part: &Path,
    target: &Path,
) -> AppResult<Option<u64>> {
    let mut out = BufWriter::with_capacity(CHUNK_BYTES, file);
    let mut written = 0u64;
    while let Some(cmd) = rx.blocking_recv() {
        match cmd {
            Cmd::Chunk(bytes) => {
                out.write_all(&bytes)
                    .map_err(|e| io_err("could not write the file", e))?;
                written += bytes.len() as u64;
            }
            Cmd::Commit => {
                let file = out
                    .into_inner()
                    .map_err(|e| io_err("could not write the file", e.into_error()))?;
                file.sync_all()
                    .map_err(|e| io_err("could not write the file", e))?;
                drop(file);
                std::fs::rename(part, target)
                    .map_err(|e| io_err("could not save the file", e))?;
                return Ok(Some(written));
            }
        }
    }
    Ok(None)
}

/// The writer thread: its error is stored in `failure` before the channel closes, so a
/// `write` that finds the channel closed reports it.
fn run_writer(
    file: File,
    mut rx: mpsc::Receiver<Cmd>,
    part: &Path,
    target: &Path,
    failure: &Mutex<Option<AppError>>,
) -> AppResult<u64> {
    let outcome = write_all(file, &mut rx, part, target);
    if let Err(e) = &outcome {
        *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.clone());
    }
    drop(rx);
    match outcome {
        Ok(Some(written)) => Ok(written),
        other => {
            let _ = std::fs::remove_file(part);
            Err(other
                .err()
                .unwrap_or_else(|| AppError::new(ErrorKind::Cancelled, "export cancelled")))
        }
    }
}

/// An export's output file. Dropped without [`Self::commit`], it closes its channel and
/// the writer thread removes the part file.
pub struct FileSink {
    tx: mpsc::Sender<Cmd>,
    writer: JoinHandle<AppResult<u64>>,
    failure: Arc<Mutex<Option<AppError>>>,
}

impl FileSink {
    /// Creates the part file of `target` (`create_new`) and starts its writer thread; the
    /// part path is recorded on `job` (removed at app exit). A cancelled job creates
    /// nothing (`Cancelled`).
    pub async fn create(target: PathBuf, job: &Job) -> AppResult<FileSink> {
        if job.is_cancelled() {
            return Err(AppError::new(ErrorKind::Cancelled, "export cancelled"));
        }
        let part = part_path(&target)?;
        // Recorded first: an app exit while the file is being created still removes it.
        job.set_part_path(Some(part.clone()));
        let open = part.clone();
        let file = tokio::task::spawn_blocking(move || {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&open)
                .map_err(|e| io_err("could not create the file", e))
        })
        .await
        .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
        let file = match file {
            Ok(file) => file,
            Err(e) => {
                job.set_part_path(None);
                return Err(e);
            }
        };
        let (tx, rx) = mpsc::channel(CHUNK_QUEUE);
        let failure = Arc::new(Mutex::new(None));
        let shared = failure.clone();
        let writer = tokio::task::spawn_blocking(move || {
            run_writer(file, rx, &part, &target, &shared)
        });
        Ok(FileSink {
            tx,
            writer,
            failure,
        })
    }

    /// Queues `chunk` (waits while [`CHUNK_QUEUE`] chunks are pending). A failed writer
    /// thread is reported here as `Io` (possibly one call after the failing write).
    pub async fn write(&self, chunk: Vec<u8>) -> AppResult<()> {
        if self.tx.send(Cmd::Chunk(chunk)).await.is_ok() {
            return Ok(());
        }
        Err(self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_else(writer_gone))
    }

    /// Writes what is queued, flushes, syncs and renames the part file to the chosen
    /// name; returns the bytes written. On error the part file is removed.
    pub async fn commit(self) -> AppResult<u64> {
        let FileSink { tx, writer, .. } = self;
        // A closed channel means the writer already failed: its error comes from `writer`.
        let _ = tx.send(Cmd::Commit).await;
        drop(tx);
        writer
            .await
            .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?
    }

    /// Stops writing and waits until the part file is removed.
    pub async fn abort(self) {
        let FileSink { tx, writer, .. } = self;
        drop(tx);
        let _ = writer.await;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::transfer::jobs::{JobKind, Transfers};

    /// The file names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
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
        sink.write(b"a,b\r\n".to_vec()).await.unwrap();
        sink.write(b"1,2\r\n".to_vec()).await.unwrap();
        assert!(!target.exists(), "nothing under the chosen name before commit");
        assert_eq!(sink.commit().await.unwrap(), 10);
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "a,b\r\n1,2\r\n");
        assert_eq!(names(dir.path()), vec!["out.csv"]);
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

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"[\n".to_vec()).await.unwrap();
        drop(sink);
        tokio::time::timeout(Duration::from_secs(10), async {
            while !names(dir.path()).is_empty() {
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
    }

    #[tokio::test]
    async fn existing_target_is_replaced_only_at_commit() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("out.sql");
        std::fs::write(&target, "old").unwrap();
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"new".to_vec()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        sink.abort().await;
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(names(dir.path()), vec!["out.sql"]);

        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(b"new".to_vec()).await.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        sink.commit().await.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(names(dir.path()), vec!["out.sql"]);
    }

    #[tokio::test]
    async fn writer_error_surfaces_as_io() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("exports");
        std::fs::create_dir(&dir).unwrap();
        let target = dir.join("out.csv");
        let t = Transfers::new();
        let job = t.begin("w", JobKind::Export).unwrap();
        let sink = FileSink::create(target.clone(), &job).await.unwrap();
        sink.write(vec![b'x'; CHUNK_BYTES]).await.unwrap();
        // The folder disappears while the export runs.
        std::fs::remove_dir_all(&dir).unwrap();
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
}
