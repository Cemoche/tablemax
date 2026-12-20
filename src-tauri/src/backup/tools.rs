//! Dump tools (Task 2 of the backup plan): where `pg_dump`, `mysqldump` and `mariadb-dump`
//! are looked for, how their versions are read and cached, and which one backs up a server.
//!
//! - Order of the search: the folders the user added ([`ToolSource::Folder`]), then the
//!   absolute entries of the app's `PATH` ([`ToolSource::Path`]), then the known install
//!   places of the platform ([`ToolSource::Known`], [`known_dir_patterns`]). The same file
//!   reached twice (a link, a folder listed twice) is one tool, kept at its first place.
//! - A file is a tool when [`eligible`]: a regular file, executable and writable by its owner
//!   only (Unix), a `.exe` (Windows), never Debian's `pg_wrapper` (it picks a version itself).
//! - Its version is its `--version` output, read by a probe the caller gives (the real one is
//!   a bounded child run with a cleared environment), cached by (canonical path, size,
//!   modification time).
//! - [`choose`] picks the tool for a server (rules of the plan's Global Constraints).
//!
//! No path ever comes from the webview: tools are named by [`tool_id`], folders are added from
//! a dialog opened by Rust and removed by index.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use super::{
    DumpTool, Flavor, MissingTool, Platform, ServerVersion, ToolKind, ToolSource, Version,
};
use crate::driver::DriverKind;
use crate::error::{AppError, AppResult, ErrorKind};

/// Refusal of a folder that holds no dump tool.
pub const NO_TOOL_IN_FOLDER: &str = "no pg_dump, mysqldump or mariadb-dump in this folder";
/// Refusal of a requested tool that cannot back up the server.
pub const TOOL_NOT_USABLE: &str = "this dump tool cannot back up this server";
/// The oldest `pg_dump` used. One constant for the tool choice and for the arguments
/// (`args.rs` refuses an older one): `gssencmode=disable` needs 12.
pub use super::args::PG_DUMP_MIN_MAJOR;
/// Version of the folders file (`backup-tools.json`).
const FOLDERS_FILE_VERSION: u32 = 1;

// ---------------------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------------------

/// The version at the start of `text`: `major[.minor[.patch]]`, each part digits, anything
/// after the digits ignored (`16.4 (Debian…)`, `17beta1`, `8.0.36-2ubuntu3`). None when
/// `text` does not start with a digit.
fn leading_version(text: &str) -> Option<Version> {
    let mut parts = [0u32; 3];
    let mut rest = text;
    for (i, part) in parts.iter_mut().enumerate() {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            if i == 0 {
                return None;
            }
            break;
        }
        *part = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        match rest.strip_prefix('.') {
            Some(r) if r.starts_with(|c: char| c.is_ascii_digit()) => rest = r,
            _ => break,
        }
    }
    Some(Version {
        major: parts[0],
        minor: parts[1],
        patch: parts[2],
    })
}

fn contains_mariadb(text: &str) -> bool {
    text.to_ascii_lowercase().contains("mariadb")
}

/// A server's version from the text it reports (PostgreSQL `SHOW server_version`, MySQL /
/// MariaDB `SELECT VERSION()`). The family is read in the text: a MySQL connection that
/// reaches MariaDB (`11.4.2-MariaDB-ubu2404`, or `5.5.5-10.11.6-MariaDB` through the
/// replication prefix) is MariaDB whatever its `kind`. Another engine is `Invalid`.
pub fn parse_server(kind: DriverKind, text: &str) -> AppResult<ServerVersion> {
    let invalid = || {
        AppError::new(
            ErrorKind::Invalid,
            "the server's version could not be read for a backup",
        )
    };
    let trimmed = text.trim();
    let (flavor, number) = match kind {
        DriverKind::Postgres => (Flavor::Postgres, trimmed),
        DriverKind::MySql | DriverKind::MariaDb if contains_mariadb(trimmed) => {
            // MariaDB 10 announced itself as `5.5.5-10.x` to old MySQL clients.
            (
                Flavor::Mariadb,
                trimmed.strip_prefix("5.5.5-").unwrap_or(trimmed),
            )
        }
        DriverKind::MySql | DriverKind::MariaDb => (Flavor::Mysql, trimmed),
        _ => return Err(invalid()),
    };
    let version = leading_version(number).ok_or_else(invalid)?;
    Ok(ServerVersion {
        flavor,
        version,
        text: trimmed.to_string(),
    })
}

/// The program named at the start of a `--version` line, without folders or `.exe`
/// (`mysqldump` prints the path it was started by on some systems).
fn program_name(head: &str) -> String {
    let name = head.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let lower = name.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

/// What a tool's `--version` output says: which program, which family, which version.
/// None for anything else.
///
/// - `pg_dump (PostgreSQL) 16.2 (Ubuntu 16.2-1ubuntu4)`, `pg_dump (PostgreSQL) 17beta1`
/// - `mysqldump  Ver 8.4.3 for Linux on x86_64 (MySQL Community Server - GPL)`
/// - `mysqldump  Ver 10.19 Distrib 10.11.7-MariaDB, for debian-linux-gnu (x86_64)`
/// - `mariadb-dump from 11.4.2-MariaDB, client 10.19 for debian-linux-gnu (x86_64)`
pub fn parse_tool_version(output: &str) -> Option<(ToolKind, Flavor, Version)> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    if let Some((head, rest)) = line.split_once("(PostgreSQL)") {
        if program_name(head) != "pg_dump" {
            return None;
        }
        return Some((
            ToolKind::PgDump,
            Flavor::Postgres,
            leading_version(rest.trim())?,
        ));
    }
    // `<name>  Ver <client> Distrib <server>, …` or `<name> from <server>, client …`.
    let (head, rest) = if let Some(i) = line.find(" Ver ") {
        (&line[..i], &line[i..])
    } else if let Some(i) = line.find(" from ") {
        (&line[..i], &line[i..])
    } else {
        return None;
    };
    let kind = match program_name(head).as_str() {
        "mysqldump" => ToolKind::MysqlDump,
        "mariadb-dump" => ToolKind::MariadbDump,
        _ => return None,
    };
    let after = |marker: &str| {
        rest.find(marker)
            .and_then(|i| leading_version(rest[i + marker.len()..].trim_start()))
    };
    if contains_mariadb(rest) {
        let version = after(" Distrib ").or_else(|| after(" from "))?;
        return Some((kind, Flavor::Mariadb, version));
    }
    if kind == ToolKind::MariadbDump {
        // A `mariadb-dump` that does not say MariaDB is not one we know.
        return None;
    }
    Some((kind, Flavor::Mysql, after(" Ver ")?))
}

// ---------------------------------------------------------------------------------------
// Where tools are looked for
// ---------------------------------------------------------------------------------------

/// The file names looked for in each folder.
pub fn tool_names(p: Platform) -> &'static [(&'static str, ToolKind)] {
    match p {
        Platform::Windows => &[
            ("pg_dump.exe", ToolKind::PgDump),
            ("mysqldump.exe", ToolKind::MysqlDump),
            ("mariadb-dump.exe", ToolKind::MariadbDump),
        ],
        Platform::Linux | Platform::MacOs => &[
            ("pg_dump", ToolKind::PgDump),
            ("mysqldump", ToolKind::MysqlDump),
            ("mariadb-dump", ToolKind::MariadbDump),
        ],
    }
}

/// The known install places of a platform (spec §4 and §9), in search order. Folders are
/// separated by `/`; a `*` in a part stands for a version (`postgresql@*`), expanded from the
/// folder's entries, newest first. A pattern that starts with `%NAME%` (Windows) starts at
/// that environment variable; the others start at the root of the file system.
pub fn known_dir_patterns(p: Platform) -> &'static [&'static str] {
    match p {
        Platform::Linux => &[
            "/usr/lib/postgresql/*/bin",
            "/usr/pgsql-*/bin",
            "/usr/local/pgsql/bin",
            "/usr/local/bin",
            "/usr/bin",
        ],
        Platform::MacOs => &[
            "/opt/homebrew/opt/libpq/bin",
            "/opt/homebrew/opt/postgresql@*/bin",
            "/opt/homebrew/opt/mysql-client/bin",
            "/opt/homebrew/opt/mysql-client@*/bin",
            "/opt/homebrew/bin",
            "/usr/local/opt/libpq/bin",
            "/usr/local/opt/postgresql@*/bin",
            "/usr/local/opt/mysql-client/bin",
            "/usr/local/opt/mysql-client@*/bin",
            "/usr/local/bin",
            "/Applications/Postgres.app/Contents/Versions/*/bin",
            "/Library/PostgreSQL/*/bin",
            "/usr/local/mysql/bin",
        ],
        Platform::Windows => &[
            "%ProgramFiles%/PostgreSQL/*/bin",
            "%ProgramFiles%/MySQL/MySQL Server */bin",
            "%ProgramFiles%/MariaDB */bin",
            "%ProgramFiles(x86)%/PostgreSQL/*/bin",
            "%ProgramFiles(x86)%/MySQL/MySQL Server */bin",
            "%ProgramFiles(x86)%/MariaDB */bin",
        ],
    }
}

/// The environment variable a pattern starts at (`%ProgramFiles%/…` → `ProgramFiles`).
fn pattern_variable(pattern: &str) -> Option<(&str, &str)> {
    let rest = pattern.strip_prefix('%')?;
    let (name, tail) = rest.split_once('%')?;
    Some((name, tail))
}

/// The entries of `dir` whose name matches `part` (one `*`), newest version first, then by
/// name. A folder that cannot be read gives none.
fn expand_star(dir: &Path, part: &str) -> Vec<PathBuf> {
    let Some((prefix, suffix)) = part.split_once('*') else {
        return vec![dir.join(part)];
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(Option<Version>, String)> = entries
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| {
            name.len() >= prefix.len() + suffix.len()
                && name.starts_with(prefix)
                && name.ends_with(suffix)
        })
        .map(|name| {
            let middle = &name[prefix.len()..name.len() - suffix.len()];
            (leading_version(middle), name)
        })
        .collect();
    // Newest first; names without a version (`latest`) after, by name.
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().map(|(_, name)| dir.join(name)).collect()
}

/// The folders a pattern names, `*`s expanded.
fn expand_pattern(start: PathBuf, tail: &str) -> Vec<PathBuf> {
    let mut dirs = vec![start];
    for part in tail.split('/').filter(|s| !s.is_empty()) {
        dirs = dirs.iter().flat_map(|d| expand_star(d, part)).collect();
    }
    dirs
}

/// Every folder to search, in order, with where it comes from: the added `folders`, the
/// absolute entries of `path_var` (relative ones are ignored: they would depend on the app's
/// current folder), then the known places of `p` under `root` (`/` in the app, a fake tree in
/// tests) or under the variable a Windows pattern names (read through `env`). A folder listed
/// twice is kept at its first place. Reads folders: call it off the async runtime.
pub fn candidate_dirs(
    p: Platform,
    root: &Path,
    folders: &[PathBuf],
    path_var: Option<&OsStr>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<(PathBuf, ToolSource)> {
    let mut out: Vec<(PathBuf, ToolSource)> = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |dir: PathBuf, source: ToolSource, out: &mut Vec<(PathBuf, ToolSource)>| {
        if seen.insert(dir.clone()) {
            out.push((dir, source));
        }
    };
    for f in folders.iter().filter(|f| f.is_absolute()) {
        push(f.clone(), ToolSource::Folder, &mut out);
    }
    if let Some(path_var) = path_var {
        for dir in std::env::split_paths(path_var).filter(|d| d.is_absolute()) {
            push(dir, ToolSource::Path, &mut out);
        }
    }
    for pattern in known_dir_patterns(p) {
        let (start, tail) = match pattern_variable(pattern) {
            Some((name, tail)) => match env(name).map(PathBuf::from) {
                Some(base) if base.is_absolute() => (base, tail),
                _ => continue,
            },
            None => (root.to_path_buf(), *pattern),
        };
        for dir in expand_pattern(start, tail) {
            push(dir, ToolSource::Known, &mut out);
        }
    }
    out
}

// ---------------------------------------------------------------------------------------
// Which files are tools
// ---------------------------------------------------------------------------------------

/// A file TableMax may run as a dump tool: a regular file (links followed), executable and
/// not writable by its group or others (Unix), a `.exe` (Windows: never a `.bat` / `.cmd`,
/// run through `cmd.exe`), and not Debian's `pg_wrapper` (`/usr/bin/pg_dump` is a link to
/// it: it picks a version by itself, so the real `pg_dump`s it hides are used instead).
pub fn eligible(path: &Path, p: Platform) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if p == Platform::Windows
        && !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 || mode & 0o022 != 0 {
            return false;
        }
    }
    match std::fs::canonicalize(path) {
        Ok(canonical) => canonical.file_name() != Some(OsStr::new("pg_wrapper")),
        Err(_) => false,
    }
}

/// The opaque id of a tool: the first 16 hex digits of the SHA-256 of its canonical path.
/// Stable for a file, and does not show the path.
pub fn tool_id(canonical: &Path) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    Sha256::digest(canonical.as_os_str().as_encoded_bytes())
        .iter()
        .take(8)
        .fold(String::with_capacity(16), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

// ---------------------------------------------------------------------------------------
// The registry: added folders, version cache, last scan
// ---------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct FoldersFile {
    version: u32,
    folders: Vec<PathBuf>,
}

/// What the version cache is keyed by: a file replaced or upgraded in place is probed again.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    canonical: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

/// A file found by the search, before its version is read.
struct Found {
    path: PathBuf,
    kind: ToolKind,
    source: ToolSource,
    key: CacheKey,
}

#[derive(Default)]
struct Inner {
    folders: Vec<PathBuf>,
    /// `--version` read by a probe that answered: what it said (None: not a tool we know).
    cache: HashMap<CacheKey, Option<(ToolKind, Flavor, Version)>>,
    /// The tools of the last full scan; None before the first one.
    last: Option<Vec<DumpTool>>,
}

/// The "Backup tools" state of the app: the folders the user added (kept in
/// `backup-tools.json`), the versions already read, and the tools of the last scan.
/// `new`, `add_folder` and `remove_folder` read or write a small file: call them where
/// blocking is allowed (setup, `spawn_blocking`).
pub struct ToolRegistry {
    file: PathBuf,
    inner: Mutex<Inner>,
}

impl ToolRegistry {
    /// Loads the added folders from `folders_file`. A missing, unreadable or unknown file
    /// gives no folder (and is replaced at the next change).
    pub fn new(folders_file: PathBuf) -> Self {
        let folders = crate::settings::read_small_file(&folders_file)
            .and_then(|bytes| serde_json::from_slice::<FoldersFile>(&bytes).ok())
            .filter(|f| f.version == FOLDERS_FILE_VERSION)
            .map(|f| f.folders.into_iter().filter(|d| d.is_absolute()).collect())
            .unwrap_or_default();
        ToolRegistry {
            file: folders_file,
            inner: Mutex::new(Inner {
                folders,
                ..Inner::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The folders the user added, in order.
    pub fn folders(&self) -> Vec<PathBuf> {
        self.lock().folders.clone()
    }

    fn save(&self, folders: &[PathBuf]) -> AppResult<()> {
        let bytes = serde_json::to_vec_pretty(&FoldersFile {
            version: FOLDERS_FILE_VERSION,
            folders: folders.to_vec(),
        })
        .map_err(|_| AppError::new(ErrorKind::Invalid, "this folder name cannot be saved"))?;
        crate::settings::write_small_file(&self.file, &bytes).map_err(|e| {
            AppError::new(
                ErrorKind::Io,
                format!("the backup tool folders could not be saved: {e}"),
            )
        })
    }

    /// Adds `dir` (picked in a dialog) when `found` (a scan that included it) holds a tool of
    /// that folder; a folder already added is left as it is.
    pub fn add_folder(&self, dir: PathBuf, found: &[DumpTool]) -> AppResult<()> {
        if !dir.is_absolute() || dir.to_str().is_none() {
            return Err(AppError::new(ErrorKind::Invalid, NO_TOOL_IN_FOLDER));
        }
        if !found
            .iter()
            .any(|t| Path::new(&t.path).parent() == Some(dir.as_path()))
        {
            return Err(AppError::new(ErrorKind::Invalid, NO_TOOL_IN_FOLDER));
        }
        let mut inner = self.lock();
        if inner.folders.contains(&dir) {
            return Ok(());
        }
        let mut folders = inner.folders.clone();
        folders.push(dir);
        self.save(&folders)?;
        inner.folders = folders;
        Ok(())
    }

    /// Removes the added folder at `index` (`NotFound` when there is none).
    pub fn remove_folder(&self, index: usize) -> AppResult<()> {
        let mut inner = self.lock();
        if index >= inner.folders.len() {
            return Err(AppError::new(
                ErrorKind::NotFound,
                "this backup tool folder is no longer in the list",
            ));
        }
        let mut folders = inner.folders.clone();
        folders.remove(index);
        self.save(&folders)?;
        inner.folders = folders;
        Ok(())
    }

    /// Searches every folder ([`candidate_dirs`] with the added folders), reads the version
    /// of each tool found through `probe` (only for files not seen before in the same state)
    /// and keeps the result as the last scan. Files are read in `spawn_blocking`; a tool whose
    /// probe fails or whose output is not a known version is left out.
    pub async fn scan<P, F>(
        &self,
        p: Platform,
        root: &Path,
        path_var: Option<&OsStr>,
        env: &(dyn Fn(&str) -> Option<String> + Sync),
        probe: P,
    ) -> Vec<DumpTool>
    where
        P: Fn(PathBuf) -> F,
        F: Future<Output = AppResult<String>>,
    {
        // `env` is read here, so the blocking search owns all it needs.
        let vars: HashMap<String, Option<String>> = known_dir_patterns(p)
            .iter()
            .filter_map(|pattern| pattern_variable(pattern))
            .map(|(name, _)| (name.to_string(), env(name)))
            .collect();
        let folders = self.folders();
        let root = root.to_path_buf();
        let path_var = path_var.map(OsStr::to_os_string);
        let found = tokio::task::spawn_blocking(move || {
            let env = |name: &str| vars.get(name).cloned().flatten();
            find_files(p, &root, &folders, path_var.as_deref(), &env)
        })
        .await
        .unwrap_or_default();
        let tools = self.identify(found, probe).await;
        self.lock().last = Some(tools.clone());
        tools
    }

    /// The tools of `dir` alone (a folder picked in the dialog, before it is added), as a
    /// scan would list them with [`ToolSource::Folder`]. The last scan is left as it is.
    pub async fn scan_folder<P, F>(&self, p: Platform, dir: &Path, probe: P) -> Vec<DumpTool>
    where
        P: Fn(PathBuf) -> F,
        F: Future<Output = AppResult<String>>,
    {
        let dir = dir.to_path_buf();
        let found = tokio::task::spawn_blocking(move || {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            files_in(p, &dir, ToolSource::Folder, &mut seen, &mut out);
            out
        })
        .await
        .unwrap_or_default();
        self.identify(found, probe).await
    }

    /// The tools of the last full scan, None before the first one.
    pub fn last_scan(&self) -> Option<Vec<DumpTool>> {
        self.lock().last.clone()
    }

    /// The version of each found file (cached), as tools; the others left out.
    async fn identify<P, F>(&self, found: Vec<Found>, probe: P) -> Vec<DumpTool>
    where
        P: Fn(PathBuf) -> F,
        F: Future<Output = AppResult<String>>,
    {
        let mut tools = Vec::new();
        for f in found {
            let cached = self.lock().cache.get(&f.key).copied();
            let parsed = match cached {
                Some(parsed) => parsed,
                None => match probe(f.path.clone()).await {
                    Ok(output) => {
                        let parsed = parse_tool_version(&output);
                        self.lock().cache.insert(f.key.clone(), parsed);
                        parsed
                    }
                    // Not cached: a probe that timed out may answer next time.
                    Err(_) => continue,
                },
            };
            let Some((_, flavor, version)) = parsed else {
                continue;
            };
            // A file named `pg_dump` must be PostgreSQL's, a `mysqldump` MySQL's or MariaDB's.
            if (f.kind == ToolKind::PgDump) != (flavor == Flavor::Postgres) {
                continue;
            }
            tools.push(DumpTool {
                id: tool_id(&f.key.canonical),
                kind: f.kind,
                flavor,
                version: version.to_string(),
                path: f.path.to_string_lossy().into_owned(),
                source: f.source,
            });
        }
        tools
    }

    /// A tool of the last scan, by its id.
    pub fn find(&self, id: &str) -> Option<DumpTool> {
        self.lock()
            .last
            .iter()
            .flatten()
            .find(|t| t.id == id)
            .cloned()
    }
}

/// The eligible tool files of every candidate folder, one per canonical path (its first
/// place wins). Blocking.
fn find_files(
    p: Platform,
    root: &Path,
    folders: &[PathBuf],
    path_var: Option<&OsStr>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<Found> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (dir, source) in candidate_dirs(p, root, folders, path_var, env) {
        files_in(p, &dir, source, &mut seen, &mut out);
    }
    out
}

/// The eligible tool files of one folder not in `seen` yet. Blocking.
fn files_in(
    p: Platform,
    dir: &Path,
    source: ToolSource,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<Found>,
) {
    for (name, kind) in tool_names(p) {
        let path = dir.join(name);
        if !eligible(&path, p) {
            continue;
        }
        let (Ok(canonical), Ok(meta)) = (std::fs::canonicalize(&path), std::fs::metadata(&path))
        else {
            continue;
        };
        if !seen.insert(canonical.clone()) {
            continue;
        }
        out.push(Found {
            path,
            kind: *kind,
            source,
            key: CacheKey {
                canonical,
                size: meta.len(),
                modified: meta.modified().ok(),
            },
        });
    }
}

// ---------------------------------------------------------------------------------------
// Choice
// ---------------------------------------------------------------------------------------

/// The tool picked for a server, or the tool that is missing.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Picked {
        tool: DumpTool,
        /// The other usable tools, in the order of the rule.
        alternatives: Vec<DumpTool>,
        warnings: Vec<String>,
    },
    Missing(MissingTool),
}

/// A tool's version as a number (its `version` text).
pub fn tool_version(t: &DumpTool) -> Option<Version> {
    leading_version(&t.version)
}

fn family_name(f: Flavor) -> &'static str {
    match f {
        Flavor::Postgres => "PostgreSQL",
        Flavor::Mysql => "MySQL",
        Flavor::Mariadb => "MariaDB",
    }
}

/// `mariadb-dump 11.4.10`: the tool's name and version, as warnings name it.
pub(crate) fn tool_label(t: &DumpTool) -> String {
    let name = match t.kind {
        ToolKind::PgDump => "pg_dump",
        ToolKind::MysqlDump => "mysqldump",
        ToolKind::MariadbDump => "mariadb-dump",
    };
    format!("{name} {}", t.version)
}

/// Sort key of a usable tool: group (0 best), then version parts, lower first.
type RankKey = (u8, i64, i64, i64);

/// Every tool that can back up `server`, best first, each with its warning.
fn usable(server: &ServerVersion, tools: &[DumpTool]) -> Vec<(DumpTool, Option<String>)> {
    let sv = server.version;
    let mut ranked: Vec<(RankKey, DumpTool, Option<String>)> = Vec::new();
    for t in tools {
        let Some(v) = tool_version(t) else { continue };
        let (major, minor, patch) = (i64::from(v.major), i64::from(v.minor), i64::from(v.patch));
        match server.flavor {
            Flavor::Postgres => {
                if t.flavor != Flavor::Postgres || v.major < PG_DUMP_MIN_MAJOR || v.major < sv.major
                {
                    continue;
                }
                // Smallest major, then newest minor.
                ranked.push(((0, major, -minor, -patch), t.clone(), None));
            }
            Flavor::Mysql | Flavor::Mariadb => {
                if t.flavor == Flavor::Postgres {
                    continue;
                }
                let series = (v.major, v.minor);
                let server_series = (sv.major, sv.minor);
                let entry = if t.flavor != server.flavor {
                    (
                        (3, -major, -minor, -patch),
                        Some(format!(
                            "{} is from {} on a {} server",
                            tool_label(t),
                            family_name(t.flavor),
                            family_name(server.flavor)
                        )),
                    )
                } else if series == server_series {
                    ((0, 0, 0, -patch), None)
                } else if series > server_series {
                    ((1, major, minor, -patch), None)
                } else {
                    (
                        (2, -major, -minor, -patch),
                        Some(format!(
                            "{} is older than the server ({})",
                            tool_label(t),
                            sv
                        )),
                    )
                };
                ranked.push((entry.0, t.clone(), entry.1));
            }
        }
    }
    // Stable: equal tools keep the search order.
    ranked.sort_by_key(|(key, _, _)| *key);
    ranked.into_iter().map(|(_, t, w)| (t, w)).collect()
}

/// Why a requested tool is refused: the reason when the data tells it (a `pg_dump` older than
/// the minimum), else the generic refusal.
fn refusal(tools: &[DumpTool], wanted: &str) -> AppError {
    let old_pg_dump = tools.iter().find(|t| t.id == wanted).filter(|t| {
        t.kind == ToolKind::PgDump && tool_version(t).is_some_and(|v| v.major < PG_DUMP_MIN_MAJOR)
    });
    match old_pg_dump {
        Some(t) => AppError::new(
            ErrorKind::Invalid,
            format!(
                "{TOOL_NOT_USABLE}: {} is too old, pg_dump {PG_DUMP_MIN_MAJOR} or later is needed",
                tool_label(t)
            ),
        ),
        None => AppError::new(ErrorKind::Invalid, TOOL_NOT_USABLE),
    }
}

/// Picks the dump tool for `server` among `tools` (the rule of the plan's Global
/// Constraints): PostgreSQL — a `pg_dump` ≥ 12 (`PG_DUMP_MIN_MAJOR`) and ≥ the server's major, the smallest such
/// major, then the newest minor; MySQL / MariaDB — the server's family: same series, else
/// the smallest newer series, else the newest older one (warning), else the other family
/// (warning). `wanted` (a tool id from the window) must be one of the usable tools
/// (`Invalid` otherwise). No usable tool: `Missing`.
pub fn choose(
    server: &ServerVersion,
    tools: &[DumpTool],
    wanted: Option<&str>,
) -> AppResult<Choice> {
    let mut ranked = usable(server, tools);
    if ranked.is_empty() {
        if let Some(id) = wanted {
            return Err(refusal(tools, id));
        }
        let sv = server.version;
        let (kind, min_version) = match server.flavor {
            Flavor::Postgres => (
                ToolKind::PgDump,
                sv.major.max(PG_DUMP_MIN_MAJOR).to_string(),
            ),
            Flavor::Mysql => (ToolKind::MysqlDump, format!("{}.{}", sv.major, sv.minor)),
            Flavor::Mariadb => (ToolKind::MariadbDump, format!("{}.{}", sv.major, sv.minor)),
        };
        return Ok(Choice::Missing(MissingTool {
            kind,
            min_version,
            server_version: sv.to_string(),
        }));
    }
    let index = match wanted {
        None => 0,
        Some(id) => ranked
            .iter()
            .position(|(t, _)| t.id == id)
            .ok_or_else(|| refusal(tools, id))?,
    };
    let (tool, warning) = ranked.remove(index);
    Ok(Choice::Picked {
        tool,
        alternatives: ranked.into_iter().map(|(t, _)| t).collect(),
        warnings: warning.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Component;
    #[cfg(unix)]
    use std::sync::Arc;
    #[cfg(unix)]
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// True when `path` has no `..`.
    fn plain(path: &Path) -> bool {
        !path.components().any(|c| matches!(c, Component::ParentDir))
    }

    fn v(major: u32, minor: u32, patch: u32) -> Version {
        Version {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn parses_tool_versions() {
        let cases = [
            (
                "pg_dump (PostgreSQL) 16.2 (Ubuntu 16.2-1ubuntu4)\n",
                (ToolKind::PgDump, Flavor::Postgres, v(16, 2, 0)),
            ),
            (
                "pg_dump (PostgreSQL) 17beta1",
                (ToolKind::PgDump, Flavor::Postgres, v(17, 0, 0)),
            ),
            (
                "mysqldump  Ver 8.4.3 for Linux on x86_64 (MySQL Community Server - GPL)",
                (ToolKind::MysqlDump, Flavor::Mysql, v(8, 4, 3)),
            ),
            (
                "mysqldump  Ver 8.0.36-2ubuntu3 for Linux on x86_64 ((Ubuntu))",
                (ToolKind::MysqlDump, Flavor::Mysql, v(8, 0, 36)),
            ),
            (
                "mysqldump  Ver 10.19 Distrib 10.11.7-MariaDB, for debian-linux-gnu (x86_64)",
                (ToolKind::MysqlDump, Flavor::Mariadb, v(10, 11, 7)),
            ),
            (
                "mariadb-dump from 11.4.2-MariaDB, client 10.19 for debian-linux-gnu (x86_64)",
                (ToolKind::MariadbDump, Flavor::Mariadb, v(11, 4, 2)),
            ),
            (
                "mariadb-dump  Ver 10.19 Distrib 10.11.6-MariaDB, for debian-linux-gnu (x86_64)",
                (ToolKind::MariadbDump, Flavor::Mariadb, v(10, 11, 6)),
            ),
            (
                r"C:\Program Files\MySQL\MySQL Server 8.4\bin\mysqldump.exe  Ver 8.4.3 for Win64 on x86_64 (MySQL Community Server - GPL)",
                (ToolKind::MysqlDump, Flavor::Mysql, v(8, 4, 3)),
            ),
        ];
        for (output, expected) in cases {
            assert_eq!(parse_tool_version(output), Some(expected), "{output}");
        }
        for unknown in [
            "",
            "psql (PostgreSQL) 16.2",
            "mysql  Ver 8.4.3 for Linux",
            "Usage: pg_dump [OPTION]... [DBNAME]",
            "mariadb-dump  Ver 8.0.1 for Linux",
            "pg_dump (PostgreSQL) beta",
        ] {
            assert_eq!(parse_tool_version(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn parses_server_versions() {
        let s = |kind, text| parse_server(kind, text).unwrap();
        let pg = s(DriverKind::Postgres, "16.4 (Debian 16.4-1.pgdg120+1)");
        assert_eq!((pg.flavor, pg.version), (Flavor::Postgres, v(16, 4, 0)));
        assert_eq!(pg.text, "16.4 (Debian 16.4-1.pgdg120+1)");
        assert_eq!(s(DriverKind::Postgres, "9.6.24").version, v(9, 6, 24));
        assert_eq!(s(DriverKind::Postgres, "17beta1").version, v(17, 0, 0));
        let my = s(DriverKind::MySql, "8.4.3");
        assert_eq!((my.flavor, my.version), (Flavor::Mysql, v(8, 4, 3)));
        // The family comes from the text, not from the connection kind.
        let maria = s(DriverKind::MySql, "11.4.2-MariaDB-ubu2404");
        assert_eq!(
            (maria.flavor, maria.version),
            (Flavor::Mariadb, v(11, 4, 2))
        );
        let old = s(DriverKind::MariaDb, "5.5.5-10.11.6-MariaDB");
        assert_eq!((old.flavor, old.version), (Flavor::Mariadb, v(10, 11, 6)));
        let mysql_on_maria_kind = s(DriverKind::MariaDb, "8.0.36");
        assert_eq!(mysql_on_maria_kind.flavor, Flavor::Mysql);
        for (kind, text) in [
            (DriverKind::Postgres, ""),
            (DriverKind::MySql, "unknown"),
            (DriverKind::Sqlite, "3.45.0"),
            (DriverKind::MongoDb, "7.0.2"),
        ] {
            let e = parse_server(kind, text).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{text}");
        }
    }

    fn tool(id: &str, kind: ToolKind, flavor: Flavor, version: &str) -> DumpTool {
        DumpTool {
            id: id.into(),
            kind,
            flavor,
            version: version.into(),
            path: format!("/opt/{id}/bin/tool"),
            source: ToolSource::Known,
        }
    }

    fn pg(id: &str, version: &str) -> DumpTool {
        tool(id, ToolKind::PgDump, Flavor::Postgres, version)
    }

    fn server(flavor: Flavor, version: Version) -> ServerVersion {
        ServerVersion {
            flavor,
            version,
            text: version.to_string(),
        }
    }

    fn picked(c: Choice) -> (String, Vec<String>, Vec<String>) {
        match c {
            Choice::Picked {
                tool,
                alternatives,
                warnings,
            } => (
                tool.id,
                alternatives.into_iter().map(|t| t.id).collect(),
                warnings,
            ),
            Choice::Missing(m) => panic!("missing: {m:?}"),
        }
    }

    #[test]
    fn choose_pg_smallest_major_at_least_server() {
        let tools = [pg("p17", "17.0"), pg("p14", "14.11"), pg("p16", "16.2")];
        let (id, alts, warnings) =
            picked(choose(&server(Flavor::Postgres, v(16, 4, 0)), &tools, None).unwrap());
        assert_eq!(
            (id.as_str(), alts, warnings),
            ("p16", vec!["p17".into()], vec![])
        );
        let (id, alts, _) =
            picked(choose(&server(Flavor::Postgres, v(15, 2, 0)), &tools, None).unwrap());
        assert_eq!((id.as_str(), alts), ("p16", vec!["p17".to_string()]));
        // Same major: the newest minor first.
        let tools = [pg("a", "16.2"), pg("b", "16.10"), pg("c", "16.4")];
        let (id, alts, _) =
            picked(choose(&server(Flavor::Postgres, v(16, 0, 0)), &tools, None).unwrap());
        assert_eq!(
            (id.as_str(), alts),
            ("b", vec!["c".to_string(), "a".into()])
        );
        // MySQL tools never back up PostgreSQL.
        let tools = [tool("m", ToolKind::MysqlDump, Flavor::Mysql, "16.0")];
        assert!(matches!(
            choose(&server(Flavor::Postgres, v(16, 0, 0)), &tools, None).unwrap(),
            Choice::Missing(_)
        ));
    }

    #[test]
    fn choose_pg_refuses_older() {
        let c = choose(
            &server(Flavor::Postgres, v(16, 4, 0)),
            &[pg("p14", "14.11")],
            None,
        )
        .unwrap();
        assert_eq!(
            c,
            Choice::Missing(MissingTool {
                kind: ToolKind::PgDump,
                min_version: "16".into(),
                server_version: "16.4".into(),
            })
        );
    }

    #[test]
    fn choose_pg_minimum_twelve() {
        // A pg_dump before 12 is never used, even for an old server: the arguments refuse it.
        assert_eq!(PG_DUMP_MIN_MAJOR, super::super::args::PG_DUMP_MIN_MAJOR);
        let s96 = server(Flavor::Postgres, v(9, 6, 24));
        match choose(&s96, &[pg("p96", "9.6.24")], None).unwrap() {
            Choice::Missing(m) => assert_eq!(m.min_version, "12"),
            other => panic!("{other:?}"),
        }
        let (id, _, _) =
            picked(choose(&s96, &[pg("p96", "9.6.24"), pg("p12", "12.1")], None).unwrap());
        assert_eq!(id, "p12");
    }

    #[test]
    fn pg_dump_before_12_is_not_chosen_and_refused_with_the_reason() {
        let s16 = server(Flavor::Postgres, v(16, 4, 0));
        let old = [pg("p10", "10.23"), pg("p11", "11.22")];
        assert!(matches!(
            choose(&s16, &old, None).unwrap(),
            Choice::Missing(_)
        ));
        // An old server: 11 is not offered next to a 16 either.
        let s11 = server(Flavor::Postgres, v(11, 2, 0));
        let (id, alts, _) =
            picked(choose(&s11, &[old[1].clone(), pg("p16", "16.2")], None).unwrap());
        assert_eq!((id.as_str(), alts), ("p16", vec![]));
        // Asked for by id: refused, and the message says why.
        for wanted in ["p10", "p11"] {
            let err = choose(&s16, &old, Some(wanted)).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert!(
                err.message.contains("pg_dump 12 or later is needed"),
                "{}",
                err.message
            );
        }
        let err = choose(&s11, &[old[1].clone(), pg("p16", "16.2")], Some("p11")).unwrap_err();
        assert!(err.message.contains("12 or later"), "{}", err.message);
        // Another reason keeps the generic text.
        let err = choose(&s16, &[pg("p14", "14.1")], Some("p14")).unwrap_err();
        assert_eq!(err.message, TOOL_NOT_USABLE);
    }

    fn my(id: &str, version: &str) -> DumpTool {
        tool(id, ToolKind::MysqlDump, Flavor::Mysql, version)
    }

    fn maria(id: &str, version: &str) -> DumpTool {
        tool(id, ToolKind::MariadbDump, Flavor::Mariadb, version)
    }

    #[test]
    fn choose_mysql_same_series_then_newer_then_older_with_warning() {
        let s = server(Flavor::Mysql, v(8, 0, 36));
        let all = [
            my("57", "5.7.44"),
            my("84", "8.4.3"),
            my("80", "8.0.30"),
            my("90", "9.1.0"),
        ];
        let (id, alts, warnings) = picked(choose(&s, &all, None).unwrap());
        assert_eq!(id, "80");
        assert_eq!(alts, ["84", "90", "57"]);
        assert!(warnings.is_empty());
        // No same series: the smallest newer one.
        let (id, _, warnings) = picked(choose(&s, &all[..2], None).unwrap());
        assert_eq!((id.as_str(), warnings.len()), ("84", 0));
        // Only older: the newest older one, with a warning.
        let (id, _, warnings) =
            picked(choose(&s, &[my("57", "5.7.44"), my("56", "5.6.1")], None).unwrap());
        assert_eq!(id, "57");
        assert_eq!(
            warnings,
            ["mysqldump 5.7.44 is older than the server (8.0.36)"]
        );
        // Asking for the older one while a better one exists also carries its warning.
        let (id, _, warnings) = picked(choose(&s, &all, Some("57")).unwrap());
        assert_eq!((id.as_str(), warnings.len()), ("57", 1));
        // Nothing at all.
        match choose(&s, &[pg("p", "16.0")], None).unwrap() {
            Choice::Missing(m) => {
                assert_eq!(
                    (m.kind, m.min_version.as_str()),
                    (ToolKind::MysqlDump, "8.0")
                );
                assert_eq!(m.server_version, "8.0.36");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn choose_cross_flavor_warns() {
        let mysql = server(Flavor::Mysql, v(8, 4, 3));
        let (id, _, warnings) = picked(
            choose(
                &mysql,
                &[maria("m11", "11.4.2"), maria("m10", "10.11.7")],
                None,
            )
            .unwrap(),
        );
        assert_eq!(id, "m11");
        assert_eq!(
            warnings,
            ["mariadb-dump 11.4.2 is from MariaDB on a MySQL server"]
        );
        let mariadb = server(Flavor::Mariadb, v(10, 11, 6));
        let tools = [
            my("my", "8.4.3"),
            maria("old", "10.6.1"),
            maria("same", "10.11.7"),
        ];
        let (id, alts, warnings) = picked(choose(&mariadb, &tools, None).unwrap());
        assert_eq!((id.as_str(), warnings.len()), ("same", 0));
        // Own family first (even older), the other family last.
        assert_eq!(alts, ["old", "my"]);
        let (_, _, warnings) = picked(choose(&mariadb, &tools, Some("my")).unwrap());
        assert_eq!(
            warnings,
            ["mysqldump 8.4.3 is from MySQL on a MariaDB server"]
        );
    }

    #[test]
    fn wanted_tool_must_be_eligible() {
        let s = server(Flavor::Postgres, v(16, 4, 0));
        let tools = [pg("p14", "14.11"), pg("p16", "16.2"), pg("p17", "17.1")];
        let e = choose(&s, &tools, Some("p14")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = choose(&s, &tools, Some("nope")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let e = choose(&s, &tools[..1], Some("p14")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        let (id, alts, _) = picked(choose(&s, &tools, Some("p17")).unwrap());
        assert_eq!((id.as_str(), alts), ("p17", vec!["p16".to_string()]));
    }

    #[test]
    fn tool_id_stable_and_opaque() {
        let path = Path::new("/usr/lib/postgresql/16/bin/pg_dump");
        let id = tool_id(path);
        assert_eq!(id.len(), 16);
        assert!(
            id.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        assert_eq!(id, tool_id(path));
        assert_ne!(id, tool_id(Path::new("/usr/lib/postgresql/17/bin/pg_dump")));
        assert!(!id.contains("pg_dump") && !id.contains("postgresql"));
    }

    #[test]
    fn known_dirs_patterns_cover_each_platform() {
        assert!(known_dir_patterns(Platform::Linux).contains(&"/usr/lib/postgresql/*/bin"));
        assert!(known_dir_patterns(Platform::MacOs).contains(&"/opt/homebrew/opt/libpq/bin"));
        assert!(
            known_dir_patterns(Platform::Windows).contains(&"%ProgramFiles(x86)%/PostgreSQL/*/bin")
        );
        assert_eq!(
            tool_names(Platform::Windows)[0],
            ("pg_dump.exe", ToolKind::PgDump)
        );
        assert_eq!(
            tool_names(Platform::MacOs)[2],
            ("mariadb-dump", ToolKind::MariadbDump)
        );
    }

    // -- Fake trees (Unix: modes and links) ---------------------------------------------

    /// The output a fake tool prints, written in it as `echo '<output>'`.
    #[cfg(unix)]
    fn fake_tool(path: &Path, output: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\necho '{output}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A probe that reads what the fake tool would print, without running it.
    #[cfg(unix)]
    async fn read_probe(path: PathBuf) -> AppResult<String> {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
        Ok(text
            .split('\'')
            .nth(1)
            .ok_or_else(|| AppError::new(ErrorKind::Io, "no output"))?
            .to_string())
    }

    #[cfg(unix)]
    fn registry(dir: &Path) -> ToolRegistry {
        ToolRegistry::new(dir.join("backup-tools.json"))
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// A picked folder is looked at alone (the last scan is untouched); `last_scan` is None
    /// until a full scan ran.
    #[cfg(unix)]
    #[tokio::test]
    async fn scan_folder_looks_at_one_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let picked = tmp.path().join("picked");
        fake_tool(&picked.join("pg_dump"), "pg_dump (PostgreSQL) 17.1");
        fake_tool(&picked.join("mysqldump"), "not a dump tool");
        let reg = registry(tmp.path());
        assert!(reg.last_scan().is_none());
        let found = reg
            .scan_folder(Platform::Linux, &picked, read_probe)
            .await;
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].kind, found[0].source, found[0].version.as_str()),
            (ToolKind::PgDump, ToolSource::Folder, "17.1")
        );
        assert!(reg.last_scan().is_none() && reg.find(&found[0].id).is_none());
        let root = tmp.path().join("root");
        let tools = reg
            .scan(Platform::Linux, &root, None, &no_env, read_probe)
            .await;
        assert!(tools.is_empty());
        assert_eq!(reg.last_scan(), Some(vec![]));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_orders_and_dedupes() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let added = tmp.path().join("added");
        let in_path = tmp.path().join("in-path");
        fake_tool(&added.join("pg_dump"), "pg_dump (PostgreSQL) 16.2");
        fake_tool(
            &root.join("usr/local/bin/mysqldump"),
            "mysqldump  Ver 8.4.3 for Linux on x86_64",
        );
        std::fs::create_dir_all(&in_path).unwrap();
        // The same pg_dump through a link in the PATH, and the same mysqldump too.
        std::os::unix::fs::symlink(added.join("pg_dump"), in_path.join("pg_dump")).unwrap();
        std::os::unix::fs::symlink(
            root.join("usr/local/bin/mysqldump"),
            in_path.join("mysqldump"),
        )
        .unwrap();
        let reg = registry(tmp.path());
        let found = vec![DumpTool {
            path: added.join("pg_dump").to_string_lossy().into_owned(),
            ..pg("x", "16.2")
        }];
        reg.add_folder(added.clone(), &found).unwrap();
        let path_var = std::env::join_paths([&in_path]).unwrap();
        let tools = reg
            .scan(Platform::Linux, &root, Some(&path_var), &no_env, read_probe)
            .await;
        let summary: Vec<_> = tools
            .iter()
            .map(|t| (t.kind, t.source, t.version.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                (ToolKind::PgDump, ToolSource::Folder, "16.2"),
                (ToolKind::MysqlDump, ToolSource::Path, "8.4.3"),
            ]
        );
        assert_eq!(tools[0].path, added.join("pg_dump").to_string_lossy());
        assert_eq!(
            tools[0].id,
            tool_id(&std::fs::canonicalize(added.join("pg_dump")).unwrap())
        );
        assert_eq!(reg.find(&tools[1].id), Some(tools[1].clone()));
        assert_eq!(reg.find("0000000000000000"), None);
    }

    #[test]
    fn relative_path_entries_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        let abs = tmp.path().join("bin");
        let path_var =
            std::env::join_paths([PathBuf::from("bin"), abs.clone(), PathBuf::from("./tools")])
                .unwrap();
        let dirs = candidate_dirs(
            Platform::Linux,
            tmp.path(),
            &[PathBuf::from("relative/folder")],
            Some(&path_var),
            &no_env,
        );
        let from_path: Vec<_> = dirs
            .iter()
            .filter(|(d, s)| *s != ToolSource::Known || d == &abs)
            .collect();
        assert_eq!(from_path, [&(abs, ToolSource::Path)]);
        assert!(dirs.iter().all(|(d, _)| d.is_absolute() && plain(d)));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn debian_layout_skips_pg_wrapper() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fake_tool(
            &root.join("usr/share/postgresql-common/pg_wrapper"),
            "pg_dump (PostgreSQL) 16.2",
        );
        std::fs::create_dir_all(root.join("usr/bin")).unwrap();
        std::os::unix::fs::symlink(
            root.join("usr/share/postgresql-common/pg_wrapper"),
            root.join("usr/bin/pg_dump"),
        )
        .unwrap();
        fake_tool(
            &root.join("usr/lib/postgresql/14/bin/pg_dump"),
            "pg_dump (PostgreSQL) 14.11",
        );
        fake_tool(
            &root.join("usr/lib/postgresql/16/bin/pg_dump"),
            "pg_dump (PostgreSQL) 16.2",
        );
        assert!(!eligible(&root.join("usr/bin/pg_dump"), Platform::Linux));
        let tools = registry(tmp.path())
            .scan(Platform::Linux, root, None, &no_env, read_probe)
            .await;
        let paths: Vec<_> = tools.iter().map(|t| t.path.clone()).collect();
        // Newest version folder first, `/usr/bin/pg_dump` left out.
        assert_eq!(
            paths,
            [
                root.join("usr/lib/postgresql/16/bin/pg_dump")
                    .to_string_lossy(),
                root.join("usr/lib/postgresql/14/bin/pg_dump")
                    .to_string_lossy(),
            ]
        );
        assert!(tools.iter().all(|t| t.source == ToolSource::Known));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn known_dirs_per_platform() {
        let tmp = tempfile::tempdir().unwrap();
        let mac = tmp.path().join("mac");
        let pq = "pg_dump (PostgreSQL) 17.2";
        fake_tool(&mac.join("opt/homebrew/opt/libpq/bin/pg_dump"), pq);
        fake_tool(
            &mac.join("opt/homebrew/opt/postgresql@16/bin/pg_dump"),
            "pg_dump (PostgreSQL) 16.6",
        );
        fake_tool(
            &mac.join("opt/homebrew/opt/mysql-client/bin/mysqldump"),
            "mysqldump  Ver 9.1.0 for macos14 on arm64 (Homebrew)",
        );
        fake_tool(
            &mac.join("Applications/Postgres.app/Contents/Versions/15/bin/pg_dump"),
            "pg_dump (PostgreSQL) 15.10",
        );
        let tools = registry(tmp.path())
            .scan(Platform::MacOs, &mac, None, &no_env, read_probe)
            .await;
        let versions: Vec<_> = tools.iter().map(|t| t.version.as_str()).collect();
        assert_eq!(versions, ["17.2", "16.6", "9.1", "15.10"]);

        // Windows: the folders under %ProgramFiles%, `.exe` names (the files are scripts
        // here: only their names and the probe matter).
        let pf = tmp.path().join("win/Program Files");
        fake_tool(
            &pf.join("PostgreSQL/16/bin/pg_dump.exe"),
            "pg_dump (PostgreSQL) 16.6",
        );
        fake_tool(
            &pf.join("PostgreSQL/16/bin/pg_dump"),
            "pg_dump (PostgreSQL) 16.6",
        );
        fake_tool(
            &pf.join("MySQL/MySQL Server 8.4/bin/mysqldump.exe"),
            "mysqldump  Ver 8.4.3 for Win64 on x86_64 (MySQL Community Server - GPL)",
        );
        let pf_text = pf.to_string_lossy().into_owned();
        let env = move |name: &str| (name == "ProgramFiles").then(|| pf_text.clone());
        let tools = registry(tmp.path())
            .scan(
                Platform::Windows,
                Path::new("/nonexistent"),
                None,
                &env,
                read_probe,
            )
            .await;
        let found: Vec<_> = tools.iter().map(|t| (t.kind, t.version.as_str())).collect();
        assert_eq!(
            found,
            [(ToolKind::PgDump, "16.6"), (ToolKind::MysqlDump, "8.4.3")]
        );
        assert!(tools.iter().all(|t| t.path.ends_with(".exe")));
    }

    #[cfg(unix)]
    #[test]
    fn ineligible_files_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let ok = tmp.path().join("ok/pg_dump");
        fake_tool(&ok, "x");
        assert!(eligible(&ok, Platform::Linux));
        let mode =
            |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        let not_exec = tmp.path().join("noexec/pg_dump");
        fake_tool(&not_exec, "x");
        mode(&not_exec, 0o644);
        assert!(!eligible(&not_exec, Platform::Linux));
        let world = tmp.path().join("world/pg_dump");
        fake_tool(&world, "x");
        mode(&world, 0o757);
        assert!(!eligible(&world, Platform::Linux));
        let group = tmp.path().join("group/pg_dump");
        fake_tool(&group, "x");
        mode(&group, 0o775);
        assert!(!eligible(&group, Platform::Linux));
        let dir = tmp.path().join("dir/pg_dump");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!eligible(&dir, Platform::Linux));
        assert!(!eligible(&tmp.path().join("missing"), Platform::Linux));
        for name in ["pg_dump.bat", "pg_dump.cmd", "pg_dump"] {
            let script = tmp.path().join("win").join(name);
            fake_tool(&script, "x");
            assert!(!eligible(&script, Platform::Windows), "{name}");
        }
        let exe = tmp.path().join("win/pg_dump.EXE");
        fake_tool(&exe, "x");
        assert!(eligible(&exe, Platform::Windows));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_results_are_cached() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let tool = root.join("usr/local/bin/pg_dump");
        fake_tool(&tool, "pg_dump (PostgreSQL) 16.2");
        fake_tool(&root.join("usr/local/bin/mysqldump"), "not a version");
        let calls = Arc::new(AtomicUsize::new(0));
        let counting = |calls: Arc<AtomicUsize>| {
            move |p: PathBuf| {
                calls.fetch_add(1, Ordering::SeqCst);
                read_probe(p)
            }
        };
        let reg = registry(tmp.path());
        let first = reg
            .scan(
                Platform::Linux,
                &root,
                None,
                &no_env,
                counting(calls.clone()),
            )
            .await;
        assert_eq!(first.len(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let second = reg
            .scan(
                Platform::Linux,
                &root,
                None,
                &no_env,
                counting(calls.clone()),
            )
            .await;
        assert_eq!((second, calls.load(Ordering::SeqCst)), (first, 2));
        // A changed file (another size) is probed again.
        fake_tool(&tool, "pg_dump (PostgreSQL) 16.10");
        let third = reg
            .scan(
                Platform::Linux,
                &root,
                None,
                &no_env,
                counting(calls.clone()),
            )
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(third[0].version, "16.10");
        // A failing probe is not cached and leaves the tool out.
        let reg = registry(tmp.path());
        let failing =
            |_: PathBuf| async { Err::<String, _>(AppError::new(ErrorKind::Io, "timed out")) };
        assert!(
            reg.scan(Platform::Linux, &root, None, &no_env, failing)
                .await
                .is_empty()
        );
        assert!(reg.lock().cache.is_empty());
    }

    #[test]
    fn folders_store_roundtrip_and_corrupt_file_gives_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("data/backup-tools.json");
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        let found = |dir: &Path| {
            vec![DumpTool {
                path: dir.join("pg_dump").to_string_lossy().into_owned(),
                ..pg("x", "16.2")
            }]
        };
        let reg = ToolRegistry::new(file.clone());
        assert!(reg.folders().is_empty());
        reg.add_folder(a.clone(), &found(&a)).unwrap();
        reg.add_folder(b.clone(), &found(&b)).unwrap();
        reg.add_folder(a.clone(), &found(&a)).unwrap(); // already there
        assert_eq!(
            ToolRegistry::new(file.clone()).folders(),
            [a.clone(), b.clone()]
        );
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(json["version"], 1);
        for corrupt in [
            &b"{not json"[..],
            br#"{"version": 2, "folders": ["/x"]}"#,
            b"",
        ] {
            std::fs::write(&file, corrupt).unwrap();
            assert!(ToolRegistry::new(file.clone()).folders().is_empty());
        }
    }

    #[test]
    fn add_folder_requires_a_tool() {
        let tmp = tempfile::tempdir().unwrap();
        let reg = ToolRegistry::new(tmp.path().join("backup-tools.json"));
        let dir = tmp.path().join("empty");
        let elsewhere = vec![DumpTool {
            path: tmp
                .path()
                .join("other/pg_dump")
                .to_string_lossy()
                .into_owned(),
            ..pg("x", "16.2")
        }];
        for found in [&[][..], &elsewhere[..]] {
            let e = reg.add_folder(dir.clone(), found).unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, NO_TOOL_IN_FOLDER)
            );
        }
        let e = reg
            .add_folder(PathBuf::from("relative"), &elsewhere)
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(reg.folders().is_empty());
        assert!(!tmp.path().join("backup-tools.json").exists());
    }

    #[test]
    fn remove_folder_by_index() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("backup-tools.json");
        let reg = ToolRegistry::new(file.clone());
        let dirs: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| tmp.path().join(n)).collect();
        for d in &dirs {
            let found = vec![DumpTool {
                path: d.join("mysqldump").to_string_lossy().into_owned(),
                ..my("x", "8.4.3")
            }];
            reg.add_folder(d.clone(), &found).unwrap();
        }
        reg.remove_folder(1).unwrap();
        assert_eq!(reg.folders(), [dirs[0].clone(), dirs[2].clone()]);
        assert_eq!(ToolRegistry::new(file).folders(), reg.folders());
        let e = reg.remove_folder(2).unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
    }

    /// The pinned tools of the test stack (`TABLEMAX_TEST_TOOLS_DIR`, Task 5), found as added
    /// folders and read by a real `--version` run. Skipped when the variable is not set.
    #[cfg(unix)]
    #[tokio::test]
    async fn real_test_tools_are_found() {
        let Ok(dir) = std::env::var("TABLEMAX_TEST_TOOLS_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("backup-tools.json");
        let folders: Vec<PathBuf> = ["pg16", "mysql80", "mariadb1011"]
            .iter()
            .map(|d| dir.join(d).join("bin"))
            .collect();
        std::fs::write(
            &file,
            serde_json::to_vec(&serde_json::json!({ "version": 1, "folders": folders })).unwrap(),
        )
        .unwrap();
        let reg = ToolRegistry::new(file);
        let run = |path: PathBuf| async move {
            tokio::task::spawn_blocking(move || {
                let out = std::process::Command::new(&path)
                    .arg("--version")
                    .env_clear()
                    .env("PATH", "/usr/bin:/bin")
                    .output()
                    .map_err(|e| AppError::new(ErrorKind::Io, e.to_string()))?;
                Ok(String::from_utf8_lossy(&out.stdout).into_owned())
            })
            .await?
        };
        let tools = reg
            .scan(
                Platform::Linux,
                Path::new("/nonexistent"),
                None,
                &no_env,
                run,
            )
            .await;
        let folder_tools: Vec<_> = tools
            .iter()
            .filter(|t| t.source == ToolSource::Folder)
            .map(|t| (t.kind, t.flavor, leading_version(&t.version).unwrap().major))
            .collect();
        assert!(
            folder_tools.contains(&(ToolKind::PgDump, Flavor::Postgres, 16)),
            "{tools:?}"
        );
        assert!(
            folder_tools.contains(&(ToolKind::MysqlDump, Flavor::Mysql, 8)),
            "{tools:?}"
        );
        assert!(
            folder_tools.contains(&(ToolKind::MariadbDump, Flavor::Mariadb, 10)),
            "{tools:?}"
        );
        let s = parse_server(DriverKind::Postgres, "16.4").unwrap();
        let (id, _, _) = picked(choose(&s, &tools, None).unwrap());
        assert_eq!(reg.find(&id).unwrap().kind, ToolKind::PgDump);
    }
}
