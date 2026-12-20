//! The backup preview (backup plan Task 6) against the test servers, with the pinned test
//! tools (`TABLEMAX_TEST_TOOLS_DIR`: pg_dump 16, mysqldump 8.0, mariadb-dump 10.11) as the
//! only tools: they are added as folders, the scan's `PATH` is empty and its root an empty
//! folder. The keyring counts its reads: a preview makes none.

mod common;

use std::sync::Arc;

use common::{CountingSecrets, params_from_url};
use tablemax_lib::backup::preview::preview;
use tablemax_lib::backup::tools::ToolRegistry;
use tablemax_lib::backup::{
    BackupFormat, BackupPreview, BackupRequest, BackupState, Flavor, Platform, ScanEnv, ToolKind,
};
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};

const STAMP: &str = "20261220-101500";

struct Fx {
    mgr: SessionManager,
    secrets: Arc<CountingSecrets>,
    state: BackupState,
    _dir: tempfile::TempDir,
}

fn no_var(_: &str) -> Option<String> {
    None
}

async fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let state = BackupState::new(
        ToolRegistry::new(dir.path().join("backup-tools.json")),
        Some(run),
        ScanEnv {
            platform: Platform::current(),
            root,
            path_var: None,
            var: no_var,
        },
    );
    for folder in common::tool_folders() {
        state.add_folder(folder).await.unwrap();
    }
    let secrets = Arc::new(CountingSecrets::default());
    let mgr = SessionManager::new(
        Arc::new(ConnectionStore::open(&dir.path().join("app.db")).unwrap()),
        secrets.clone(),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    );
    Fx {
        mgr,
        secrets,
        state,
        _dir: dir,
    }
}

/// MySQL and MariaDB connections in clear text: under the default `Prefer`, a session that
/// negotiated TLS pins `Require`, which `mariadb-dump` can only keep with a CA file and no
/// relay (`args`), so the preview of a MariaDB server is refused there by design.
fn config(url: &str, kind: DriverKind) -> (ConnectionConfig, Option<String>) {
    let p = params_from_url(url, kind);
    let ssl = if kind == DriverKind::MySql {
        SslConfig {
            mode: SslMode::Disable,
            ..SslConfig::default()
        }
    } else {
        SslConfig::default()
    };
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "backup preview".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: p.host,
        port: p.port,
        user: p.user,
        database: p.database,
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let cfg = ConnectionConfig { ssl, ..cfg };
    (cfg, p.password)
}

/// Saves the connection (its password into the counting keyring) and opens it; the keyring
/// count starts at zero after the open.
async fn open(fx: &Fx, cfg: ConnectionConfig, password: Option<String>) -> String {
    let saved = fx.mgr.save_connection(cfg, password, None).await.unwrap();
    let ws = fx
        .mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id;
    fx.secrets.reset();
    ws
}

fn request(format: BackupFormat) -> BackupRequest {
    serde_json::from_value(serde_json::json!({
        "database": null,
        "content": "full",
        "format": format,
        "toolId": null,
        "stamp": STAMP,
    }))
    .unwrap()
}

async fn run(fx: &Fx, ws: &str, req: &BackupRequest) -> AppResult<BackupPreview> {
    preview(&fx.mgr, &fx.state, ws, req).await
}

#[tokio::test]
async fn preview_picks_pg16_for_pg16() {
    let fx = fixture().await;
    for url in common::pg_urls() {
        let (cfg, password) = config(&url, DriverKind::Postgres);
        let ws = open(&fx, cfg, password).await;
        let p = run(&fx, &ws, &request(BackupFormat::Custom)).await.unwrap();
        assert!(p.server_version.starts_with("16."), "{url}: {}", p.server_version);
        assert_eq!(p.flavor, Some(Flavor::Postgres));
        let tool = p.tool.unwrap();
        assert_eq!(tool.kind, ToolKind::PgDump);
        assert!(tool.version.starts_with("16."), "{}", tool.version);
        assert_eq!(p.file_name, format!("tablemax_test-{STAMP}.dump"));
        assert!(p.missing.is_none() && p.warnings.is_empty(), "{:?}", p.warnings);
        assert_eq!(fx.secrets.gets(), 0, "a preview never reads the keyring");
    }
}

#[tokio::test]
async fn preview_mysql_older_series_warns() {
    let fx = fixture().await;
    for url in common::mysql_urls() {
        let (cfg, password) = config(&url, DriverKind::MySql);
        let ws = open(&fx, cfg, password).await;
        let p = run(&fx, &ws, &request(BackupFormat::Plain)).await.unwrap();
        let tool = p.tool.clone().unwrap();
        match p.flavor {
            // MySQL 8.4 → mysqldump 8.0; MariaDB 11.4 → mariadb-dump 10.11.
            Some(Flavor::Mysql) => assert_eq!(tool.kind, ToolKind::MysqlDump, "{url}"),
            Some(Flavor::Mariadb) => assert_eq!(tool.kind, ToolKind::MariadbDump, "{url}"),
            other => panic!("{url}: {other:?}"),
        }
        assert!(
            p.warnings.iter().any(|w| w.contains("older than the server")),
            "{url}: {:?}",
            p.warnings
        );
        assert!(p.command.unwrap().ends_with("-- tablemax_test"));
        assert_eq!(fx.secrets.gets(), 0);
    }
}

#[tokio::test]
async fn preview_command_has_placeholders_and_no_secret() {
    let fx = fixture().await;
    let urls = common::pg_urls()
        .into_iter()
        .map(|u| (u, DriverKind::Postgres))
        .chain(common::mysql_urls().into_iter().map(|u| (u, DriverKind::MySql)));
    for (url, kind) in urls {
        let (cfg, password) = config(&url, kind);
        let password = password.expect("the test URLs carry a password");
        let ws = open(&fx, cfg, Some(password.clone())).await;
        let format = if kind == DriverKind::Postgres {
            BackupFormat::Custom
        } else {
            BackupFormat::Plain
        };
        let p = run(&fx, &ws, &request(format)).await.unwrap();
        let command = p.command.unwrap();
        let tool_path = p.tool.unwrap().path;
        assert!(command.contains("<password file>"), "{command}");
        assert!(command.contains("<output file>"), "{command}");
        // The test password (`tablemax`) is also in the test database's name and may be in
        // the tools' folder: both are left out of the check.
        let rest = command.replace(&tool_path, "").replace("tablemax_test", "");
        assert!(!rest.contains(&password), "{url}: the password is in the command");
        let run_dir = fx.state.run_dir().unwrap().to_string_lossy().into_owned();
        assert!(!command.contains(&run_dir), "{command}");
        assert_eq!(fx.secrets.gets(), 0);
    }
}

#[tokio::test]
async fn preview_without_tools_reports_missing() {
    let fx = fixture().await;
    // The same servers with no tool folder at all.
    let dir = tempfile::tempdir().unwrap();
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    let empty = BackupState::new(
        ToolRegistry::new(dir.path().join("t.json")),
        Some(run),
        ScanEnv {
            platform: Platform::current(),
            root: dir.path().to_path_buf(),
            path_var: None,
            var: no_var,
        },
    );
    let url = &common::pg_urls()[0];
    let (cfg, password) = config(url, DriverKind::Postgres);
    let ws = open(&fx, cfg, password).await;
    let p = preview(&fx.mgr, &empty, &ws, &request(BackupFormat::Custom))
        .await
        .unwrap();
    assert_eq!((p.tool, p.command), (None, None));
    let missing = p.missing.unwrap();
    assert_eq!(missing.kind, ToolKind::PgDump);
    assert_eq!(missing.min_version, "16");
}

#[tokio::test]
async fn preview_refuses_bad_combinations() {
    let fx = fixture().await;
    let (cfg, password) = config(&common::mysql_urls()[0], DriverKind::MySql);
    let ws = open(&fx, cfg, password).await;
    let invalid = |r: AppResult<BackupPreview>| assert_eq!(r.unwrap_err().kind, ErrorKind::Invalid);
    invalid(run(&fx, &ws, &request(BackupFormat::Custom)).await);
    let mut r = request(BackupFormat::Plain);
    r.mysql.create_database = true;
    r.tables = vec![tablemax_lib::driver::ObjectRef {
        schema: None,
        name: "t".into(),
    }];
    invalid(run(&fx, &ws, &r).await);
    let mut r = request(BackupFormat::Plain);
    r.tool_id = Some("0123456789abcdef".into());
    invalid(run(&fx, &ws, &r).await);
    let mut r = request(BackupFormat::Plain);
    r.stamp = "today".into();
    invalid(run(&fx, &ws, &r).await);
}

#[tokio::test]
async fn sqlite_preview_has_no_tool() {
    let fx = fixture().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("shop.db");
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch("CREATE TABLE t(x)")
        .unwrap();
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "backup preview sqlite".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind: DriverKind::Sqlite,
        host: String::new(),
        port: 0,
        user: String::new(),
        database: None,
        sqlite_path: Some(file.to_string_lossy().into_owned()),
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let ws = open(&fx, cfg, None).await;
    let p = run(&fx, &ws, &request(BackupFormat::SqliteFile)).await.unwrap();
    assert!(p.server_version.starts_with("3."), "{}", p.server_version);
    assert_eq!((p.flavor, p.tool, p.command), (None, None, None));
    assert_eq!(p.file_name, format!("shop-{STAMP}.sqlite"));
    let mut r = request(BackupFormat::SqliteFile);
    r.tables = vec![tablemax_lib::driver::ObjectRef {
        schema: None,
        name: "t".into(),
    }];
    assert_eq!(run(&fx, &ws, &r).await.unwrap_err().kind, ErrorKind::Invalid);
}
