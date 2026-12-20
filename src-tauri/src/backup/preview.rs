//! The backup preview (Task 6): what `backup_start` would run, built by the backend for the
//! window — the server's version, the tool picked and the others usable, warnings, the
//! command line and the proposed file name.
//!
//! The command is for reading only and holds no secret: the password file and the output
//! file are the placeholders of `args`, the private run folder never appears, and the TLS
//! mode is the one the workspace's session is pinned to (`args::PinnedTls`, from the saved
//! settings and the recorded state), never a weaker saved `Prefer`. Through SSH the tool
//! dials the relay the job opens (Task 8): its port is shown as [`TUNNEL_PORT_PLACEHOLDER`].
//! Nothing here connects, reads the keyring or starts a dump.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;

use super::args::{
    self, ArgsInput, Endpoint, OUTPUT_FILE_PLACEHOLDER, PASSWORD_FILE_PLACEHOLDER, PinnedTls,
};
use super::tools::{self, Choice, TOOL_NOT_USABLE};
use super::{
    BackupFormat, BackupPreview, BackupRequest, BackupState, DumpTool, ServerVersion, ToolKind,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::manager::{BackupTarget, SessionManager};
use crate::transfer::dialog::{SaveKind, suggested_name};

/// Shown in place of the relay's port, known only when the job opens it.
pub const TUNNEL_PORT_PLACEHOLDER: &str = "<tunnel port>";

/// The relay address given to `args` for a preview through SSH: loopback, port 0 (replaced
/// by [`TUNNEL_PORT_PLACEHOLDER`] in the shown command).
pub(super) const PREVIEW_RELAY: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// The preview of `req` on `workspace_id`: the request checked for the engine, the target
/// (no keyring read), the last scan (the first call scans), the tool chosen, the arguments
/// with the two placeholders. No usable tool: `missing`, no command. SQLite: no tool.
pub async fn preview(
    mgr: &SessionManager,
    state: &BackupState,
    workspace_id: &str,
    req: &BackupRequest,
) -> AppResult<BackupPreview> {
    let kind = mgr.workspace_kind(workspace_id)?;
    args::check_request(kind, req)?;
    let target = mgr
        .backup_target(workspace_id, req.database.as_deref())
        .await?;
    let Some(server) = target.server.clone() else {
        return sqlite_preview(&target, req);
    };
    let database = target.config.database.clone().unwrap_or_default();
    let file_name = file_name(&database, req);
    let tools = state.tools_or_scan().await?;
    let picked = match tools::choose(&server, &tools, req.tool_id.as_deref())? {
        Choice::Missing(missing) => {
            return Ok(BackupPreview {
                server_version: target.server_text,
                flavor: Some(server.flavor),
                tool: None,
                alternatives: vec![],
                warnings: vec![],
                command: None,
                file_name,
                missing: Some(missing),
            });
        }
        picked => picked,
    };
    let endpoint = Endpoint {
        host: target.endpoint_host.clone(),
        port: target.endpoint_port,
        relay: target.through_ssh.then_some(PREVIEW_RELAY),
    };
    let build = |tool: &DumpTool| -> AppResult<Vec<OsString>> {
        let tool_version = tools::tool_version(tool)
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, TOOL_NOT_USABLE))?;
        let input = ArgsInput {
            tool: tool.kind,
            tool_flavor: tool.flavor,
            tool_version,
            server: &server,
            endpoint: &endpoint,
            user: &target.config.user,
            database: &database,
            ssl: PinnedTls::new(&target.config.ssl, target.tls),
            request: req,
            secret_file: Path::new(PASSWORD_FILE_PLACEHOLDER),
            output: Path::new(OUTPUT_FILE_PLACEHOLDER),
        };
        match tool.kind {
            ToolKind::PgDump => args::pg_dump_args(&input),
            ToolKind::MysqlDump | ToolKind::MariadbDump => args::mysqldump_args(&input),
        }
    };
    let Runnable {
        tool,
        alternatives,
        warnings,
        mut argv,
    } = runnable(&server, &tools, picked, req.tool_id.is_some(), build)?;
    if target.through_ssh {
        argv = argv.into_iter().map(show_tunnel_port).collect();
    }
    // What the job runs: on Unix the dump goes to stdout, the part file's handle (`job`).
    let argv = super::job::output_by_handle(argv, tool.kind, Path::new(OUTPUT_FILE_PLACEHOLDER))?;
    let mut command = args::display_command(Path::new(&tool.path), &argv);
    if !cfg!(windows) {
        command.push_str(&format!(" > '{OUTPUT_FILE_PLACEHOLDER}'"));
    }
    Ok(BackupPreview {
        server_version: target.server_text,
        flavor: Some(server.flavor),
        tool: Some(tool),
        alternatives,
        warnings,
        command: Some(command),
        file_name,
        missing: None,
    })
}

/// The tool a backup runs, with its arguments: `choose`'s pick, the other usable tools, the
/// warnings.
pub struct Runnable {
    pub tool: DumpTool,
    pub alternatives: Vec<DumpTool>,
    pub warnings: Vec<String>,
    pub argv: Vec<OsString>,
}

/// `picked` (from [`tools::choose`]) with the arguments `build` makes for it. When `build`
/// refuses it (`Invalid`: the tool cannot keep the connection's settings, e.g. #974's TLS
/// rules) and the user did not pick it (`chosen_by_user`), the next alternative of the SAME
/// family that `build` accepts is used instead, with a warning that names both (#977); never
/// a tool of another family (MySQL's `mysqldump` does not dump MariaDB faithfully: it stays
/// a tool the user picks). None accepted: the first refusal. The refused tool stays among the
/// alternatives. The job must run the tool chosen this way.
pub fn runnable(
    server: &ServerVersion,
    tools: &[DumpTool],
    picked: Choice,
    chosen_by_user: bool,
    build: impl Fn(&DumpTool) -> AppResult<Vec<OsString>>,
) -> AppResult<Runnable> {
    let Choice::Picked {
        tool,
        alternatives,
        warnings,
    } = picked
    else {
        return Err(AppError::new(ErrorKind::Invalid, TOOL_NOT_USABLE));
    };
    let refusal = match build(&tool) {
        Ok(argv) => {
            return Ok(Runnable {
                tool,
                alternatives,
                warnings,
                argv,
            });
        }
        Err(e) if e.kind == ErrorKind::Invalid && !chosen_by_user => e,
        Err(e) => return Err(e),
    };
    for alt in alternatives.iter().filter(|t| t.flavor == tool.flavor) {
        let Ok(argv) = build(alt) else { continue };
        let Choice::Picked {
            tool: used,
            alternatives,
            mut warnings,
        } = tools::choose(server, tools, Some(&alt.id))?
        else {
            continue;
        };
        warnings.insert(
            0,
            format!(
                "{} cannot be used for this connection ({}): {} is used instead",
                tools::tool_label(&tool),
                refusal.message,
                tools::tool_label(&used)
            ),
        );
        return Ok(Runnable {
            tool: used,
            alternatives,
            warnings,
            argv,
        });
    }
    Err(refusal)
}

fn sqlite_preview(target: &BackupTarget, req: &BackupRequest) -> AppResult<BackupPreview> {
    if req.tool_id.is_some() {
        return Err(AppError::new(ErrorKind::Invalid, TOOL_NOT_USABLE));
    }
    let base = target
        .sqlite_path
        .as_deref()
        .and_then(Path::file_stem)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(BackupPreview {
        server_version: target.server_text.clone(),
        flavor: None,
        tool: None,
        alternatives: vec![],
        warnings: vec![],
        command: None,
        file_name: file_name(&base, req),
        missing: None,
    })
}

/// The kind of file a request writes (the save dialog's filter and extension).
pub fn save_kind(req: &BackupRequest) -> SaveKind {
    match req.format {
        BackupFormat::Custom => SaveKind::Dump,
        BackupFormat::Plain if req.gzip => SaveKind::SqlGz,
        BackupFormat::Plain => SaveKind::Sql,
        BackupFormat::SqliteFile => SaveKind::Sqlite,
    }
}

/// `<base>-<stamp>.<ext>`, made safe by `suggested_name`.
pub fn file_name(base: &str, req: &BackupRequest) -> String {
    let base = if base.trim().is_empty() { "backup" } else { base };
    suggested_name(&format!("{base}-{}", req.stamp), save_kind(req))
}

/// The relay's port 0 of [`PREVIEW_RELAY`] shown as [`TUNNEL_PORT_PLACEHOLDER`]: MySQL's
/// `--port=0`, PostgreSQL's `port=0` right after `hostaddr=127.0.0.1` in `--dbname=`.
fn show_tunnel_port(arg: OsString) -> OsString {
    let Some(text) = arg.to_str() else {
        return arg;
    };
    if text == "--port=0" {
        return format!("--port={TUNNEL_PORT_PLACEHOLDER}").into();
    }
    const PG_RELAY: &str = "hostaddr=127.0.0.1 port=0 ";
    if text.starts_with("--dbname=") && text.contains(PG_RELAY) {
        return text
            .replacen(
                PG_RELAY,
                &format!("hostaddr=127.0.0.1 port={TUNNEL_PORT_PLACEHOLDER} "),
                1,
            )
            .into();
    }
    arg
}


#[cfg(all(test, unix))]
pub(crate) mod tests {
    //! Command-level tests: a manager whose workspaces have fake browse sessions (a server
    //! version, a database list), fake tools (shell scripts printing a `--version` line, read
    //! by the real probe), a keyring that counts its reads.
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;

    use super::*;
    use crate::backup::tools::{NO_TOOL_IN_FOLDER, ToolRegistry};
    use crate::backup::{Flavor, ScanEnv, ToolSource};
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::meta::TableInfo;
    use crate::driver::query::Statement;
    use crate::driver::tls::{SslConfig, SslMode, TlsState};
    use crate::driver::{
        AnySession, Canceller, DbObject, Dialect, DriverKind, ObjectRef, ResultSet, RowCount, Session,
        SessionBase, StatementOutcome,
    };
    use crate::manager::{BACKUP_DATABASE_NOT_FOUND, BACKUP_NOT_SUPPORTED};
    use crate::secrets::{MemorySecretStore, SecretKey, SecretStore};
    use crate::ssh::known_hosts::KnownHosts;
    use crate::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode, SshAuth, SshSettings};

    pub(crate) const STAMP: &str = "20261220-101500";

    #[derive(Default)]
    pub(crate) struct CountingSecrets {
        pub(crate) inner: MemorySecretStore,
        pub(crate) gets: AtomicUsize,
    }

    impl SecretStore for CountingSecrets {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)
        }
        fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.inner.get(k)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.inner.delete(k)
        }
    }

    struct NoCancel;

    #[async_trait]
    impl Canceller for NoCancel {
        async fn cancel(&self) -> AppResult<()> {
            Ok(())
        }
    }

    /// A browse connection: its server version and database list, nothing else.
    struct FakeServer {
        version: String,
        databases: Vec<String>,
    }

    fn stub<T>() -> AppResult<T> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }

    #[async_trait]
    impl SessionBase for FakeServer {
        fn server_version(&self) -> String {
            self.version.clone()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            stub()
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            stub()
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            stub()
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NoCancel)
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            stub()
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(self.databases.clone())
        }
    }

    #[async_trait]
    impl Session for FakeServer {
        fn dialect(&self) -> Dialect {
            Dialect::Postgres
        }
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            stub()
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            stub()
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            stub()
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            stub()
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            stub()
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            stub()
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            stub()
        }
    }

    pub(crate) fn fake_tool(path: &Path, output: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\necho '{output}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn no_var(_: &str) -> Option<String> {
        None
    }

    pub(crate) struct Fx {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) mgr: SessionManager,
        pub(crate) secrets: Arc<CountingSecrets>,
        pub(crate) state: BackupState,
    }

    /// Tools: `pg16/pg_dump` 16.2, `mysql80/mysqldump` 8.0.36, `maria1011/mariadb-dump`
    /// 10.11.7, all on the scan's `PATH`; no known place (empty root).
    pub(crate) fn fixture() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let tools = dir.path().join("tools");
        fake_tool(&tools.join("pg16/pg_dump"), "pg_dump (PostgreSQL) 16.2");
        fake_tool(
            &tools.join("mysql80/mysqldump"),
            "mysqldump  Ver 8.0.36 for Linux on x86_64 (MySQL Community Server - GPL)",
        );
        fake_tool(
            &tools.join("maria1011/mariadb-dump"),
            "mariadb-dump from 10.11.7-MariaDB, client 10.19 for debian-linux-gnu (x86_64)",
        );
        let path_var = std::env::join_paths(
            ["pg16", "mysql80", "maria1011"].map(|d| tools.join(d)),
        )
        .unwrap();
        let root = dir.path().join("root");
        let run = dir.path().join("run");
        std::fs::create_dir_all(&root).unwrap();
        crate::store::create_private_dir_all(&run).unwrap();
        let state = BackupState::new(
            ToolRegistry::new(dir.path().join("backup-tools.json")),
            Some(run),
            ScanEnv {
                platform: crate::backup::Platform::Linux,
                root,
                path_var: Some(path_var),
                var: no_var,
            },
        );
        let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
        let secrets = Arc::new(CountingSecrets::default());
        let mgr = SessionManager::new(
            Arc::new(store),
            secrets.clone(),
            KnownHosts {
                system: None,
                app: dir.path().join("known_hosts"),
            },
        );
        Fx {
            dir,
            mgr,
            secrets,
            state,
        }
    }

    pub(crate) fn cfg(kind: DriverKind) -> ConnectionConfig {
        ConnectionConfig {
            id: "c1".into(),
            name: "test".into(),
            color: "#888".into(),
            env_tag: EnvTag::Local,
            kind,
            host: "db.example.test".into(),
            port: 5432,
            user: "app".into(),
            database: Some("shop".into()),
            sqlite_path: None,
            password_mode: PasswordMode::Keyring,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        }
    }

    pub(crate) fn insert(fx: &Fx, id: &str, config: ConnectionConfig, version: &str, tls: TlsState) {
        let browse = AnySession::Sql(Arc::new(FakeServer {
            version: version.into(),
            databases: vec!["shop".into(), "other".into()],
        }));
        let opened = config.database.clone();
        fx.mgr
            .insert_workspace_for_tests(id, config, browse, tls, opened);
    }

    pub(crate) fn request(format: BackupFormat) -> BackupRequest {
        serde_json::from_value(serde_json::json!({
            "database": null,
            "content": "full",
            "format": format,
            "toolId": null,
            "stamp": STAMP,
        }))
        .unwrap()
    }

    async fn run(fx: &Fx, id: &str, req: &BackupRequest) -> AppResult<BackupPreview> {
        preview(&fx.mgr, &fx.state, id, req).await
    }

    #[tokio::test]
    async fn preview_picks_pg16_with_placeholders_and_the_pinned_mode() {
        let fx = fixture();
        // Saved `Prefer`, but the session negotiated TLS: the tool must require it.
        let mut c = cfg(DriverKind::Postgres);
        c.ssl.mode = SslMode::Prefer;
        insert(&fx, "w", c.clone(), "16.4 (Debian 16.4-1)", TlsState::Unverified);
        let p = run(&fx, "w", &request(BackupFormat::Custom)).await.unwrap();
        let tool = p.tool.clone().unwrap();
        assert_eq!((tool.kind, tool.version.as_str()), (ToolKind::PgDump, "16.2"));
        assert_eq!(p.flavor, Some(Flavor::Postgres));
        assert_eq!(p.server_version, "16.4 (Debian 16.4-1)");
        assert_eq!(p.file_name, format!("shop-{STAMP}.dump"));
        assert!(p.missing.is_none() && p.warnings.is_empty());
        let command = p.command.unwrap();
        assert!(command.contains("sslmode=require"), "{command}");
        assert!(!command.contains("sslmode=prefer"), "{command}");
        assert!(command.contains(PASSWORD_FILE_PLACEHOLDER), "{command}");
        assert!(command.contains(OUTPUT_FILE_PLACEHOLDER), "{command}");
        assert!(command.contains("dbname='shop'") && command.contains("--format=custom"));
        let run_dir = fx.state.run_dir().unwrap().to_string_lossy().into_owned();
        assert!(!command.contains(&run_dir), "{command}");
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 0);

        // A `Prefer` session that stayed in clear text keeps `prefer` (never stricter than it
        // could connect, never weaker than it did).
        insert(&fx, "w2", c, "16.4", TlsState::Off);
        let p = run(&fx, "w2", &request(BackupFormat::Plain)).await.unwrap();
        let command = p.command.unwrap();
        assert!(command.contains("sslmode=prefer"), "{command}");
        assert_eq!(p.file_name, format!("shop-{STAMP}.sql"));
    }

    #[tokio::test]
    async fn preview_command_has_no_secret() {
        let fx = fixture();
        let c = cfg(DriverKind::Postgres);
        let password = "p:a\\ss\"w'o#rd ;$x";
        fx.secrets
            .inner
            .set(&SecretKey::new(&c.id, crate::secrets::SecretKind::DbPassword), password)
            .unwrap();
        insert(&fx, "w", c, "16.4", TlsState::Off);
        let wire = serde_json::to_string(&run(&fx, "w", &request(BackupFormat::Custom)).await.unwrap()).unwrap();
        assert!(!wire.contains("p:a"), "{wire}");
        assert!(!wire.contains("w'o#rd"), "{wire}");
        assert_eq!(fx.secrets.gets.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn preview_without_tools_reports_missing() {
        let fx = fixture();
        insert(&fx, "w", cfg(DriverKind::Postgres), "17.2", TlsState::Off);
        let p = run(&fx, "w", &request(BackupFormat::Custom)).await.unwrap();
        assert_eq!((p.tool, p.command), (None, None));
        let missing = p.missing.unwrap();
        assert_eq!(
            (missing.kind, missing.min_version.as_str(), missing.server_version.as_str()),
            (ToolKind::PgDump, "17", "17.2")
        );
        assert_eq!(p.file_name, format!("shop-{STAMP}.dump"));
    }

    #[tokio::test]
    async fn preview_mysql_older_series_warns() {
        let fx = fixture();
        let mut c = cfg(DriverKind::MySql);
        c.port = 3306;
        insert(&fx, "my", c.clone(), "8.4.3", TlsState::Off);
        let p = run(&fx, "my", &request(BackupFormat::Plain)).await.unwrap();
        assert_eq!(p.tool.unwrap().kind, ToolKind::MysqlDump);
        assert!(p.warnings.iter().any(|w| w.contains("older than the server")), "{:?}", p.warnings);
        let command = p.command.unwrap();
        assert!(command.contains("--defaults-file=") && command.contains(PASSWORD_FILE_PLACEHOLDER));
        assert!(command.ends_with("-- shop > '<output file>'"), "{command}");
        assert!(!command.contains("--result-file"), "{command}");

        // A MySQL connection that reaches MariaDB 11.4: MariaDB's own 10.11 tool.
        insert(&fx, "ma", c, "11.4.2-MariaDB-ubu2404", TlsState::Off);
        let p = run(&fx, "ma", &request(BackupFormat::Plain)).await.unwrap();
        assert_eq!(p.flavor, Some(Flavor::Mariadb));
        assert_eq!(p.tool.unwrap().kind, ToolKind::MariadbDump);
        assert!(p.warnings.iter().any(|w| w.contains("older than the server")), "{:?}", p.warnings);
        let mut gz = request(BackupFormat::Plain);
        gz.gzip = true;
        assert_eq!(run(&fx, "ma", &gz).await.unwrap().file_name, format!("shop-{STAMP}.sql.gz"));
    }

    #[tokio::test]
    async fn preview_refuses_bad_combinations() {
        let fx = fixture();
        insert(&fx, "my", cfg(DriverKind::MySql), "8.0.36", TlsState::Off);
        let mut sqlite = cfg(DriverKind::Sqlite);
        sqlite.sqlite_path = Some("/data/app.db".into());
        insert(&fx, "lite", sqlite, "3.45.1", TlsState::NotApplicable);
        let table = ObjectRef {
            schema: None,
            name: "orders".into(),
        };
        let invalid = |r: AppResult<BackupPreview>| {
            let e = r.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid, "{e:?}");
        };
        invalid(run(&fx, "my", &request(BackupFormat::Custom)).await);
        let mut r = request(BackupFormat::Plain);
        r.mysql.create_database = true;
        r.tables = vec![table.clone()];
        invalid(run(&fx, "my", &r).await);
        let mut r = request(BackupFormat::SqliteFile);
        r.tables = vec![table];
        invalid(run(&fx, "lite", &r).await);
        let mut r = request(BackupFormat::Plain);
        r.tool_id = Some("0123456789abcdef".into());
        let e = run(&fx, "my", &r).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, TOOL_NOT_USABLE));
        let mut r = request(BackupFormat::Plain);
        r.stamp = "2026-12-20 10:15".into();
        invalid(run(&fx, "my", &r).await);
        // A tool of another family that is usable is accepted by id; a pg_dump is not.
        let tools = fx.state.tools.last_scan().unwrap();
        let pg = tools.iter().find(|t| t.kind == ToolKind::PgDump).unwrap();
        let maria = tools.iter().find(|t| t.kind == ToolKind::MariadbDump).unwrap();
        r.stamp = STAMP.into();
        r.tool_id = Some(pg.id.clone());
        invalid(run(&fx, "my", &r).await);
        r.tool_id = Some(maria.id.clone());
        let p = run(&fx, "my", &r).await.unwrap();
        assert_eq!(p.tool.unwrap().id, maria.id);
    }

    #[tokio::test]
    async fn preview_on_documents_refused() {
        let fx = fixture();
        insert(&fx, "m", cfg(DriverKind::MongoDb), "7.0.2", TlsState::Off);
        let e = run(&fx, "m", &request(BackupFormat::Plain)).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, BACKUP_NOT_SUPPORTED));
        let e = fx.mgr.backup_target("m", None).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, BACKUP_NOT_SUPPORTED));
        // Nothing was scanned for it.
        assert!(fx.state.tools.last_scan().is_none());
    }

    #[tokio::test]
    async fn sqlite_preview_has_no_tool() {
        let fx = fixture();
        let mut c = cfg(DriverKind::Sqlite);
        c.sqlite_path = Some("/data/app.db".into());
        c.database = None;
        insert(&fx, "lite", c, "3.45.1", TlsState::NotApplicable);
        let p = run(&fx, "lite", &request(BackupFormat::SqliteFile)).await.unwrap();
        assert_eq!(p.server_version, "3.45.1");
        assert_eq!((p.flavor, p.tool, p.command, p.missing), (None, None, None, None));
        assert_eq!(p.file_name, format!("app-{STAMP}.sqlite"));
        invalid_kind(run(&fx, "lite", &request(BackupFormat::Plain)).await);
    }

    fn invalid_kind(r: AppResult<BackupPreview>) {
        assert_eq!(r.unwrap_err().kind, ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn preview_names_a_database_the_server_lists() {
        let fx = fixture();
        insert(&fx, "w", cfg(DriverKind::Postgres), "16.4", TlsState::Off);
        let mut r = request(BackupFormat::Plain);
        r.database = Some("other".into());
        let p = run(&fx, "w", &r).await.unwrap();
        assert!(p.command.unwrap().contains("dbname='other'"));
        assert_eq!(p.file_name, format!("other-{STAMP}.sql"));
        r.database = Some("gone".into());
        let e = run(&fx, "w", &r).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::NotFound, BACKUP_DATABASE_NOT_FOUND));
    }

    #[tokio::test]
    async fn preview_through_ssh_shows_the_tunnel() {
        let fx = fixture();
        let mut pg = cfg(DriverKind::Postgres);
        pg.ssh = Some(SshSettings {
            host: "bastion.example.test".into(),
            port: None,
            user: None,
            auth: SshAuth::Agent,
            key_file: None,
            secret_mode: PasswordMode::None,
        });
        insert(&fx, "pg", pg.clone(), "16.4", TlsState::Off);
        let command = run(&fx, "pg", &request(BackupFormat::Plain)).await.unwrap().command.unwrap();
        assert!(
            command.contains(&format!("hostaddr=127.0.0.1 port={TUNNEL_PORT_PLACEHOLDER} "))
                && command.contains("db.example.test")
                && !command.contains("port=0"),
            "{command}"
        );
        let mut my = pg;
        my.kind = DriverKind::MySql;
        insert(&fx, "my", my, "8.0.36", TlsState::Off);
        let command = run(&fx, "my", &request(BackupFormat::Plain)).await.unwrap().command.unwrap();
        assert!(command.contains("--host=127.0.0.1"), "{command}");
        // Shown quoted (`--port='<tunnel port>'`): `display_command` quotes `<` and spaces.
        assert!(command.contains("--port=") && command.contains(TUNNEL_PORT_PLACEHOLDER), "{command}");
        assert!(!command.contains("--port=0"), "{command}");
    }

    /// #977: when `args` refuses the tool `choose` picked, the next usable tool of the same
    /// family is tried before refusing, and a warning names both; never another family, and
    /// never in place of a tool the user picked.
    #[tokio::test]
    async fn preview_falls_back_to_the_next_tool_of_the_family() {
        let fx = fixture();
        // MariaDB 10.11 through SSH; a `Prefer` session that negotiated TLS pins `Require`,
        // no CA file: mariadb-dump 10.11 cannot keep it there, MySQL's mysqldump could.
        let mut c = cfg(DriverKind::MySql);
        c.port = 3306;
        c.ssh = Some(SshSettings {
            host: "bastion.example.test".into(),
            port: None,
            user: None,
            auth: SshAuth::Agent,
            key_file: None,
            secret_mode: PasswordMode::None,
        });
        insert(&fx, "ma", c, "10.11.6-MariaDB-0+deb12u1", TlsState::Unverified);
        let e = run(&fx, "ma", &request(BackupFormat::Plain)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert!(e.message.contains("mariadb-dump 11.4 or later"), "{}", e.message);

        // An 11.4 mariadb-dump found elsewhere: used, the refused one stays listed.
        let maria114 = fx.dir.path().join("maria114");
        fake_tool(
            &maria114.join("mariadb-dump"),
            "mariadb-dump from 11.4.10-MariaDB, client 10.19 for debian-linux-gnu (x86_64)",
        );
        fx.state.add_folder(maria114).await.unwrap();
        let p = run(&fx, "ma", &request(BackupFormat::Plain)).await.unwrap();
        let tool = p.tool.clone().unwrap();
        assert_eq!((tool.kind, tool.version.as_str()), (ToolKind::MariadbDump, "11.4.10"));
        let first = p.alternatives.first().unwrap();
        assert_eq!((first.kind, first.version.as_str()), (ToolKind::MariadbDump, "10.11.7"));
        assert!(
            p.warnings.iter().any(|w| w.starts_with("mariadb-dump 10.11.7 cannot")
                && w.contains("mariadb-dump 11.4.10 is used instead")),
            "{:?}",
            p.warnings
        );
        let command = p.command.unwrap();
        assert!(command.contains("--ssl-verify-server-cert"), "{command}");
        assert!(command.contains("maria114"), "{command}");

        // Picked by the user: refused as before, no other tool instead.
        let mut r = request(BackupFormat::Plain);
        r.tool_id = Some(first.id.clone());
        let e = run(&fx, "ma", &r).await.unwrap_err();
        assert!(e.message.contains("mariadb-dump 11.4 or later"), "{}", e.message);
    }

    /// `backup_preview` reuses the last scan (the first call scans); `backup_tools` scans again.
    #[tokio::test]
    async fn preview_reuses_the_last_scan() {
        let fx = fixture();
        insert(&fx, "w", cfg(DriverKind::Postgres), "16.4", TlsState::Off);
        assert!(fx.state.tools.last_scan().is_none());
        assert!(run(&fx, "w", &request(BackupFormat::Plain)).await.unwrap().tool.is_some());
        std::fs::remove_file(fx.dir.path().join("tools/pg16/pg_dump")).unwrap();
        assert!(run(&fx, "w", &request(BackupFormat::Plain)).await.unwrap().tool.is_some());
        let state = fx.state.tools_state().await.unwrap();
        assert!(state.tools.iter().all(|t| t.kind != ToolKind::PgDump));
        assert!(run(&fx, "w", &request(BackupFormat::Plain)).await.unwrap().missing.is_some());
    }

    #[tokio::test]
    async fn tool_folders_are_added_and_removed() {
        let fx = fixture();
        let empty = fx.dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let e = fx.state.add_folder(empty).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, NO_TOOL_IN_FOLDER));
        let pg17 = fx.dir.path().join("pg17");
        fake_tool(&pg17.join("pg_dump"), "pg_dump (PostgreSQL) 17.1");
        let state = fx.state.add_folder(pg17.clone()).await.unwrap();
        assert_eq!(state.folders, [pg17.to_string_lossy().into_owned()]);
        assert_eq!(state.tools[0].source, ToolSource::Folder);
        assert_eq!(state.tools[0].version, "17.1");
        assert_eq!(state.tools.len(), 4);
        // Kept for the next start.
        let again = ToolRegistry::new(fx.dir.path().join("backup-tools.json"));
        assert_eq!(again.folders(), [pg17]);
        let e = fx.state.remove_folder(3).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let state = fx.state.remove_folder(0).await.unwrap();
        assert!(state.folders.is_empty());
        assert_eq!(state.tools.len(), 3);
        assert_eq!(state.pg_dump_min_major, crate::backup::tools::PG_DUMP_MIN_MAJOR);
    }

    #[tokio::test]
    async fn without_a_run_folder_the_commands_say_so() {
        let fx = fixture();
        let state = BackupState::new(
            ToolRegistry::new(fx.dir.path().join("x.json")),
            None,
            ScanEnv::system(),
        );
        let e = state.tools_state().await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Io, crate::backup::NO_RUN_DIR));
        let e = state.add_folder(PathBuf::from("/usr/bin")).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Io);
    }
}
