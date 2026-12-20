//! What a backup reaches (backup plan, Task 6): [`SessionManager::backup_target`], read from
//! the workspace as it is, without connecting, rebuilding a lost connection or reading the
//! keyring. The job (Task 7) uses the same target, then reads the password itself.

use std::path::PathBuf;

use super::{SessionManager, ssh_of, workspace_not_found};
use crate::backup::ServerVersion;
use crate::backup::tools::parse_server;
use crate::driver::tls::TlsState;
use crate::driver::{self, AnySession, DriverKind};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::Route;
use crate::store::ConnectionConfig;

/// Refusal of a connection that has no backup (MongoDB, Redis, SQL Server, ClickHouse).
pub const BACKUP_NOT_SUPPORTED: &str = "backup is not supported by this connection";
/// Refusal of a MySQL / MariaDB / PostgreSQL workspace that names no database.
pub const BACKUP_NEEDS_DATABASE: &str = "choose a database to back up";
/// A PostgreSQL database the server does not list (dropped meanwhile, or mistyped).
pub const BACKUP_DATABASE_NOT_FOUND: &str = "this database does not exist on the server";

/// The workspace's connection as a backup needs it.
#[derive(Debug, Clone)]
pub struct BackupTarget {
    /// The saved connection, with the database of the request applied. `ssl` holds the
    /// SAVED settings: the tool's mode is `args::PinnedTls::new(&config.ssl, tls)`.
    pub config: ConnectionConfig,
    /// The browse connection's server; None for SQLite (no dump tool).
    pub server: Option<ServerVersion>,
    /// The version text as the server (or SQLite) gave it.
    pub server_text: String,
    /// The TLS state recorded for the workspace (what its connections were pinned to).
    pub tls: TlsState,
    /// Where the tool connects (as seen from the SSH server when `through_ssh`).
    pub endpoint_host: String,
    pub endpoint_port: u16,
    pub through_ssh: bool,
    /// SQLite: the database file.
    pub sqlite_path: Option<PathBuf>,
}

impl SessionManager {
    /// The engine of an open workspace.
    pub fn workspace_kind(&self, workspace_id: &str) -> AppResult<DriverKind> {
        let st = self.state();
        let ws = st
            .workspaces
            .get(workspace_id)
            .ok_or_else(|| workspace_not_found(workspace_id))?;
        Ok(ws.config.kind)
    }

    /// What a backup of `workspace_id` reaches: the server's version read on the browse
    /// connection (never rebuilt here, so no keyring read), the database (`database`, else
    /// the workspace's current one), the endpoint and the session's recorded TLS state.
    /// `Invalid` for a connection without backup; `NotFound` for a PostgreSQL database the
    /// server does not list.
    pub async fn backup_target(
        &self,
        workspace_id: &str,
        database: Option<&str>,
    ) -> AppResult<BackupTarget> {
        let (mut config, browse, tls, current) = {
            let st = self.state();
            let ws = st
                .workspaces
                .get(workspace_id)
                .ok_or_else(|| workspace_not_found(workspace_id))?;
            (
                ws.config.clone(),
                ws.browse.clone(),
                ws.tls,
                ws.current_database().map(str::to_string),
            )
        };
        let kind = config.kind;
        let caps = driver::capabilities(kind);
        let supported = matches!(
            kind,
            DriverKind::Postgres | DriverKind::MySql | DriverKind::MariaDb | DriverKind::Sqlite
        );
        if !supported || caps.documents || caps.key_value {
            return Err(AppError::new(ErrorKind::Invalid, BACKUP_NOT_SUPPORTED));
        }
        let AnySession::Sql(session) = &browse else {
            return Err(AppError::new(ErrorKind::Invalid, BACKUP_NOT_SUPPORTED));
        };
        let server_text = session.server_version();
        let through_ssh = ssh_of(&config).is_some();
        if kind == DriverKind::Sqlite {
            let path = config
                .sqlite_path
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| AppError::new(ErrorKind::Invalid, "this SQLite connection has no file"))?;
            return Ok(BackupTarget {
                endpoint_host: String::new(),
                endpoint_port: 0,
                config,
                server: None,
                server_text,
                tls,
                through_ssh: false,
                sqlite_path: Some(path),
            });
        }
        let server = parse_server(kind, &server_text)?;
        let saved = config.database.clone().filter(|d| !d.trim().is_empty());
        let db = match database {
            Some(db) => db.to_string(),
            None => current
                .or(saved)
                .ok_or_else(|| AppError::new(ErrorKind::Invalid, BACKUP_NEEDS_DATABASE))?,
        };
        if db.is_empty() || db.contains('\0') {
            return Err(AppError::new(ErrorKind::Invalid, "invalid database name"));
        }
        if kind == DriverKind::Postgres && database.is_some() {
            let listed = session.list_databases().await?;
            if !listed.contains(&db) {
                return Err(AppError::new(ErrorKind::NotFound, BACKUP_DATABASE_NOT_FOUND));
            }
        }
        config.database = Some(db);
        Ok(BackupTarget {
            endpoint_host: config.host.clone(),
            endpoint_port: config.port,
            config,
            server: Some(server),
            server_text,
            tls,
            through_ssh,
            sqlite_path: None,
        })
    }

    /// Safe mode for a backup (`backup_start` calls it first, before the save dialog, any
    /// keyring read or process): on a workspace whose effective mode
    /// (`workspace_safe_mode`, fails closed) is not `Off`, an unconfirmed backup is refused
    /// with `ConfirmationRequired` (message `"0"`). Nothing is recorded in the history.
    pub async fn backup_guard(&self, workspace_id: &str, confirmed: bool) -> AppResult<()> {
        let mode = self.workspace_safe_mode(workspace_id).await?;
        if mode != crate::store::SafeMode::Off && !confirmed {
            return Err(AppError::new(ErrorKind::ConfirmationRequired, "0"));
        }
        Ok(())
    }

    /// The password a backup of `workspace_id` connects with, read right before the dump
    /// starts, by the rules of a new connection of the workspace (`connect_sql`): the
    /// secret the workspace holds (asked at connect), else the keyring entry while it still
    /// follows the workspace's connection (`unbind_stale_keyring`, then `bound_secret`
    /// under the identity lock). `None` for a connection without password. The caller
    /// writes it to the password file and drops it.
    pub async fn backup_password(&self, workspace_id: &str) -> AppResult<Option<String>> {
        let mut r = self.reconnect_material(workspace_id)?;
        self.unbind_stale_keyring(&mut r).await?;
        let opened = r.config.clone();
        self.resolve_password(&opened, r.password.take()).await
    }

    /// How a backup through SSH reaches the server (#316): the workspace's server as seen
    /// from the SSH server, through its live tunnel, revived (with the secret the workspace
    /// holds, else the keyring while it still follows the connection) when it died, like a
    /// new connection of the workspace. Bytes are counted into the workspace's traffic.
    /// Without SSH, the direct route (the job does not use it: the tool dials the server).
    pub async fn backup_route(&self, workspace_id: &str) -> AppResult<Route> {
        let mut r = self.reconnect_material(workspace_id)?;
        self.unbind_stale_keyring(&mut r).await?;
        let opened = r.config.clone();
        let tunnel = self
            .live_tunnel(workspace_id, &opened, &r.slot, r.ssh_secret.take(), &r.traffic)
            .await?;
        Ok(Route {
            host: opened.host,
            port: opened.port,
            traffic: r.traffic,
            tunnel,
        })
    }

    /// Puts a workspace with the given browse connection in the state, as if it had been
    /// opened (preview and job tests with fake sessions).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn insert_workspace_for_tests(
        &self,
        workspace_id: &str,
        config: ConnectionConfig,
        browse: AnySession,
        tls: TlsState,
        opened_database: Option<String>,
    ) {
        self.state().workspaces.insert(
            workspace_id.to_string(),
            super::Workspace {
                config,
                held_password: None,
                held_ssh_secret: None,
                tunnel: Default::default(),
                browse,
                browse_tunnel: None,
                browse_lost: false,
                sql_sessions: Vec::new(),
                table_info: Default::default(),
                table_info_gen: 0,
                applying: None,
                reconnecting: false,
                switching: false,
                database_epoch: 0,
                counts: Default::default(),
                pages: Default::default(),
                database: None,
                opened_database,
                traffic: Default::default(),
                measured: false,
                rate: Default::default(),
                tls,
            },
        );
    }
}
