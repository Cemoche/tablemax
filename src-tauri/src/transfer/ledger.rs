//! The part ledger (#984): where the part files of running transfers are recorded, so a
//! crash or a kill of the app does not leave them behind for good.
//!
//! A transfer writes a hidden, owner-only `.<name>.<tag>.tablemax-part` next to the chosen
//! file (`transfer::file`). `Transfers::shutdown` removes them at a normal quit; a crash does
//! not. So, once a part exists, its job's [`PartPaths`](super::jobs::PartPaths) writes one
//! small owner-only record in `<app data>/parts/` (0700): `<pid>-<16 hex>.json`, holding the
//! part's path and identity (Unix: device and inode; Windows: volume serial and file index).
//! The record goes when the part is moved, removed, or swept at exit.
//!
//! At start, before any transfer can run, [`PartLedger::sweep`] reads every record whose
//! process is gone (an id that runs, this process's own excepted, is another instance: its
//! records are kept) and removes the part only when its name still is a regular file (a link
//! is never followed nor removed) of this user (Unix), named like a part file, with the
//! recorded identity. The record goes in every case. Nothing else is looked at: no folder
//! is scanned, nothing is removed by pattern.
//!
//! What it does not cover: a crash between a part's creation and its record (a few
//! microseconds), a path that is not valid UTF-8 (not recorded), a part whose process id was
//! reused by a running program (kept until that program ends and the app starts again), and
//! `file::write_whole` (a diagram image written in one call, never registered on a job).

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::private_fs;

/// The folder of the ledger in the app data folder.
pub const LEDGER_DIR: &str = "parts";
/// The suffix of every part file (`file::part_path`).
pub const PART_SUFFIX: &str = ".tablemax-part";
const RECORD_SUFFIX: &str = ".json";
/// Records are a few hundred bytes; a larger file is not one.
const MAX_RECORD_BYTES: u64 = 16 * 1024;
const VERSION: u32 = 1;

/// A file's identity: device and inode (Unix), volume serial and file index (Windows).
pub type Identity = (u64, u64);

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Record {
    version: u32,
    path: String,
    id: Identity,
}

/// The identity of an open file.
pub fn identity_of(file: &File) -> Option<Identity> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = file.metadata().ok()?;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        super::file::file_id(file).map(|(volume, index)| (u64::from(volume), index))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = file;
        None
    }
}

/// The identity of the file at `path` when it is a regular file of this user (never
/// following a link).
fn identity_at(path: &Path) -> Option<Identity> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        (m.uid() == me).then_some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE,
        };
        let named = fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .ok()?;
        identity_of(&named)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

fn is_part_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with('.') && n.ends_with(PART_SUFFIX))
}

/// The process id a record's file name starts with.
fn pid_of(name: &str) -> Option<u32> {
    let stem = name.strip_suffix(RECORD_SUFFIX)?;
    let (pid, tag) = stem.split_once('-')?;
    (tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit())).then_some(())?;
    pid.parse().ok()
}

fn read_record(path: &Path) -> Option<Record> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.file_type().is_file() || m.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut text = String::new();
    File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let record: Record = serde_json::from_str(&text).ok()?;
    (record.version == VERSION).then_some(record)
}

/// What a sweep did (tests, diagnostics).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Part files removed.
    pub removed: usize,
    /// Records of running instances, kept.
    pub kept: usize,
    /// Records dropped without removing anything (the part is gone, moved, replaced, a link,
    /// not this user's, or the record is unreadable).
    pub dropped: usize,
}

/// The ledger folder of this app.
#[derive(Debug, Clone)]
pub struct PartLedger {
    dir: PathBuf,
    pid: u32,
}

impl PartLedger {
    /// Makes `dir` (owner-only) and returns the ledger of this process. Blocking.
    pub fn open(dir: PathBuf) -> std::io::Result<PartLedger> {
        private_fs::create_private_dir_all(&dir)?;
        private_fs::restrict_mode(&dir, 0o700)?;
        Ok(PartLedger {
            dir,
            pid: std::process::id(),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Records the part at `part`, held open as `file`. Returns the record's path, or `None`
    /// when it could not be written (best effort: the transfer goes on). Blocking.
    pub fn record(&self, part: &Path, file: &File) -> Option<PathBuf> {
        let path = part.to_str()?.to_string();
        let id = identity_of(file)?;
        let body = serde_json::to_vec(&Record {
            version: VERSION,
            path,
            id,
        })
        .ok()?;
        let tag = uuid::Uuid::new_v4().simple().to_string();
        let at = self.dir.join(format!("{}-{}{RECORD_SUFFIX}", self.pid, &tag[..16]));
        let written = private_fs::create_new_private_file(&at).and_then(|mut f| f.write_all(&body));
        match written {
            Ok(()) => Some(at),
            Err(_) => {
                let _ = fs::remove_file(&at);
                None
            }
        }
    }

    /// Removes a record (its part was moved or removed). Blocking.
    pub fn forget(record: &Path) {
        let _ = fs::remove_file(record);
    }

    /// At start: the parts of processes that are gone are removed (see the module docs),
    /// and their records. `alive` says whether a process id runs. Blocking.
    pub fn sweep(&self, alive: &dyn Fn(u32) -> bool) -> Swept {
        let mut swept = Swept::default();
        let Ok(entries) = fs::read_dir(&self.dir) else { return swept };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(pid_of) else { continue };
            if pid != self.pid && alive(pid) {
                swept.kept += 1;
                continue;
            }
            let record = entry.path();
            match read_record(&record) {
                Some(r) => {
                    let part = PathBuf::from(&r.path);
                    if part.is_absolute() && is_part_name(&part) && identity_at(&part) == Some(r.id) {
                        // A link is removed, never followed; `identity_at` already refused one.
                        if fs::remove_file(&part).is_ok() {
                            swept.removed += 1;
                        } else {
                            swept.dropped += 1;
                        }
                    } else {
                        swept.dropped += 1;
                    }
                }
                None => swept.dropped += 1,
            }
            Self::forget(&record);
        }
        swept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GONE: u32 = 4_294_967_290;

    fn ledger(root: &Path) -> PartLedger {
        PartLedger::open(root.join("data").join(LEDGER_DIR)).unwrap()
    }

    fn records(l: &PartLedger) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(l.dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// A part file in `dir` as a transfer makes it, recorded by `l`.
    fn part(l: &PartLedger, dir: &Path, name: &str) -> (PathBuf, PathBuf) {
        let path = dir.join(format!(".{name}.0123abcd{PART_SUFFIX}"));
        let file = private_fs::create_new_private_rw(&path).unwrap();
        let record = l.record(&path, &file).unwrap();
        (path, record)
    }

    /// A record written as another (gone or running) process would have.
    fn as_process(record: &Path, pid: u32) -> PathBuf {
        let name = record.file_name().unwrap().to_str().unwrap();
        let (_, rest) = name.split_once('-').unwrap();
        let moved = record.with_file_name(format!("{pid}-{rest}"));
        fs::rename(record, &moved).unwrap();
        moved
    }

    /// The ledger folder is owner-only; a record is `<pid>-<16 hex>.json`, owner-only,
    /// holding the path and identity; `forget` removes it.
    #[test]
    fn records_are_private_and_named_by_process() {
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        let (path, record) = part(&l, tmp.path(), "shop.sql");
        let name = record.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(pid_of(&name), Some(std::process::id()));
        let r = read_record(&record).unwrap();
        assert_eq!(PathBuf::from(&r.path), path);
        assert_eq!(Some(r.id), identity_at(&path));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(l.dir()), 0o700);
            assert_eq!(mode(&record), 0o600);
        }
        PartLedger::forget(&record);
        assert!(records(&l).is_empty());
    }

    /// A part left by a process that is gone is removed with its record; a running
    /// instance's part and record are kept.
    #[test]
    fn sweep_removes_parts_of_gone_processes_only() {
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        let (left, record) = part(&l, tmp.path(), "left.dump");
        as_process(&record, GONE);
        let (running, record) = part(&l, tmp.path(), "running.dump");
        let running_record = as_process(&record, 77);
        let swept = l.sweep(&|pid| pid == 77);
        assert_eq!(swept, Swept { removed: 1, kept: 1, dropped: 0 });
        assert!(!left.exists());
        assert!(running.exists());
        assert_eq!(records(&l), vec![running_record.file_name().unwrap().to_str().unwrap()]);
    }

    /// A record of this very process id (an earlier instance whose id came back) is not a
    /// running instance: it is swept.
    #[test]
    fn own_process_id_is_swept() {
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        let (left, _) = part(&l, tmp.path(), "own.sql");
        assert_eq!(l.sweep(&|_| true).removed, 1);
        assert!(!left.exists());
        assert!(records(&l).is_empty());
    }

    /// Nothing but the recorded file: a name now holding another file (a new inode), a
    /// link to a file, or nothing, is left alone; the record goes.
    #[test]
    fn sweep_never_removes_another_file() {
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        // Replaced by another file under the same name.
        let (replaced, record) = part(&l, tmp.path(), "a.sql");
        as_process(&record, GONE);
        fs::rename(&replaced, tmp.path().join("moved")).unwrap();
        fs::write(&replaced, "the user's").unwrap();
        // Already gone.
        let (gone, record) = part(&l, tmp.path(), "b.sql");
        as_process(&record, GONE);
        fs::remove_file(&gone).unwrap();
        #[cfg(unix)]
        let (link, victim) = {
            let (link, record) = part(&l, tmp.path(), "c.sql");
            as_process(&record, GONE);
            let victim = tmp.path().join("victim");
            fs::rename(&link, &victim).unwrap();
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            (link, victim)
        };
        let swept = l.sweep(&|_| false);
        assert_eq!(swept.removed, 0);
        assert_eq!(fs::read_to_string(&replaced).unwrap(), "the user's");
        assert!(tmp.path().join("moved").exists());
        #[cfg(unix)]
        {
            assert!(fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert!(victim.exists());
        }
        assert!(records(&l).is_empty());
    }

    /// A record naming a file that is not a part file, or a relative path, removes nothing;
    /// an unreadable record of a gone process is dropped; a file that is no record is left.
    #[test]
    fn sweep_only_removes_part_files() {
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        let precious = tmp.path().join("precious.db");
        let file = private_fs::create_new_private_rw(&precious).unwrap();
        let record = l.record(&precious, &file).unwrap();
        as_process(&record, GONE);
        fs::write(l.dir().join(format!("{GONE}-0123456789abcdef.json")), "{not json").unwrap();
        fs::write(l.dir().join("notes.txt"), "kept").unwrap();
        let swept = l.sweep(&|_| false);
        assert_eq!(swept, Swept { removed: 0, kept: 0, dropped: 2 });
        assert!(precious.exists());
        assert_eq!(records(&l), vec!["notes.txt"]);
    }

    /// Through the jobs: a part reserved by a job is recorded; moved (commit) or removed
    /// (drop, abort, exit) its record goes; left by a crash (the process gone, nothing
    /// removed), the next start removes it.
    #[tokio::test]
    async fn jobs_record_their_parts_and_a_crash_is_swept() {
        use crate::transfer::file::{FileSink, PartFile};
        use crate::transfer::jobs::{JobKind, Transfers};
        let tmp = tempfile::tempdir().unwrap();
        let l = ledger(tmp.path());
        let t = Transfers::new();
        t.set_ledger(l.clone());
        let job = t.begin("w", JobKind::Backup).unwrap();

        let part = PartFile::reserve(&tmp.path().join("a.dump"), &job).unwrap();
        assert_eq!(records(&l).len(), 1);
        part.commit().await.unwrap();
        assert!(records(&l).is_empty());
        assert!(tmp.path().join("a.dump").exists());

        let part = PartFile::reserve(&tmp.path().join("b.dump"), &job).unwrap();
        let gz = part.sibling(&job).unwrap();
        assert_eq!(records(&l).len(), 2);
        drop(gz);
        drop(part);
        assert!(records(&l).is_empty());

        let sink = FileSink::create(tmp.path().join("c.csv"), &job).await.unwrap();
        assert_eq!(records(&l).len(), 1);
        sink.abort().await;
        assert!(records(&l).is_empty());

        let sink = FileSink::create(tmp.path().join("d.csv"), &job).await.unwrap();
        sink.write(b"x".to_vec()).await.unwrap();
        sink.commit().await.unwrap();
        assert!(records(&l).is_empty());

        // An exit removes the part and its record (Windows: a part still held open cannot be
        // removed then; its record stays for the next start, and its drop removes it).
        let left = PartFile::reserve(&tmp.path().join("e.dump"), &job).unwrap();
        let path = left.path().to_path_buf();
        t.shutdown();
        if cfg!(windows) {
            assert!(path.exists());
            assert_eq!(records(&l).len(), 1);
        } else {
            assert!(!path.exists());
            assert!(records(&l).is_empty());
        }
        drop(left);
        assert!(!path.exists());
        // A record whose part is already gone is dropped by the next sweep.
        l.sweep(&|_| false);
        assert!(records(&l).is_empty());

        // A crash: nothing runs the drop or the exit. (Not on Windows: there the leaked
        // handle, which shares no delete, would keep the file; a crashed process holds none.
        // The sweep itself is checked on every system by the tests above.)
        if cfg!(windows) {
            return;
        }
        let t = Transfers::new();
        t.set_ledger(l.clone());
        let job = t.begin("w", JobKind::Export).unwrap();
        let left = PartFile::reserve(&tmp.path().join("f.dump"), &job).unwrap();
        let path = left.path().to_path_buf();
        std::mem::forget(left);
        let record = l.dir().join(&records(&l)[0]);
        as_process(&record, GONE);
        // The next start: another process id.
        let next = PartLedger::open(l.dir().to_path_buf()).unwrap();
        assert_eq!(next.sweep(&|_| false).removed, 1);
        assert!(!path.exists());
        assert!(records(&l).is_empty());
    }

    #[test]
    fn record_names_are_checked() {
        assert_eq!(pid_of("12-0123456789abcdef.json"), Some(12));
        for bad in ["12-0123.json", "x-0123456789abcdef.json", "12-0123456789abcdef.txt", "12-0123456789abcdeg.json"] {
            assert_eq!(pid_of(bad), None, "{bad}");
        }
    }
}
