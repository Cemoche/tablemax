//! Saved queries: one `.sql` file per query in `<queries dir>/<connection id>/`.
//! Names come from the user, so they are validated hard: a name can never address a
//! path outside its connection's folder. Folders and files are owner-only on Unix
//! (0700 / 0600).

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::error::{AppError, AppResult, ErrorKind};
use crate::store::create_private_dir_all;

const EXT: &str = "sql";
const MAX_NAME_CHARS: usize = 120;
/// ext4, APFS and most other file systems cap a file name at 255 bytes: `<name>.sql`
/// must fit, whatever the characters (120 CJK or emoji characters do not).
const MAX_FILE_NAME_BYTES: usize = 255;
/// Prefix of a connection's folder moved aside while the connection is deleted (never a
/// connection id: those hold no `.`).
const PARKED_PREFIX: &str = ".deleting-";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    pub name: String,
    /// Milliseconds since the Unix epoch.
    pub modified_at: i64,
    pub size: u64,
}

fn io_err(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Io, format!("saved queries: {e}"))
}

/// An error on a query file's own path: a name the file system finds too long
/// (ENAMETOOLONG: an eCryptfs home caps names at 143 bytes) is the name's fault.
fn fs_err(e: std::io::Error) -> AppError {
    if e.kind() == std::io::ErrorKind::InvalidFilename {
        invalid_name()
    } else {
        io_err(e)
    }
}

fn invalid_name() -> AppError {
    AppError::new(ErrorKind::Invalid, "invalid query name")
}

fn not_found(name: &str) -> AppError {
    AppError::new(ErrorKind::NotFound, format!("saved query {name} not found"))
}

const RESERVED: [&str; 6] = ["con", "prn", "aux", "nul", "conin$", "conout$"];

fn is_reserved(name: &str) -> bool {
    // Windows reserves the device names with any extension ("con.sql" included) and
    // ignores the spaces ending the stem ("nul .x"); COM and LPT take a digit 0-9 or a
    // superscript 1-3.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let stem = stem.to_lowercase();
    if RESERVED.contains(&stem.as_str()) {
        return true;
    }
    ["com", "lpt"].iter().any(|p| {
        stem.strip_prefix(p).is_some_and(|d| {
            let mut c = d.chars();
            matches!(
                (c.next(), c.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    })
}

pub fn validate_name(name: &str) -> AppResult<()> {
    let n = name.chars().count();
    let bad_char = |c: char| {
        c.is_control()
            || matches!(
                c,
                '/' | '\\' | '\0' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
    };
    if n == 0
        || n > MAX_NAME_CHARS
        || name.len() + 1 + EXT.len() > MAX_FILE_NAME_BYTES
        || name.contains("..")
        || name.chars().any(bad_char)
        || name.ends_with(' ')
        || name.ends_with('.')
        || name.starts_with(' ')
        || is_reserved(name)
    {
        return Err(invalid_name());
    }
    Ok(())
}

/// A connection id is a plain folder name: ids are UUIDs, nothing else is accepted.
fn validate_connection_id(id: &str) -> AppResult<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AppError::new(ErrorKind::Invalid, "invalid connection id"));
    }
    Ok(())
}

fn conn_dir(base: &Path, connection_id: &str) -> AppResult<PathBuf> {
    validate_connection_id(connection_id)?;
    Ok(base.join(connection_id))
}

fn file_path(base: &Path, connection_id: &str, name: &str) -> AppResult<PathBuf> {
    validate_name(name)?;
    Ok(conn_dir(base, connection_id)?.join(format!("{name}.{EXT}")))
}

/// Refuses anything but a plain file (a symlink planted in the folder is not followed).
fn plain_file(path: &Path, name: &str) -> AppResult<fs::Metadata> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Ok(m),
        Ok(_) => Err(invalid_name()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(not_found(name)),
        Err(e) => Err(fs_err(e)),
    }
}

fn mtime_ms(m: &fs::Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn list(base: &Path, connection_id: &str) -> AppResult<Vec<SavedQuery>> {
    let dir = conn_dir(base, connection_id)?;
    let rd = match fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io_err(e)),
    };
    let mut out = Vec::new();
    for entry in rd {
        let entry = entry.map_err(io_err)?;
        let Ok(file_name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(name) = file_name.strip_suffix(&format!(".{EXT}")) else {
            continue;
        };
        if validate_name(name).is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        out.push(SavedQuery {
            name: name.to_string(),
            modified_at: mtime_ms(&meta),
            size: meta.len(),
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

pub fn read(base: &Path, connection_id: &str, name: &str) -> AppResult<String> {
    let path = file_path(base, connection_id, name)?;
    plain_file(&path, name)?;
    fs::read_to_string(&path).map_err(fs_err)
}

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes to a temporary file in the same folder, then renames it over the target, so
/// a crash never leaves a half-written query.
pub fn write(base: &Path, connection_id: &str, name: &str, sql: &str) -> AppResult<()> {
    let path = file_path(base, connection_id, name)?;
    if fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file()) {
        return Err(invalid_name());
    }
    let dir = conn_dir(base, connection_id)?;
    create_private_dir_all(&dir).map_err(io_err)?;
    let tmp = dir.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut o = fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&tmp)?;
        f.write_all(sql.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, &path)
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(fs_err(e));
    }
    Ok(())
}

/// True when both paths designate the very same file (device + inode on Unix; the
/// canonical paths elsewhere).
fn is_same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
    }
}

pub fn rename(base: &Path, connection_id: &str, from: &str, to: &str) -> AppResult<()> {
    let src = file_path(base, connection_id, from)?;
    let dst = file_path(base, connection_id, to)?;
    plain_file(&src, from)?;
    // Refuse to overwrite another file. A case-only rename onto the same file (a
    // case-insensitive filesystem) is fine; on a case-sensitive one `a` and `A` are
    // different files and the check applies.
    let same_file = is_same_file(&src, &dst);
    if fs::symlink_metadata(&dst).is_ok() && !same_file {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "a query with that name already exists",
        ));
    }
    fs::rename(&src, &dst).map_err(fs_err)
}

pub fn delete(base: &Path, connection_id: &str, name: &str) -> AppResult<()> {
    let path = file_path(base, connection_id, name)?;
    plain_file(&path, name)?;
    fs::remove_file(&path).map_err(fs_err)
}

fn remove_dir_if_any(dir: &Path) -> AppResult<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// A connection's folder moved aside while its connection is being deleted: put back
/// ([`Parked::restore`]) when the connection is still saved afterwards, removed
/// ([`Parked::remove`]) when it is gone. A folder left aside by a delete the app did not
/// live to finish is dealt with at the next start ([`recover_parked`]).
#[derive(Debug)]
pub struct Parked {
    home: PathBuf,
    aside: PathBuf,
}

/// Moves a connection's folder aside (one rename in the same folder, so the queries are
/// never half gone), before its connection is deleted. `None` when it has no folder. A
/// folder already aside (an earlier delete that did not finish) is never dropped: merged
/// back into the folder first, or taken over when there is no folder.
pub fn park_connection_dir(base: &Path, connection_id: &str) -> AppResult<Option<Parked>> {
    let parked = Parked {
        home: conn_dir(base, connection_id)?,
        aside: base.join(format!("{PARKED_PREFIX}{connection_id}")),
    };
    let home = fs::symlink_metadata(&parked.home).is_ok();
    let aside = fs::symlink_metadata(&parked.aside).is_ok();
    match (home, aside) {
        (false, false) => return Ok(None),
        (false, true) => return Ok(Some(parked)),
        (true, true) => merge_into(&parked.aside, &parked.home)?,
        (true, false) => {}
    }
    fs::rename(&parked.home, &parked.aside).map_err(io_err)?;
    Ok(Some(parked))
}

impl Parked {
    /// The connection is still saved: its queries go back (merged with any saved since,
    /// nothing overwritten).
    pub fn restore(self) -> AppResult<()> {
        merge_into(&self.aside, &self.home)
    }

    /// The connection is gone: so are its queries.
    pub fn remove(self) -> AppResult<()> {
        remove_dir_if_any(&self.aside)
    }
}

/// Moves every entry of `from` into `into` (a plain rename when `into` is missing), never
/// overwriting: a taken name gets a free `<stem> (recovered N)` variant. Leftover
/// temporary files are dropped. `from` is removed once everything moved.
fn merge_into(from: &Path, into: &Path) -> AppResult<()> {
    if fs::symlink_metadata(into).is_err() {
        return fs::rename(from, into).map_err(io_err);
    }
    for entry in fs::read_dir(from).map_err(io_err)? {
        let entry = entry.map_err(io_err)?;
        let Ok(name) = entry.file_name().into_string() else {
            return Err(io_err(format!("unexpected file in {}", from.display())));
        };
        if name.starts_with(".tmp-") {
            continue;
        }
        let target = free_name(into, &name)
            .ok_or_else(|| io_err(format!("no free name for {name} in {}", into.display())))?;
        fs::rename(entry.path(), into.join(target)).map_err(io_err)?;
    }
    remove_dir_if_any(from)
}

/// `name` when it is free in `dir`, else the first free `<stem> (recovered)`,
/// `<stem> (recovered 2)`… For a query the stem is shortened until the name is valid.
fn free_name(dir: &Path, name: &str) -> Option<String> {
    let taken = |n: &str| fs::symlink_metadata(dir.join(n)).is_ok();
    if !taken(name) {
        return Some(name.to_string());
    }
    let ext = format!(".{EXT}");
    let (stem, ext, query) = match name.strip_suffix(&ext) {
        Some(stem) => (stem, ext.as_str(), true),
        None => (name, "", false),
    };
    for n in 1..1000 {
        let suffix = if n == 1 {
            " (recovered)".to_string()
        } else {
            format!(" (recovered {n})")
        };
        let mut stem = stem.to_string();
        let candidate = loop {
            let candidate = format!("{stem}{suffix}");
            if !query || validate_name(&candidate).is_ok() {
                break Some(candidate);
            }
            if stem.pop().is_none() {
                break None;
            }
        };
        if let Some(candidate) = candidate.map(|c| format!("{c}{ext}"))
            && !taken(&candidate)
        {
            return Some(candidate);
        }
    }
    None
}

/// Startup pass, before any command: a folder moved aside by a connection delete the app
/// did not live to finish goes back to its connection when `saved` says it still exists
/// (merged, nothing overwritten), and is removed when it is gone. When `saved` fails, the
/// folder stays aside until a later start. Returns what could not be done, for the log.
pub fn recover_parked(base: &Path, saved: impl Fn(&str) -> AppResult<bool>) -> Vec<String> {
    let rd = match fs::read_dir(base) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => return vec![format!("{}: {e}", base.display())],
    };
    let mut problems = Vec::new();
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(id) = name.strip_prefix(PARKED_PREFIX) else {
            continue;
        };
        if validate_connection_id(id).is_err() {
            continue;
        }
        let parked = Parked {
            home: base.join(id),
            aside: entry.path(),
        };
        let done = match saved(id) {
            Ok(true) => parked.restore(),
            Ok(false) => parked.remove(),
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            problems.push(format!("{}: {}", entry.path().display(), e.message));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_too_long_for_the_file_system_is_invalid() {
        // ENAMETOOLONG: an eCryptfs home caps names at 143 bytes, below our own cap.
        let e = fs_err(std::io::Error::from(std::io::ErrorKind::InvalidFilename));
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "invalid query name")
        );
        // The errno itself (36 on Linux, 63 on macOS), as the file system gives it. Unix
        // only: Windows reports a name too long with a code of its own.
        #[cfg(unix)]
        assert_eq!(
            fs_err(std::io::Error::from_raw_os_error(libc::ENAMETOOLONG)).kind,
            ErrorKind::Invalid
        );
        let e = fs_err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert_eq!(e.kind, ErrorKind::Io);
    }
}
