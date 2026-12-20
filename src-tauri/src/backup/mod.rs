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
//! - [`sqlite`] (Task 9): `VACUUM INTO` a part file.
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

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::driver::ObjectRef;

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
