//! Owner-only files and folders in the app data directory.
//!
//! On Unix, a file the app creates there is 0600 and a folder 0700 from the moment it
//! exists: the mode is given to the `open` / `mkdir` call, never set afterwards, so there
//! is no window in which another user could open it. At startup, `secure_data_dir` takes
//! group and other permissions away from the data directory and its small files, whatever
//! created them (an earlier version, the webview, a script). A symbolic link is never
//! followed to change a mode or to write: its target is not the app's to change. Every
//! mode the app tightens goes through `restrict_mode`, which changes it through a
//! descriptor opened with `O_NOFOLLOW` (`fchmod`), never by name (#440).
//!
//! Elsewhere (Windows) file modes do not exist and the user profile's ACLs already keep
//! the data directory private: these helpers only create the files and folders, and
//! tightening is a no-op.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

pub(crate) use crate::store::create_private_dir_all;

/// Files of the data directory tightened at startup. `app.db` is not listed:
/// `ConnectionStore::open` makes it private itself.
pub const PRIVATE_FILES: &[&str] = &["settings.json", "known_hosts", "updates.json"];

/// Creates `path` for writing, owner-only (0600) on Unix. Fails when anything already
/// exists there, a symbolic link included (dangling or not): `create_new` is
/// `O_CREAT | O_EXCL`, which never follows a link.
pub(crate) fn create_new_private_file(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// [`create_new_private_file`] opened for reading too (a part file the app later reads back
/// through the same handle). On Windows, where 0600 means nothing and the folder's ACL may
/// let another user in, the handle shares read and write but not delete: while it is open
/// the name can be neither deleted nor renamed (so nobody can put a link there for a tool
/// that opens it by name); close it before the app renames or removes the file itself.
pub(crate) fn create_new_private_rw(path: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        o.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    o.open(path)
}

/// [`restrict_mode`] on an open handle (`fchmod`): takes away every mode bit outside `keep`.
/// A no-op where file modes do not exist (Windows).
#[cfg(unix)]
pub(crate) fn restrict_open_file(file: &File, keep: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.metadata()?.permissions().mode() & 0o7777;
    if mode & keep == mode {
        return Ok(());
    }
    file.set_permissions(fs::Permissions::from_mode(mode & keep))
}

#[cfg(not(unix))]
pub(crate) fn restrict_open_file(_file: &File, _keep: u32) -> io::Result<()> {
    Ok(())
}

/// Makes sure `path` is a regular file before a writer that opens it by name (and would
/// follow a link, or create a readable-by-all file) appends to it: a missing file is
/// created empty and owner-only; a symbolic link or anything else than a file is refused.
pub(crate) fn ensure_regular_file(path: &Path) -> io::Result<()> {
    match create_new_private_file(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(path)?.is_file() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{}: not a regular file, refusing to write through it", path.display()),
                ))
            }
        }
        Err(e) => Err(e),
    }
}

/// Flushes the entries of `dir` to disk, so that a file renamed into it survives a crash.
/// Best effort: some file systems refuse to sync a folder, and the rename has already
/// happened. A no-op where a folder cannot be opened as a file (Windows).
pub(crate) fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Takes the group and other permissions away from `path` (a file or a folder), keeping
/// the owner's: tightens, never loosens. Nothing to do when it is missing or already
/// private. A symbolic link is left as it is and reported as an error.
fn tighten(path: &Path) -> io::Result<()> {
    match restrict_mode(path, 0o7700) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Takes away from `path` (a regular file or a folder) every mode bit outside `keep`:
/// tightens, never loosens. The mode is changed through a descriptor (`fchmod`) opened
/// with `O_NOFOLLOW`, never by name: a symbolic link at `path`, there from the start or
/// swapped in after a check, is refused (an error that names no path) and its target is
/// left as it is. Anything else than a file or a folder (a FIFO, a device) is refused
/// too. A missing `path` is a `NotFound` error. A no-op where file modes do not exist
/// (Windows).
#[cfg(unix)]
pub(crate) fn restrict_mode(path: &Path, keep: u32) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let link = || io::Error::new(io::ErrorKind::InvalidInput, "a symbolic link, left as it is");
    let other = || {
        io::Error::new(io::ErrorKind::InvalidInput, "not a regular file or a folder, left as it is")
    };
    // Checked first so that nothing else than a file or a folder is ever opened (opening
    // a device can have effects); the descriptor is checked again below.
    let kind = fs::symlink_metadata(path)?.file_type();
    if kind.is_symlink() {
        return Err(link());
    }
    if !kind.is_file() && !kind.is_dir() {
        return Err(other());
    }
    let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    if kind.is_dir() {
        flags |= libc::O_DIRECTORY;
    }
    let open = |read: bool| {
        let mut o = OpenOptions::new();
        o.read(read).write(!read).custom_flags(flags);
        o.open(path)
    };
    // Read access is enough for fchmod; a file its owner may only write is opened for
    // writing (no O_TRUNC: nothing changes in it).
    let file = match open(true) {
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied && kind.is_file() => open(false),
        r => r,
    }
    .map_err(|e| if e.raw_os_error() == Some(libc::ELOOP) { link() } else { e })?;
    let meta = file.metadata()?;
    if !meta.is_file() && !meta.is_dir() {
        return Err(other());
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode & keep == mode {
        return Ok(());
    }
    file.set_permissions(fs::Permissions::from_mode(mode & keep))
}

#[cfg(not(unix))]
pub(crate) fn restrict_mode(_path: &Path, _keep: u32) -> io::Result<()> {
    Ok(())
}

/// At startup, before anything opens the data: creates `dir` owner-only when it is
/// missing, then tightens it and its `PRIVATE_FILES`. Never fails: what could not be done
/// comes back as messages for the log, and the app runs with the modes it found.
pub fn secure_data_dir(dir: &Path) -> Vec<String> {
    if let Err(e) = create_private_dir_all(dir) {
        return vec![format!("{}: {e}", dir.display())];
    }
    std::iter::once(dir.to_path_buf())
        .chain(PRIVATE_FILES.iter().map(|f| dir.join(f)))
        .filter_map(|p| tighten(&p).err().map(|e| format!("{}: {e}", p.display())))
        .collect()
}

// Unix only (Linux and macOS): file modes and symbolic links. Elsewhere these helpers set
// no mode, as the module comment says.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn chmod(p: &Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn a_missing_data_dir_is_created_owner_only() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("share").join("app");
        assert!(secure_data_dir(&dir).is_empty());
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(dir.parent().unwrap()), 0o700);
    }

    #[test]
    fn a_loose_data_dir_and_its_files_are_tightened() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("app");
        fs::create_dir(&dir).unwrap();
        chmod(&dir, 0o775);
        for f in PRIVATE_FILES {
            fs::write(dir.join(f), "x").unwrap();
            chmod(&dir.join(f), 0o664);
        }
        let other = dir.join("other.txt");
        fs::write(&other, "x").unwrap();
        chmod(&other, 0o644);
        assert!(secure_data_dir(&dir).is_empty());
        assert_eq!(mode(&dir), 0o700);
        for f in PRIVATE_FILES {
            assert_eq!(mode(&dir.join(f)), 0o600, "{f}");
        }
        assert_eq!(mode(&other), 0o644, "only the listed files");
        // Tightening never loosens: owner bits are kept as they are.
        chmod(&dir.join("settings.json"), 0o444);
        assert!(secure_data_dir(&dir).is_empty());
        assert_eq!(mode(&dir.join("settings.json")), 0o400);
    }

    #[test]
    fn a_symlink_is_never_followed_to_change_a_mode() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("app");
        fs::create_dir(&dir).unwrap();
        let target = tmp.path().join("dotfiles-settings.json");
        fs::write(&target, "{}").unwrap();
        chmod(&target, 0o644);
        symlink(&target, dir.join("settings.json")).unwrap();
        let problems = secure_data_dir(&dir);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("settings.json") && problems[0].contains("symbolic link"));
        assert_eq!(mode(&target), 0o644);
        assert!(fs::symlink_metadata(dir.join("settings.json")).unwrap().is_symlink());
    }

    /// A file in a second temp dir: what a planted link would point to, outside the app's.
    fn outside_file(outside: &Path, mode: u32) -> std::path::PathBuf {
        let target = outside.join("victim");
        fs::write(&target, "x").unwrap();
        chmod(&target, mode);
        target
    }

    fn assert_refused_link(e: io::Error, at: &Path, target: &Path) {
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{e}");
        let msg = e.to_string();
        assert!(msg.contains("symbolic link"), "{msg}");
        assert!(!msg.contains(&*at.to_string_lossy()) && !msg.contains(&*target.to_string_lossy()));
    }

    #[test]
    fn restrict_mode_refuses_a_symlink_and_leaves_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside_file(outside.path(), 0o644);
        let link = tmp.path().join("settings.json");
        symlink(&target, &link).unwrap();
        assert_refused_link(restrict_mode(&link, 0o7700).unwrap_err(), &link, &target);
        assert_eq!(mode(&target), 0o644);
        // A link to a folder is refused too.
        let dir_target = outside.path().join("d");
        fs::create_dir(&dir_target).unwrap();
        chmod(&dir_target, 0o755);
        let dir_link = tmp.path().join("dl");
        symlink(&dir_target, &dir_link).unwrap();
        assert_refused_link(restrict_mode(&dir_link, 0o7700).unwrap_err(), &dir_link, &dir_target);
        assert_eq!(mode(&dir_target), 0o755);
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    }

    /// The store opens through a linked app.db (see store's
    /// `a_symlinked_app_db_opens_and_works_and_its_target_keeps_its_mode`): no error, no chmod.
    #[test]
    fn make_file_private_skips_a_symlink_and_leaves_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside_file(outside.path(), 0o644);
        let link = tmp.path().join("app.db");
        symlink(&target, &link).unwrap();
        crate::store::make_file_private(&link).unwrap();
        assert_eq!(mode(&target), 0o644);
    }

    #[test]
    fn restrict_mode_sets_the_mode_of_a_file_and_a_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f");
        fs::write(&f, "x").unwrap();
        chmod(&f, 0o664);
        restrict_mode(&f, 0o7700).unwrap();
        assert_eq!(mode(&f), 0o600);
        chmod(&f, 0o755);
        restrict_mode(&f, 0o600).unwrap();
        assert_eq!(mode(&f), 0o600);
        let d = tmp.path().join("d");
        fs::create_dir(&d).unwrap();
        chmod(&d, 0o775);
        restrict_mode(&d, 0o7700).unwrap();
        assert_eq!(mode(&d), 0o700);
        assert_eq!(
            restrict_mode(&tmp.path().join("missing"), 0o7700).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    /// The part of a source file before its first test module: what ships.
    fn shipped(source: &str) -> &str {
        let cut = ["#[cfg(test)]", "#[cfg(all(test"]
            .iter()
            .filter_map(|m| source.find(m))
            .min()
            .unwrap_or(source.len());
        &source[..cut]
    }

    /// A mode is changed only through a descriptor opened without following a link
    /// (`restrict_mode`): no path-based chmod in the app's code, which would follow a link
    /// swapped in between a check and the call (#440).
    #[test]
    fn modes_change_only_through_a_descriptor() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root.clone()];
        let mut scanned = 0;
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    if path.file_name().is_some_and(|n| n != "tests") {
                        stack.push(path);
                    }
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("tests.rs") {
                    continue;
                }
                let source = fs::read_to_string(&path).unwrap();
                let code = shipped(&source);
                scanned += 1;
                for path_based in [
                    concat!("fs::set_", "permissions("),
                    concat!("libc::", "chmod("),
                    concat!("libc::", "lchmod("),
                ] {
                    assert!(!code.contains(path_based), "{}: {path_based}", path.display());
                }
                if path != root.join("private_fs.rs") {
                    let any = concat!("set_", "permissions(");
                    assert!(!code.contains(any), "{}: {any} outside private_fs.rs", path.display());
                }
            }
        }
        assert!(scanned > 50, "{scanned}");
    }

    #[test]
    fn new_private_files_are_owner_only_and_never_created_through_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("f");
        create_new_private_file(&p).unwrap();
        assert_eq!(mode(&p), 0o600);
        assert_eq!(
            create_new_private_file(&p).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        let target = tmp.path().join("target");
        let link = tmp.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(create_new_private_file(&link).is_err());
        assert!(ensure_regular_file(&link).is_err());
        assert!(!target.exists(), "nothing created where the dangling link points");
        // An existing regular file is accepted as it is.
        ensure_regular_file(&p).unwrap();
        let fresh = tmp.path().join("fresh");
        ensure_regular_file(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o600);
        assert!(ensure_regular_file(tmp.path()).is_err(), "a folder is refused");
    }
}
