//! Owner-only files and folders in the app data directory.
//!
//! On Unix, a file the app creates there is 0600 and a folder 0700 from the moment it
//! exists: the mode is given to the `open` / `mkdir` call, never set afterwards, so there
//! is no window in which another user could open it. At startup, `secure_data_dir` takes
//! group and other permissions away from the data directory and its small files, whatever
//! created them (an earlier version, the webview, a script). A symbolic link is never
//! followed to change a mode or to write: its target is not the app's to change.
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
#[cfg(unix)]
fn tighten(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a symbolic link, left as it is",
        ));
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return Ok(());
    }
    // Checked, then changed by name: a link swapped in between would be followed, which
    // takes write access to the folder, the owner's alone once the data directory is
    // private (`secure_data_dir` tightens it before its files).
    fs::set_permissions(path, fs::Permissions::from_mode(mode & !0o077))
}

#[cfg(not(unix))]
fn tighten(_path: &Path) -> io::Result<()> {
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
