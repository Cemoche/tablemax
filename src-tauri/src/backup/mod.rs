//! Database backup (plan `2026-12-08-tablemax-backup-restore-01.md`, spec
//! `2026-12-08-tablemax-backup-restore-design.md`): a PostgreSQL, MySQL or MariaDB database
//! dumped by the native tool of the machine (`pg_dump`, `mysqldump`, `mariadb-dump`) picked
//! for the server's version, a SQLite database copied by `VACUUM INTO`.
//!
//! This file is the contract (Task 1): the wire types only, no logic. Each later task fills
//! its own file, already declared here, so none of them touches this file or `lib.rs`:
//!
//! - [`tools`] (Task 2): finds the tools (added folders, `PATH`, known places), reads their
//!   versions (`ToolRegistry`), parses a server version into a [`ServerVersion`] and picks a
//!   tool for it (`choose`, giving a [`DumpTool`] or a [`MissingTool`]).
//! - [`child`] (Task 3): the private run folder, the owner-only password file, the child
//!   process with a cleared environment, its bounded and scrubbed stderr log.
//! - [`args`] (Task 4): the tool's arguments from a [`BackupRequest`] (pure functions, never
//!   given the password), the TLS mapping, the displayed command.
//! - [`preview`] (Task 6): `backup_preview`, a [`BackupPreview`] built by the backend.
//! - [`job`] (Task 7, SSH route Task 8, SQLite branch Task 9): `backup_start`, a transfer job
//!   of kind `JobKind::Backup` reporting `TransferEvent`s (`Progress.step`, `Finished.log`,
//!   `Failed.log`).
//! - [`sqlite`] (Task 9): `VACUUM INTO` a private scratch file, then copied into the part file
//!   through its held handle.
//!
//! Rules every task keeps (Global Constraints of the plan): no command takes a path (the
//! tool is named by its opaque [`DumpTool::id`], folders are picked by a dialog opened from
//! Rust and removed by index, the output file comes from the save dialog), requests are
//! `deny_unknown_fields`, the password never reaches an argument, an environment, a log, a
//! message, an event or the preview, and no Tauri permission or `shell` plugin is added.
//! `Capabilities.backup` stays off until Task 12.

pub mod args;
pub mod child;
pub mod job;
pub mod preview;
pub mod sqlite;
pub mod tools;

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::driver::ObjectRef;
use crate::error::{AppError, AppResult, ErrorKind};
use tools::ToolRegistry;

/// The file, in the app's data folder, that keeps the folders the user added.
pub const TOOLS_FILE: &str = "backup-tools.json";
/// Refusal when the private run folder could not be made at start.
pub const NO_RUN_DIR: &str = "the private folder for backups could not be made";

/// Where a scan looks: the platform, the root of the known places (`/` in the app), the
/// `PATH` and the variables a Windows pattern names. Tests give a fake tree and no `PATH`.
#[derive(Clone)]
pub struct ScanEnv {
    pub platform: Platform,
    pub root: PathBuf,
    pub path_var: Option<OsString>,
    pub var: fn(&str) -> Option<String>,
}

fn process_var(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

impl ScanEnv {
    /// The app's own: this system, `/`, the process's `PATH` and variables.
    pub fn system() -> ScanEnv {
        ScanEnv {
            platform: Platform::current(),
            root: PathBuf::from("/"),
            path_var: std::env::var_os("PATH"),
            var: process_var,
        }
    }
}

/// The backup state managed by Tauri: the tool registry, the private run folder (None when
/// it could not be made: every backup command then says so, the app still starts) and where
/// scans look.
pub struct BackupState {
    pub tools: Arc<ToolRegistry>,
    run_dir: Option<PathBuf>,
    /// Where a SQLite copy is written before it reaches the part file (`sqlite`'s module
    /// docs): a private folder on disk, as the run folder may be a small memory file system
    /// (`$XDG_RUNTIME_DIR`). `None`: the run folder.
    scratch_dir: Option<PathBuf>,
    scan_env: ScanEnv,
}

impl BackupState {
    pub fn new(tools: ToolRegistry, run_dir: Option<PathBuf>, scan_env: ScanEnv) -> BackupState {
        BackupState {
            tools: Arc::new(tools),
            run_dir,
            scratch_dir: None,
            scan_env,
        }
    }

    /// At app start (`lib.rs` `setup`): the private run folder of this process
    /// (`child::run_dir`), then [`child::sweep`] (password files a crash left behind, folders
    /// of instances that are gone), before any backup command can run; the registry loads the
    /// added folders from `<data_dir>/backup-tools.json`. Blocking (small file system work).
    pub fn start(runtime: Option<PathBuf>, local_data: &Path, data_dir: &Path) -> BackupState {
        let run_dir = match child::run_dir(runtime, local_data) {
            Ok(dir) => {
                child::sweep(&dir);
                Some(dir)
            }
            Err(e) => {
                crate::stderr::notice(&format!(
                    "tablemax: the backup run folder could not be made: {}",
                    e.message
                ));
                None
            }
        };
        // The same per-process folder under the local data folder (on disk), swept the same
        // way (a copy a crash left behind goes with its instance's folder).
        let scratch_dir = match &run_dir {
            Some(run) => match child::run_dir(None, local_data) {
                Ok(disk) if disk != *run => {
                    child::sweep(&disk);
                    Some(disk)
                }
                _ => None,
            },
            None => None,
        };
        let mut state = BackupState::new(
            ToolRegistry::new(data_dir.join(TOOLS_FILE)),
            run_dir,
            ScanEnv::system(),
        );
        state.scratch_dir = scratch_dir;
        state
    }

    /// At app exit (`lib.rs`, after `Transfers::shutdown`): this process's run folder goes,
    /// and its scratch folder.
    pub fn shutdown(&self) {
        for dir in [&self.run_dir, &self.scratch_dir].into_iter().flatten() {
            child::remove_own(dir);
        }
    }

    /// The private folder a SQLite copy is first written to: on disk, owner-only (0700), of
    /// this process.
    pub fn scratch_dir(&self) -> AppResult<&Path> {
        match &self.scratch_dir {
            Some(dir) => Ok(dir),
            None => self.run_dir(),
        }
    }

    /// The private run folder (the tools run there, the password file is written there).
    pub fn run_dir(&self) -> AppResult<&Path> {
        self.run_dir
            .as_deref()
            .ok_or_else(|| AppError::new(ErrorKind::Io, NO_RUN_DIR))
    }

    /// A new scan of every folder (versions read by `child::probe_version`).
    pub async fn rescan(&self) -> AppResult<Vec<DumpTool>> {
        let run_dir = self.run_dir()?.to_path_buf();
        let env = &self.scan_env;
        let var = env.var;
        Ok(self
            .tools
            .scan(
                env.platform,
                &env.root,
                env.path_var.as_deref(),
                &var,
                |path: PathBuf| {
                    let run_dir = run_dir.clone();
                    async move { child::probe_version(&path, &run_dir).await }
                },
            )
            .await)
    }

    /// The last scan's tools, or a first scan.
    pub async fn tools_or_scan(&self) -> AppResult<Vec<DumpTool>> {
        match self.tools.last_scan() {
            Some(tools) => Ok(tools),
            None => self.rescan().await,
        }
    }

    fn state_of(&self, tools: Vec<DumpTool>) -> BackupToolsState {
        BackupToolsState {
            folders: self
                .tools
                .folders()
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect(),
            tools,
            pg_dump_min_major: tools::PG_DUMP_MIN_MAJOR,
        }
    }

    /// `backup_tools`: the folders and a new scan.
    pub async fn tools_state(&self) -> AppResult<BackupToolsState> {
        let tools = self.rescan().await?;
        Ok(self.state_of(tools))
    }

    /// `backup_tools_add_folder` after the dialog: `dir` is added when it holds a dump tool
    /// (`Invalid`, `tools::NO_TOOL_IN_FOLDER`, otherwise), then everything is scanned again.
    pub async fn add_folder(&self, dir: PathBuf) -> AppResult<BackupToolsState> {
        let run_dir = self.run_dir()?.to_path_buf();
        let found = self
            .tools
            .scan_folder(self.scan_env.platform, &dir, |path: PathBuf| {
                let run_dir = run_dir.clone();
                async move { child::probe_version(&path, &run_dir).await }
            })
            .await;
        let tools = self.tools.clone();
        tokio::task::spawn_blocking(move || tools.add_folder(dir, &found)).await??;
        self.tools_state().await
    }

    /// `backup_tools_remove_folder`: the added folder at `index` goes, then a new scan.
    pub async fn remove_folder(&self, index: usize) -> AppResult<BackupToolsState> {
        let tools = self.tools.clone();
        tokio::task::spawn_blocking(move || tools.remove_folder(index)).await??;
        self.tools_state().await
    }
}

/// The system the app runs on: where tools are looked for and how they are named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    /// The platform of this build (any other Unix is treated as Linux).
    pub fn current() -> Platform {
        if cfg!(target_os = "windows") {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// A version number, compared field by field. Shown as `major.minor`, with `.patch` only
/// when it is not zero (`16.4.0` → `16.4`, `8.4.3` → `8.4.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)?;
        if self.patch != 0 {
            write!(f, ".{}", self.patch)?;
        }
        Ok(())
    }
}

/// A database server's version: its family (read from the version text, not from the
/// connection kind: a "MySQL" connection may reach MariaDB), the number, and the text as
/// the server gave it. Parsed by `tools::parse_server` (Task 2).
#[derive(Debug, Clone, PartialEq)]
pub struct ServerVersion {
    pub flavor: Flavor,
    pub version: Version,
    pub text: String,
}

/// Which dump program a tool is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolKind {
    PgDump,
    MysqlDump,
    MariadbDump,
}

/// A server or tool family. A `mysqldump` may be MariaDB's (read from its `--version`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Flavor {
    Postgres,
    Mysql,
    Mariadb,
}

/// Where a tool was found: a folder the user added, the `PATH`, or a known install place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ToolSource {
    Folder,
    Path,
    Known,
}

/// A usable dump tool. `id` is opaque (16 hex of the SHA-256 of the canonical path, Task 2):
/// the webview names a tool by it, never by its path. `path` is for display only.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DumpTool {
    pub id: String,
    pub kind: ToolKind,
    pub flavor: Flavor,
    /// As the tool reported it (`16.2`, `8.0.36`, `10.11.7`).
    pub version: String,
    pub path: String,
    pub source: ToolSource,
}

/// The "Backup tools" settings: the folders the user added (removed by index) and every
/// tool found by the last scan.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupToolsState {
    pub folders: Vec<String>,
    pub tools: Vec<DumpTool>,
    /// The oldest `pg_dump` used (`tools::PG_DUMP_MIN_MAJOR`): the list says why an older one is not.
    pub pg_dump_min_major: u32,
}

/// What goes into the backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupContent {
    Full,
    SchemaOnly,
    DataOnly,
}

/// The file written: `pg_dump`'s custom archive (PostgreSQL), plain SQL (every dump tool),
/// or a copy of a SQLite file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupFormat {
    Custom,
    Plain,
    SqliteFile,
}

/// `pg_dump` options (`--no-owner`, `--no-privileges`, `--create`, `--clean --if-exists`;
/// `clean` in *Plain* only). All off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct PgBackupOptions {
    pub no_owner: bool,
    pub no_privileges: bool,
    pub create: bool,
    pub clean: bool,
}

/// `mysqldump` / `mariadb-dump` options. `routines` (with the triggers) and
/// `single_transaction` are on by default; `gtid` is used on a MySQL server only;
/// `create_database` (`--databases`) cannot go with selected tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct MySqlBackupOptions {
    pub routines: bool,
    pub events: bool,
    pub single_transaction: bool,
    pub gtid: bool,
    pub create_database: bool,
}

impl Default for MySqlBackupOptions {
    fn default() -> Self {
        MySqlBackupOptions {
            routines: true,
            events: false,
            single_transaction: true,
            gtid: false,
            create_database: false,
        }
    }
}

/// A backup asked by the window (`backup_preview`, `backup_start`). No path: the tool is
/// `tool_id` (None: the backend picks), the file comes from the save dialog. `database`:
/// None = the workspace's current one. `tables` empty = all. `stamp`: the user's local time
/// `YYYYMMDD-HHMMSS`, used in the proposed file name (checked by `args::check_request`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BackupRequest {
    pub database: Option<String>,
    #[serde(default)]
    pub tables: Vec<ObjectRef>,
    pub content: BackupContent,
    pub format: BackupFormat,
    #[serde(default)]
    pub gzip: bool,
    pub tool_id: Option<String>,
    #[serde(default)]
    pub pg: PgBackupOptions,
    #[serde(default)]
    pub mysql: MySqlBackupOptions,
    pub stamp: String,
}

/// No usable tool for the server: which one, from which version, for which server.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MissingTool {
    pub kind: ToolKind,
    pub min_version: String,
    pub server_version: String,
}

/// What a backup would do, built by the backend (Task 6) and shown by the window.
/// `command` holds placeholders (`<password file>`, `<output file>`), never a secret or the
/// private folder. SQLite: `flavor`, `tool` and `command` are None. No tool: `missing`.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BackupPreview {
    pub server_version: String,
    pub flavor: Option<Flavor>,
    pub tool: Option<DumpTool>,
    pub alternatives: Vec<DumpTool>,
    pub warnings: Vec<String>,
    pub command: Option<String>,
    pub file_name: String,
    pub missing: Option<MissingTool>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn request() -> serde_json::Value {
        json!({
            "database": "shop",
            "content": "full",
            "format": "custom",
            "toolId": null,
            "stamp": "20261220-101500",
        })
    }

    #[test]
    fn backup_request_rejects_unknown_fields() {
        let mut with_path = request();
        with_path["path"] = json!("/tmp/x");
        let e = serde_json::from_value::<BackupRequest>(with_path).unwrap_err();
        assert!(e.to_string().contains("unknown field `path`"), "{e}");
        for (options, key) in [("pg", "path"), ("mysql", "file")] {
            let mut r = request();
            r[options] = json!({ key: "/tmp/x" });
            assert!(
                serde_json::from_value::<BackupRequest>(r).is_err(),
                "{options}"
            );
        }
        // A wrong value is refused too.
        let mut r = request();
        r["format"] = json!("tar");
        assert!(serde_json::from_value::<BackupRequest>(r).is_err());
    }

    #[test]
    fn backup_request_defaults() {
        let r: BackupRequest = serde_json::from_value(request()).unwrap();
        assert_eq!(
            r,
            BackupRequest {
                database: Some("shop".into()),
                tables: vec![],
                content: BackupContent::Full,
                format: BackupFormat::Custom,
                gzip: false,
                tool_id: None,
                pg: PgBackupOptions {
                    no_owner: false,
                    no_privileges: false,
                    create: false,
                    clean: false,
                },
                mysql: MySqlBackupOptions {
                    routines: true,
                    events: false,
                    single_transaction: true,
                    gtid: false,
                    create_database: false,
                },
                stamp: "20261220-101500".into(),
            }
        );
        // A partial options object keeps the defaults of the fields it leaves out.
        let mut partial = request();
        partial["mysql"] = json!({ "events": true });
        let r: BackupRequest = serde_json::from_value(partial).unwrap();
        assert!(r.mysql.routines && r.mysql.single_transaction && r.mysql.events);
        // Every field, as the window sends it (the JSON of `types.shape.test.ts`).
        let full: BackupRequest = serde_json::from_value(json!({
            "database": null,
            "tables": [{ "schema": "public", "name": "orders" }],
            "content": "schemaOnly",
            "format": "plain",
            "gzip": true,
            "toolId": "0123456789abcdef",
            "pg": { "noOwner": true, "noPrivileges": true, "create": true, "clean": true },
            "mysql": { "routines": false, "events": true, "singleTransaction": false,
                       "gtid": true, "createDatabase": true },
            "stamp": "20261220-101500",
        }))
        .unwrap();
        assert_eq!(full.content, BackupContent::SchemaOnly);
        assert_eq!(full.tool_id.as_deref(), Some("0123456789abcdef"));
        assert!(full.gzip && full.pg.clean && full.mysql.create_database && !full.mysql.routines);
        assert_eq!(
            serde_json::to_value(BackupFormat::SqliteFile).unwrap(),
            "sqliteFile"
        );
        assert_eq!(
            serde_json::to_value(BackupContent::DataOnly).unwrap(),
            "dataOnly"
        );
    }

    fn tool() -> DumpTool {
        DumpTool {
            id: "0123456789abcdef".into(),
            kind: ToolKind::PgDump,
            flavor: Flavor::Postgres,
            version: "16.2".into(),
            path: "/usr/lib/postgresql/16/bin/pg_dump".into(),
            source: ToolSource::Known,
        }
    }

    #[test]
    fn dump_tool_serde_shape() {
        assert_eq!(
            serde_json::to_value(tool()).unwrap(),
            json!({"id": "0123456789abcdef", "kind": "pgDump", "flavor": "postgres",
                   "version": "16.2", "path": "/usr/lib/postgresql/16/bin/pg_dump",
                   "source": "known"})
        );
        let wire = |v: serde_json::Result<serde_json::Value>| v.unwrap();
        assert_eq!(
            [
                wire(serde_json::to_value(ToolKind::MysqlDump)),
                wire(serde_json::to_value(ToolKind::MariadbDump)),
                wire(serde_json::to_value(Flavor::Mysql)),
                wire(serde_json::to_value(Flavor::Mariadb)),
                wire(serde_json::to_value(ToolSource::Folder)),
                wire(serde_json::to_value(ToolSource::Path)),
            ],
            [
                "mysqlDump",
                "mariadbDump",
                "mysql",
                "mariadb",
                "folder",
                "path"
            ]
        );
        assert_eq!(
            serde_json::to_value(BackupToolsState {
                folders: vec!["/opt/pg/bin".into()],
                tools: vec![tool()],
                pg_dump_min_major: tools::PG_DUMP_MIN_MAJOR,
            })
            .unwrap(),
            json!({"folders": ["/opt/pg/bin"], "tools": [serde_json::to_value(tool()).unwrap()], "pgDumpMinMajor": 12})
        );
    }

    #[test]
    fn backup_preview_serde_shape() {
        let preview = BackupPreview {
            server_version: "16.4".into(),
            flavor: Some(Flavor::Postgres),
            tool: Some(tool()),
            alternatives: vec![],
            warnings: vec!["w".into()],
            command: Some("pg_dump --file='<output file>'".into()),
            file_name: "shop-20261220-101500.dump".into(),
            missing: None,
        };
        assert_eq!(
            serde_json::to_value(&preview).unwrap(),
            json!({"serverVersion": "16.4", "flavor": "postgres",
                   "tool": serde_json::to_value(tool()).unwrap(), "alternatives": [],
                   "warnings": ["w"], "command": "pg_dump --file='<output file>'",
                   "fileName": "shop-20261220-101500.dump", "missing": null})
        );
        let missing = BackupPreview {
            flavor: None,
            tool: None,
            command: None,
            missing: Some(MissingTool {
                kind: ToolKind::PgDump,
                min_version: "16".into(),
                server_version: "16.4".into(),
            }),
            ..preview
        };
        let wire = serde_json::to_value(&missing).unwrap();
        assert_eq!(
            wire["missing"],
            json!({"kind": "pgDump", "minVersion": "16", "serverVersion": "16.4"})
        );
        assert_eq!(
            (&wire["flavor"], &wire["tool"]),
            (&json!(null), &json!(null))
        );
    }

    #[test]
    fn version_orders_and_displays() {
        let v = |major, minor, patch| Version {
            major,
            minor,
            patch,
        };
        assert_eq!(v(16, 4, 0).to_string(), "16.4");
        assert_eq!(v(8, 4, 3).to_string(), "8.4.3");
        assert!(v(10, 11, 7) < v(11, 4, 2) && v(16, 2, 0) < v(16, 10, 0));
        let mut all = vec![v(16, 0, 0), v(9, 6, 24), v(16, 0, 1), v(14, 12, 0)];
        all.sort();
        assert_eq!(all, [v(9, 6, 24), v(14, 12, 0), v(16, 0, 0), v(16, 0, 1)]);
    }

    #[test]
    fn platform_current_matches_the_build() {
        let expected = if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        };
        assert_eq!(Platform::current(), expected);
    }

    /// The start `lib.rs` runs: this process's run folder is made and swept (a password file
    /// a crash left behind goes, so does the folder of an instance that is gone), the added
    /// folders are loaded; the exit removes the folder.
    #[test]
    fn start_sweeps_and_shutdown_removes_the_run_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let local = tmp.path().join("local");
        std::fs::create_dir_all(&data).unwrap();
        let added = tmp.path().join("pg").join("bin");
        std::fs::write(
            data.join(TOOLS_FILE),
            serde_json::to_vec(&json!({"version": 1, "folders": [added]})).unwrap(),
        )
        .unwrap();
        let own = child::run_dir(None, &local).unwrap();
        let leftover = own.join("backup-0123456789abcdef.cred");
        std::fs::write(&leftover, "*:*:*:*:x").unwrap();
        // An instance whose process is gone (no pid is this large on any test machine).
        let gone = own.parent().unwrap().join("4294967290");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("backup-fedcba9876543210.cred"), "x").unwrap();

        let state = BackupState::start(None, &local, &data);
        assert_eq!(state.run_dir().unwrap(), own);
        assert!(own.is_dir());
        assert!(!leftover.exists() && !gone.exists());
        assert_eq!(state.tools.folders(), [added]);

        state.shutdown();
        assert!(!own.exists());
    }

    /// With a memory run folder (`$XDG_RUNTIME_DIR`), a SQLite copy is first written to a
    /// private folder of this process on disk, under the local data folder; it is swept like
    /// the run folder and removed at exit.
    #[cfg(unix)]
    #[test]
    fn scratch_folder_is_on_disk_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let runtime = tmp.path().join("runtime");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
        let local = tmp.path().join("local");
        let gone = local.join("run").join("4294967290");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("backup-0123456789abcdef.sqlite-tmp"), "x").unwrap();

        let state = BackupState::start(Some(runtime.clone()), &local, tmp.path());
        let run = state.run_dir().unwrap().to_path_buf();
        let scratch = state.scratch_dir().unwrap().to_path_buf();
        assert!(run.starts_with(&runtime), "{run:?}");
        assert_eq!(scratch, local.join("run").join(std::process::id().to_string()));
        let mode = std::fs::metadata(&scratch).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        assert!(!gone.exists());
        state.shutdown();
        assert!(!run.exists() && !scratch.exists());

        // Without a memory run folder, both are the same folder.
        let state = BackupState::start(None, &local, tmp.path());
        assert_eq!(state.scratch_dir().unwrap(), state.run_dir().unwrap());
        state.shutdown();
    }

    /// A run folder that cannot be made does not stop the start: the commands say why.
    #[test]
    fn start_without_a_run_folder_still_starts() {
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("not-a-folder");
        std::fs::write(&local, "").unwrap();
        let state = BackupState::start(None, &local, tmp.path());
        let e = state.run_dir().unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Io, NO_RUN_DIR));
        state.shutdown();
    }

    /// Child processes are started by `tokio::process` from Rust: the `shell` plugin (which
    /// would let the webview run programs) is never a dependency.
    #[test]
    fn no_shell_plugin() {
        let manifest = include_str!("../../Cargo.toml");
        assert!(!manifest.contains("tauri-plugin-shell"));
        let lock = include_str!("../../Cargo.lock");
        assert!(!lock.contains("name = \"tauri-plugin-shell\""));
    }
}
