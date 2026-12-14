use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::driver::DriverKind;
use crate::driver::tls::{SslConfig, SslMode, default_ssl_mode_for};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::secrets::{SecretKey, SecretKind, SecretStore};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EnvTag {
    Local,
    Dev,
    Staging,
    Prod,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PasswordMode {
    Keyring,
    Ask,
    None,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SshAuth {
    Password,
    Key,
    Agent,
}

/// Safe mode of a connection (see `safety.rs`): which statements need a confirmation
/// before anything of their batch is sent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SafeMode {
    /// Nothing is confirmed.
    Off,
    /// Every statement is confirmed.
    ConfirmAll,
    /// Every statement not recognised as a read is confirmed.
    ConfirmWrites,
}

/// SSH tunnel settings of a connection. Contains no secret fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshSettings {
    /// A `~/.ssh/config` alias or a host name.
    pub host: String,
    /// Overrides the config's `Port` (default 22).
    pub port: Option<u16>,
    /// Overrides the config's `User`.
    pub user: Option<String>,
    pub auth: SshAuth,
    /// Private key for `Key` auth; else the config's `IdentityFile` or `~/.ssh/id_*`.
    pub key_file: Option<String>,
    /// Where the SSH password (`Password`) or key passphrase (`Key`) lives; always
    /// `None` for `Agent`.
    pub secret_mode: PasswordMode,
}

impl SshSettings {
    /// The keyring entry of this auth method's secret (`None` for the agent).
    pub fn secret_kind(&self) -> Option<SecretKind> {
        match self.auth {
            SshAuth::Password => Some(SecretKind::SshPassword),
            SshAuth::Key => Some(SecretKind::SshPassphrase),
            SshAuth::Agent => None,
        }
    }

    /// Auth message for a missing secret of this auth method.
    pub fn secret_required(&self) -> AppError {
        let what = match self.auth {
            SshAuth::Key => "ssh passphrase required",
            SshAuth::Password | SshAuth::Agent => "ssh password required",
        };
        AppError::new(ErrorKind::Auth, what)
    }
}

/// How a MongoDB connection authenticates (SCRAM, or PLAIN for LDAP).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum MongoAuth {
    /// The server's choice (SCRAM-SHA-256, else SCRAM-SHA-1).
    #[default]
    Default,
    ScramSha1,
    ScramSha256,
    Plain,
}

/// MongoDB-only connection settings. `ConnectionConfig::host`/`port` hold the first host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MongoSettings {
    /// `mongodb+srv://`: `host` is the SRV name and `port` is unused.
    pub srv: bool,
    /// The hosts after the first one, as `host:port`.
    pub extra_hosts: Vec<String>,
    /// Authentication database; `None`: the connection's database, else `admin`
    /// (`$external` for PLAIN).
    pub auth_source: Option<String>,
    pub auth_mechanism: MongoAuth,
    pub replica_set: Option<String>,
    /// The advanced URI options that are kept (see `mongoUri.ts`), in order.
    pub options: Vec<(String, String)>,
}

/// Redis-only connection settings (spec R7). A missing field takes its default.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RedisSettings {
    /// Splits key names into the namespace tree of the sidebar; `""` = a flat list. No
    /// `\`, 8 characters at most (checked by the session manager).
    pub separator: String,
}

impl Default for RedisSettings {
    fn default() -> Self {
        Self {
            separator: ":".into(),
        }
    }
}

/// Persisted connection settings. Contains no secret fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionConfig {
    pub id: String,
    pub name: String,
    pub color: String,
    pub env_tag: EnvTag,
    pub kind: DriverKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub database: Option<String>,
    pub sqlite_path: Option<String>,
    pub password_mode: PasswordMode,
    pub group: Option<String>,
    /// Absent from Plan 1 configs: `Prefer`.
    #[serde(default)]
    pub ssl: SslConfig,
    /// Database reached through this SSH server (`host`/`port` as seen from it).
    #[serde(default)]
    pub ssh: Option<SshSettings>,
    /// `None` ("Default (by environment)", and every config saved before safe mode
    /// existed): `safety::effective_safe_mode` derives it from `env_tag`.
    #[serde(default)]
    pub safe_mode: Option<SafeMode>,
    /// MongoDB settings; `None` for the other drivers and for every config saved before.
    #[serde(default)]
    pub mongo: Option<MongoSettings>,
    /// Redis settings; `None` for the other drivers and for every config saved before
    /// (a Redis config without them uses the defaults).
    #[serde(default)]
    pub redis: Option<RedisSettings>,
}

pub struct ConnectionStore {
    conn: Mutex<Connection>,
}

/// The migrations of `app.db`, in order: entry `i` takes `PRAGMA user_version` from `i`
/// to `i + 1`, in one transaction. A new one is appended (never edit, reorder or remove
/// one) and stays additive, so the data of an older build keeps working.
const MIGRATIONS: &[&str] = &[
    // 1: saved connections (no secrets).
    "CREATE TABLE IF NOT EXISTS connections(
         id TEXT PRIMARY KEY,
         name TEXT NOT NULL,
         config_json TEXT NOT NULL
     );",
    // 2 (Plan 4): query history and the restorable session.
    "CREATE TABLE IF NOT EXISTS query_history(
         id INTEGER PRIMARY KEY,
         connection_id TEXT NOT NULL,
         sql TEXT NOT NULL,
         executed_at INTEGER NOT NULL,
         elapsed_ms INTEGER,
         rows INTEGER,
         error TEXT
     );
     CREATE INDEX IF NOT EXISTS query_history_by_connection
         ON query_history(connection_id, executed_at DESC);
     CREATE TABLE IF NOT EXISTS session_state(
         id INTEGER PRIMARY KEY CHECK (id = 1),
         version INTEGER NOT NULL,
         json TEXT NOT NULL,
         saved_at INTEGER NOT NULL
     );",
    // 3: metrics boards (`boards.rs`), one validated JSON document per board, names unique
    // per connection; the UNIQUE index also serves lookups by connection.
    "CREATE TABLE IF NOT EXISTS boards(
         id TEXT PRIMARY KEY,
         connection_id TEXT NOT NULL,
         name TEXT NOT NULL,
         json TEXT NOT NULL,
         updated_at INTEGER NOT NULL,
         UNIQUE(connection_id, name)
     );",
    // 4: recent and favorite queries of a document collection (`mongo_queries.rs`), per
    // connection + database + collection (exact strings); favorite names unique there.
    "CREATE TABLE IF NOT EXISTS mongo_queries(
         id INTEGER PRIMARY KEY,
         connection_id TEXT NOT NULL,
         \"database\" TEXT NOT NULL,
         collection TEXT NOT NULL,
         query_json TEXT NOT NULL,
         favorite_name TEXT,
         used_at INTEGER NOT NULL
     );
     CREATE INDEX IF NOT EXISTS mongo_queries_by_collection
         ON mongo_queries(connection_id, \"database\", collection, used_at);
     CREATE UNIQUE INDEX IF NOT EXISTS mongo_queries_favorite_names
         ON mongo_queries(connection_id, \"database\", collection, favorite_name)
         WHERE favorite_name IS NOT NULL;",
];

/// The `user_version` the migrations bring `app.db` to.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;

fn io_err(e: impl std::fmt::Display) -> AppError {
    AppError::new(ErrorKind::Io, format!("connection store: {e}"))
}

/// `create_dir_all` whose new folders are owner-only (0700) on Unix.
pub(crate) fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(0o700);
    }
    b.create(path)
}

/// Makes `path` owner-only (0600) on Unix; a no-op elsewhere. A file system without
/// permission support (EPERM / ENOTSUP, e.g. some FUSE or vfat mounts) must not make the
/// app unusable: those refusals are ignored, any other error is returned.
pub(crate) fn make_file_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tolerate_no_chmod(std::fs::set_permissions(
            path,
            std::fs::Permissions::from_mode(0o600),
        ))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// EPERM (1) / ENOTSUP (95 on Linux, 45 on macOS and the BSDs) from a chmod: the file
/// system cannot change modes, so the default stays. Everything else is a real error.
/// Unix only, like the chmod it filters.
#[cfg(unix)]
fn tolerate_no_chmod(r: std::io::Result<()>) -> std::io::Result<()> {
    const EPERM: i32 = 1;
    const ENOTSUP: i32 = if cfg!(target_os = "linux") { 95 } else { 45 };
    match r {
        Err(e)
            if e.kind() == std::io::ErrorKind::Unsupported
                || matches!(e.raw_os_error(), Some(EPERM) | Some(ENOTSUP)) =>
        {
            Ok(())
        }
        other => other,
    }
}

impl ConnectionStore {
    /// Opens (creating it if needed) the store at `path`. On Unix the file is owner-only
    /// (0600) and a missing folder is created owner-only (0700): app.db holds the
    /// history and the session, which may contain values the user typed. Deleted rows
    /// are overwritten (`secure_delete`), so clearing the history really erases it.
    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            create_private_dir_all(parent).map_err(io_err)?;
        }
        if !path.exists() {
            // Created empty first so that it never exists with the default mode.
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            o.open(path).map_err(io_err)?;
        }
        make_file_private(path).map_err(io_err)?;
        let conn = Connection::open(path).map_err(io_err)?;
        conn.execute_batch("PRAGMA secure_delete = ON;")
            .map_err(io_err)?;
        Self::migrate(&conn)?;
        Self::drop_orphans(&conn);
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Runs the migrations `app.db` has not seen yet, each in its own transaction. A
    /// `user_version` higher than this build knows (a newer build's file) is left alone.
    fn migrate(conn: &Connection) -> AppResult<()> {
        let v: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(io_err)?;
        let done = usize::try_from(v).unwrap_or(0);
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(done) {
            let tx = conn.unchecked_transaction().map_err(io_err)?;
            tx.execute_batch(sql).map_err(io_err)?;
            tx.pragma_update(None, "user_version", i as i64 + 1)
                .map_err(io_err)?;
            tx.commit().map_err(io_err)?;
        }
        Ok(())
    }

    /// Boards and document queries whose connection is gone (an older build deleted the
    /// connection and left them) are deleted. Best effort: a file this build cannot clean
    /// still opens.
    fn drop_orphans(conn: &Connection) {
        let _ = conn.execute(
            "DELETE FROM boards WHERE connection_id NOT IN (SELECT id FROM connections)",
            [],
        );
        let _ = conn.execute(
            "DELETE FROM mongo_queries WHERE connection_id NOT IN (SELECT id FROM connections)",
            [],
        );
    }

    /// Runs `f` on the store's connection (blocking; callers use `spawn_blocking`).
    pub fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
        let conn = self.lock()?;
        f(&conn)
    }

    fn lock(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.conn.lock().map_err(|_| io_err("store lock poisoned"))
    }

    /// Parses a stored config. A config saved before SSL settings existed (no `ssl`
    /// key) gets the default mode for its host (`default_ssl_mode_for`), not the serde
    /// default: a remote host must not silently switch to unverified TLS. SQLite has
    /// no TLS and keeps the default.
    fn parse(json: &str) -> AppResult<ConnectionConfig> {
        let value: serde_json::Value = serde_json::from_str(json).map_err(io_err)?;
        let legacy = value.get("ssl").is_none();
        let mut cfg: ConnectionConfig = serde_json::from_value(value).map_err(io_err)?;
        if legacy && cfg.kind != DriverKind::Sqlite {
            cfg.ssl.mode = default_ssl_mode_for(cfg.kind, &cfg.host, cfg.ssh.is_some());
        }
        Ok(cfg)
    }

    pub fn list(&self) -> AppResult<Vec<ConnectionConfig>> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare("SELECT config_json FROM connections ORDER BY name COLLATE NOCASE, id")
            .map_err(io_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(io_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(Self::parse(&row.map_err(io_err)?)?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> AppResult<ConnectionConfig> {
        let conn = self.lock()?;
        let json: Option<String> = conn
            .query_row(
                "SELECT config_json FROM connections WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()
            .map_err(io_err)?;
        match json {
            Some(j) => Self::parse(&j),
            None => Err(AppError::new(
                ErrorKind::NotFound,
                format!("connection {id} not found"),
            )),
        }
    }

    pub fn upsert(&self, cfg: &ConnectionConfig) -> AppResult<()> {
        let json = serde_json::to_string(cfg).map_err(io_err)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO connections(id, name, config_json) VALUES(?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, config_json = excluded.config_json",
            params![cfg.id, cfg.name, json],
        )
        .map_err(io_err)?;
        Ok(())
    }

    /// True when a connection `id` is saved.
    pub fn exists(&self, id: &str) -> AppResult<bool> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM connections WHERE id = ?1)",
            params![id],
            |r| r.get(0),
        )
        .map_err(io_err)
    }

    /// Deletes the connection, its workspaces in the stored session, its boards, its
    /// history and its document queries, in one transaction.
    pub fn delete(&self, id: &str) -> AppResult<()> {
        let conn = self.lock()?;
        let tx = conn.unchecked_transaction().map_err(io_err)?;
        // Its workspaces leave the stored session first (their tabs may hold SQL text the
        // user typed); on failure the connection stays, so the delete can be retried.
        crate::session_state::forget_connection(&tx, id)?;
        // Its boards go with it (their queries may hold values, like the history).
        tx.execute("DELETE FROM boards WHERE connection_id = ?1", params![id])
            .map_err(io_err)?;
        tx.execute("DELETE FROM connections WHERE id = ?1", params![id])
            .map_err(io_err)?;
        // The history of a connection goes with it (it may hold sensitive values).
        tx.execute(
            "DELETE FROM query_history WHERE connection_id = ?1",
            params![id],
        )
        .map_err(io_err)?;
        // So do its recent and favorite document queries (no foreign key: app.db does not
        // turn `foreign_keys` on).
        tx.execute(
            "DELETE FROM mongo_queries WHERE connection_id = ?1",
            params![id],
        )
        .map_err(io_err)?;
        tx.commit().map_err(io_err)
    }
}

/// True when both configs designate the same server account, reached through the same
/// SSH target with the same TLS settings (the import's duplicate check). Whether a stored
/// keyring secret may be used for an edited config is `secret_follows`.
pub fn same_identity(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    same_target(a, b) && a.ssl == b.ssl
}

/// The strength of a TLS mode, weakest first (libpq's order): `disable` sends in clear,
/// `prefer` may fall back to clear, `require` encrypts without checking the certificate,
/// `verify-ca` checks the chain, `verify-full` the chain and the host name.
fn tls_rank(mode: SslMode) -> u8 {
    match mode {
        SslMode::Disable => 0,
        SslMode::Prefer => 1,
        SslMode::Require => 2,
        SslMode::VerifyCa => 3,
        SslMode::VerifyFull => 4,
    }
}

/// Whether `next`'s TLS settings may accept a server that `stored`'s refused (#597): a
/// weaker mode, or another CA file while `stored` verifies certificates (a CA file
/// replaces the system roots, `tls::root_store`: changing it, or going back to the system
/// roots, trusts other servers). A stronger mode or another client certificate or key
/// accepts no server the stored settings refused.
fn tls_weaker(stored: &SslConfig, next: &SslConfig) -> bool {
    tls_rank(next.mode) < tls_rank(stored.mode)
        || (tls_rank(stored.mode) >= tls_rank(SslMode::VerifyCa) && next.ca_file != stored.ca_file)
}

/// Whether the stored keyring secret `kind` of `stored` may be used for (and kept by) the
/// config `next` (#597). Always the same server account through the same SSH target
/// (`same_target`); then:
/// - an SSH secret goes to the SSH server, which the database's TLS does not protect: TLS
///   is not part of its rule;
/// - the DB password follows TLS settings that accept no server the stored ones refused
///   (`tls_weaker`). Otherwise it is released only by the user typing it again (a typed
///   password is the user's own, sent where the form says): a mode lowered by a URL, an
///   import or a prompt never sends the stored password to a server it was not stored
///   for (#567).
pub fn secret_follows(stored: &ConnectionConfig, next: &ConnectionConfig, kind: SecretKind) -> bool {
    same_target(stored, next)
        && (kind != SecretKind::DbPassword || !tls_weaker(&stored.ssl, &next.ssl))
}

/// True when both configs designate the same server account through the same SSH target,
/// whatever their TLS settings. For MongoDB the servers are the whole topology (SRV record
/// or not, the other hosts) and the account includes how the password is sent (SCRAM, or
/// PLAIN, which sends it in clear inside the connection), #597.
pub fn same_target(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    let mongo = |c: &ConnectionConfig| {
        c.mongo
            .as_ref()
            .map(|m| (m.srv, m.extra_hosts.clone(), m.auth_mechanism))
    };
    mongo(a) == mongo(b)
        && a.kind == b.kind
        && a.host == b.host
        && a.port == b.port
        && a.user == b.user
        && a.database == b.database
        && a.sqlite_path == b.sqlite_path
        && match (&a.ssh, &b.ssh) {
            (None, None) => true,
            (Some(x), Some(y)) => {
                x.host == y.host
                    && x.port == y.port
                    && x.user == y.user
                    && x.auth == y.auth
                    && x.key_file == y.key_file
            }
            _ => false,
        }
}

/// Saves `cfg` (assigning an id when empty), its DB password per `password_mode` and
/// its SSH secret per `ssh.secret_mode` (`SshPassword` for password auth,
/// `SshPassphrase` for key auth; the other kind is removed, and both are removed
/// without SSH or with the agent).
///
/// Keyring mode without a new secret keeps the stored one, but only when it follows the
/// edit (`secret_follows`); otherwise the secret is required again (Auth "password
/// required", then "ssh password required" / "ssh passphrase required"; nothing is
/// modified), so a secret never follows an edit to another host, account or SSH server,
/// nor the DB password TLS settings that accept a server the stored ones refused.
///
/// SQLite has no password nor tunnel: the mode is forced to `None`, `ssh` is dropped,
/// any secret is ignored and the keyring is never required (stale secrets are removed
/// best-effort).
///
/// A new connection (empty id) owns no secret yet: nothing is removed, so saving one
/// without secrets never needs the keyring.
pub fn save_connection(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    mut cfg: ConnectionConfig,
    password: Option<String>,
    ssh_secret: Option<String>,
) -> AppResult<ConnectionConfig> {
    if cfg.kind == DriverKind::Sqlite {
        cfg.password_mode = PasswordMode::None;
        cfg.ssh = None;
        if cfg.id.is_empty() {
            cfg.id = uuid::Uuid::new_v4().to_string();
        } else {
            for kind in SecretKind::ALL {
                let _ = secrets.delete(&SecretKey::new(cfg.id.clone(), kind));
            }
        }
        store.upsert(&cfg)?;
        return Ok(cfg);
    }
    if let Some(ssh) = cfg.ssh.as_mut()
        && ssh.auth == SshAuth::Agent
    {
        ssh.secret_mode = PasswordMode::None;
    }
    let keeps_db = cfg.password_mode == PasswordMode::Keyring && password.is_none();
    let keeps_ssh = cfg
        .ssh
        .as_ref()
        .is_some_and(|s| s.secret_mode == PasswordMode::Keyring && ssh_secret.is_none());
    let fresh = cfg.id.is_empty();
    if fresh {
        cfg.id = uuid::Uuid::new_v4().to_string();
    } else if keeps_db || keeps_ssh {
        match store.get(&cfg.id) {
            Ok(stored) => {
                let follows = |kind| secret_follows(&stored, &cfg, kind);
                if keeps_db && !follows(SecretKind::DbPassword) {
                    return Err(AppError::new(ErrorKind::Auth, "password required"));
                }
                // An SSH secret follows the same target whatever the TLS mode.
                if let Some(ssh) = &cfg.ssh
                    && keeps_ssh
                    && !follows(SecretKind::SshPassword)
                {
                    return Err(ssh.secret_required());
                }
            }
            Err(e) if e.kind == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    let key = SecretKey::new(cfg.id.clone(), SecretKind::DbPassword);
    match (cfg.password_mode, password) {
        (PasswordMode::Keyring, Some(pw)) => secrets.set(&key, &pw)?,
        (PasswordMode::Keyring, None) => {}
        _ if fresh => {}
        _ => secrets.delete(&key)?,
    }
    let own = cfg.ssh.as_ref().and_then(SshSettings::secret_kind);
    for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
        let key = SecretKey::new(cfg.id.clone(), kind);
        let mode = cfg.ssh.as_ref().map(|s| s.secret_mode);
        match (own == Some(kind), mode, &ssh_secret) {
            (true, Some(PasswordMode::Keyring), Some(secret)) => secrets.set(&key, secret)?,
            (true, Some(PasswordMode::Keyring), None) => {}
            _ if fresh => {}
            _ => secrets.delete(&key)?,
        }
    }
    store.upsert(&cfg)?;
    Ok(cfg)
}

pub fn delete_connection(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    id: &str,
) -> AppResult<()> {
    // SQLite connections never own a secret: clean up best-effort, never block on the keyring.
    let sqlite = matches!(store.get(id), Ok(c) if c.kind == DriverKind::Sqlite);
    // Attempt every kind even if one fails; keep the row so the user can retry.
    let mut first_err: Option<AppError> = None;
    for kind in SecretKind::ALL {
        if let Err(e) = secrets.delete(&SecretKey::new(id, kind)) {
            first_err.get_or_insert(e);
        }
    }
    if let Some(e) = first_err
        && !sqlite
    {
        return Err(e);
    }
    store.delete(id)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tls::SslMode;
    use crate::secrets::MemorySecretStore;

    fn cfg(name: &str, mode: PasswordMode) -> ConnectionConfig {
        ConnectionConfig {
            id: String::new(),
            name: name.into(),
            color: "#fff".into(),
            env_tag: EnvTag::Dev,
            kind: DriverKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: "u".into(),
            database: Some("d".into()),
            sqlite_path: None,
            password_mode: mode,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        }
    }

    fn ssh_settings(auth: SshAuth, mode: PasswordMode) -> SshSettings {
        SshSettings {
            host: "bastion.example.com".into(),
            port: Some(22),
            user: Some("deploy".into()),
            auth,
            key_file: (auth == SshAuth::Key).then(|| "/home/u/.ssh/id_ed25519".into()),
            secret_mode: mode,
        }
    }

    fn ssh_cfg(auth: SshAuth) -> ConnectionConfig {
        let mut c = cfg("tunnelled", PasswordMode::Keyring);
        c.ssh = Some(ssh_settings(auth, PasswordMode::Keyring));
        c
    }

    fn open(dir: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::open(&dir.path().join("sub").join("app.db")).unwrap()
    }

    #[test]
    fn delete_is_one_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let c = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        store
            .with_conn(|c| c.execute_batch("DROP TABLE query_history").map_err(io_err))
            .unwrap();
        assert!(store.delete(&c.id).is_err());
        assert_eq!(
            store.get(&c.id).unwrap().name,
            "a",
            "the history delete failed: the row stays"
        );
    }

    #[test]
    fn save_roundtrip_and_sorted_list() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let b = save_connection(&store, &sec, cfg("b", PasswordMode::Ask), None, None).unwrap();
        let a = save_connection(&store, &sec, cfg("A", PasswordMode::Ask), None, None).unwrap();
        assert!(!a.id.is_empty() && a.id != b.id);
        let names: Vec<_> = store.list().unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["A", "b"]);
        assert_eq!(store.get(&b.id).unwrap(), b);
    }

    #[test]
    fn password_goes_to_secret_store_not_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("s3cr3t-PW".into()),
            None,
        )
        .unwrap();
        assert_eq!(
            sec.get(&SecretKey::new(saved.id.clone(), SecretKind::DbPassword))
                .unwrap()
                .as_deref(),
            Some("s3cr3t-PW")
        );
        drop(store);
        let needle = b"s3cr3t-PW";
        let mut files = 0;
        for e in std::fs::read_dir(path.parent().unwrap()).unwrap() {
            let bytes = std::fs::read(e.unwrap().path()).unwrap();
            files += 1;
            assert!(!bytes.windows(needle.len()).any(|w| w == needle));
        }
        assert!(files >= 1);
    }

    #[test]
    fn keyring_mode_without_password_keeps_existing_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let mut again = saved.clone();
        again.name = "renamed".into();
        save_connection(&store, &sec, again, None, None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        assert_eq!(store.get(&saved.id).unwrap().name, "renamed");
    }

    #[test]
    fn save_connection_with_changed_identity_requires_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        type Edit = fn(&mut ConnectionConfig);
        let edits: [Edit; 7] = [
            |c| c.host = "127.0.0.2".into(),
            |c| c.port = 5433,
            |c| c.user = "other".into(),
            |c| c.database = Some("other".into()),
            |c| c.kind = DriverKind::MySql,
            |c| c.sqlite_path = Some("/tmp/x.db".into()),
            // A weaker TLS mode not lowered by the user must not reuse the stored password.
            |c| c.ssl.mode = SslMode::Disable,
        ];
        for edit in edits {
            let mut changed = saved.clone();
            changed.name = "renamed".into();
            edit(&mut changed);
            let err = save_connection(&store, &sec, changed, None, None).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Auth);
            assert_eq!(err.message, "password required");
            assert_eq!(
                store.get(&saved.id).unwrap(),
                saved,
                "row must be unchanged"
            );
            assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        }
        // With a new password the edit goes through and the secret is replaced.
        let mut changed = saved.clone();
        changed.host = "127.0.0.2".into();
        save_connection(&store, &sec, changed.clone(), Some("pw2".into()), None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), changed);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw2"));
    }

    #[test]
    fn switching_to_ask_mode_deletes_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        let mut ask = saved.clone();
        ask.password_mode = PasswordMode::Ask;
        save_connection(&store, &sec, ask, None, None).unwrap();
        assert_eq!(
            sec.get(&SecretKey::new(saved.id, SecretKind::DbPassword))
                .unwrap(),
            None
        );
    }

    #[test]
    fn delete_connection_removes_all_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            cfg("x", PasswordMode::Keyring),
            Some("pw".into()),
            None,
        )
        .unwrap();
        for k in SecretKind::ALL {
            sec.set(&SecretKey::new(saved.id.clone(), k), "v").unwrap();
        }
        delete_connection(&store, &sec, &saved.id).unwrap();
        for k in SecretKind::ALL {
            assert_eq!(sec.get(&SecretKey::new(saved.id.clone(), k)).unwrap(), None);
        }
        assert_eq!(store.get(&saved.id).unwrap_err().kind, ErrorKind::NotFound);
    }

    // Unix only: Windows has no file modes and make_file_private does no chmod there (the
    // profile's ACLs keep the files private, spec distribution §5, decision 5).
    #[cfg(unix)]
    #[test]
    fn chmod_refused_by_the_file_system_is_tolerated() {
        use std::io::{Error, ErrorKind as IoKind};
        assert!(tolerate_no_chmod(Err(Error::from_raw_os_error(1))).is_ok());
        // This system's ENOTSUP: 95 on Linux, 45 on macOS.
        assert!(tolerate_no_chmod(Err(Error::from_raw_os_error(libc::ENOTSUP))).is_ok());
        assert!(tolerate_no_chmod(Err(Error::from(IoKind::Unsupported))).is_ok());
        assert!(tolerate_no_chmod(Ok(())).is_ok());
        // Not found, EACCES, EIO... stay fatal.
        for code in [2, 13, 5] {
            assert!(
                tolerate_no_chmod(Err(Error::from_raw_os_error(code))).is_err(),
                "{code}"
            );
        }
    }

    #[test]
    fn get_missing_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        assert_eq!(store.get("nope").unwrap_err().kind, ErrorKind::NotFound);
    }

    #[test]
    fn serde_shape_is_camel_case_without_secrets() {
        let v = serde_json::to_value(cfg("x", PasswordMode::Keyring)).unwrap();
        assert_eq!(v["envTag"], "dev");
        assert_eq!(v["passwordMode"], "keyring");
        assert_eq!(v["kind"], "postgres");
        assert!(v.get("password").is_none());
    }

    struct FailingDelete {
        inner: MemorySecretStore,
        fail: SecretKind,
        attempted: Mutex<Vec<SecretKind>>,
    }

    impl SecretStore for FailingDelete {
        fn available(&self) -> bool {
            true
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)
        }
        fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
            self.inner.get(k)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.attempted.lock().unwrap().push(k.kind);
            if k.kind == self.fail {
                return Err(AppError::new(ErrorKind::Secret, "boom"));
            }
            self.inner.delete(k)
        }
    }

    /// A keyring that is unavailable: every call fails.
    struct BrokenSecrets;

    impl SecretStore for BrokenSecrets {
        fn available(&self) -> bool {
            false
        }
        fn set(&self, _: &SecretKey, _: &str) -> AppResult<()> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
        fn get(&self, _: &SecretKey) -> AppResult<Option<String>> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
        fn delete(&self, _: &SecretKey) -> AppResult<()> {
            Err(AppError::new(ErrorKind::Secret, "no keyring"))
        }
    }

    fn sqlite_cfg(mode: PasswordMode) -> ConnectionConfig {
        let mut c = cfg("lite", mode);
        c.kind = DriverKind::Sqlite;
        c.host = String::new();
        c.port = 0;
        c.user = String::new();
        c.database = None;
        c.sqlite_path = Some("/tmp/x.db".into());
        c
    }

    #[test]
    fn sqlite_save_never_needs_the_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        // Even a keyring-mode config with a typed password: nothing is stored.
        let saved = save_connection(
            &store,
            &BrokenSecrets,
            sqlite_cfg(PasswordMode::Keyring),
            Some("ignored".into()),
            None,
        )
        .unwrap();
        assert_eq!(saved.password_mode, PasswordMode::None);
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        // Re-saving an existing SQLite connection (also with a changed path) works too.
        let mut again = saved.clone();
        again.sqlite_path = Some("/tmp/y.db".into());
        again.password_mode = PasswordMode::Keyring;
        let again = save_connection(&store, &BrokenSecrets, again, None, None).unwrap();
        assert_eq!(again.password_mode, PasswordMode::None);
        assert_eq!(
            store.get(&saved.id).unwrap().sqlite_path.as_deref(),
            Some("/tmp/y.db")
        );
    }

    #[test]
    fn sqlite_save_drops_a_stale_password() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = sqlite_cfg(PasswordMode::None);
        c.id = "lite-id".into();
        let key = SecretKey::new("lite-id", SecretKind::DbPassword);
        sec.set(&key, "stale").unwrap();
        save_connection(&store, &sec, c, Some("typed".into()), None).unwrap();
        assert_eq!(sec.get(&key).unwrap(), None);
    }

    #[test]
    fn delete_connection_keeps_row_when_secret_delete_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = FailingDelete {
            inner: MemorySecretStore::new(),
            fail: SecretKind::DbPassword,
            attempted: Mutex::new(vec![]),
        };
        let mut saved = cfg("x", PasswordMode::Ask);
        saved.id = "fixed-id".into();
        store.upsert(&saved).unwrap();
        for k in SecretKind::ALL {
            sec.inner
                .set(&SecretKey::new(saved.id.clone(), k), "v")
                .unwrap();
        }
        let err = delete_connection(&store, &sec, &saved.id).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
        assert!(store.get(&saved.id).is_ok());
        assert_eq!(*sec.attempted.lock().unwrap(), SecretKind::ALL.to_vec());
        assert_eq!(
            sec.inner
                .get(&SecretKey::new(saved.id.clone(), SecretKind::SshPassword))
                .unwrap(),
            None
        );
    }

    #[test]
    fn plan1_config_json_still_parses() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let legacy = |id: &str, host: &str| {
            format!(
                r##"{{"id":"{id}","name":"old","color":"#888","envTag":"dev","kind":"postgres",
                "host":"{host}","port":5432,"user":"u","database":null,"sqlitePath":null,
                "passwordMode":"keyring","group":null}}"##
            )
        };
        let conn = store.lock().unwrap();
        for (id, host) in [("local", "localhost"), ("remote", "db.example.com")] {
            conn.execute(
                "INSERT INTO connections(id, name, config_json) VALUES(?1, 'old', ?2)",
                params![id, legacy(id, host)],
            )
            .unwrap();
        }
        drop(conn);
        // A legacy local host keeps Prefer; a legacy remote host is verified, never
        // silently downgraded to unverified TLS.
        let local = store.get("local").unwrap();
        assert_eq!(local.ssl, SslConfig::default());
        assert_eq!(local.ssl.mode, SslMode::Prefer);
        assert_eq!(local.ssh, None);
        let remote = store.get("remote").unwrap();
        assert_eq!(remote.ssl.mode, SslMode::VerifyFull);
        assert_eq!(remote.ssl.ca_file, None);
        assert_eq!(remote.ssh, None);
        let listed: Vec<_> = store
            .list()
            .unwrap()
            .into_iter()
            .map(|c| c.ssl.mode)
            .collect();
        assert!(listed.contains(&SslMode::VerifyFull), "{listed:?}");

        // An explicit mode is never rewritten.
        let mut explicit = cfg("explicit", PasswordMode::Ask);
        explicit.host = "db.example.com".into();
        explicit.ssl.mode = SslMode::Require;
        let saved =
            save_connection(&store, &MemorySecretStore::new(), explicit, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap().ssl.mode, SslMode::Require);
    }

    #[test]
    fn ssh_settings_serde_shape_is_camel_case() {
        let v = serde_json::to_value(ssh_cfg(SshAuth::Key)).unwrap();
        assert_eq!(v["ssl"]["mode"], "prefer");
        assert_eq!(v["ssh"]["auth"], "key");
        assert_eq!(v["ssh"]["keyFile"], "/home/u/.ssh/id_ed25519");
        assert_eq!(v["ssh"]["secretMode"], "keyring");
        let back: ConnectionConfig = serde_json::from_value(v).unwrap();
        assert_eq!(back, ssh_cfg(SshAuth::Key));
    }

    #[test]
    fn ssh_secret_follows_auth_kind() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let pw_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        let pp_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassphrase);
        assert_eq!(sec.get(&pw_key).unwrap().as_deref(), Some("ssh-pw"));
        assert_eq!(sec.get(&pp_key).unwrap(), None);

        let mut key = saved.clone();
        key.ssh = Some(ssh_settings(SshAuth::Key, PasswordMode::Keyring));
        save_connection(
            &store,
            &sec,
            key,
            Some("db-pw".into()),
            Some("key-pass".into()),
        )
        .unwrap();
        assert_eq!(sec.get(&pp_key).unwrap().as_deref(), Some("key-pass"));
        assert_eq!(sec.get(&pw_key).unwrap(), None);
        // The DB password is untouched by SSH changes.
        let db_key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        assert_eq!(sec.get(&db_key).unwrap().as_deref(), Some("db-pw"));

        // Agent: no SSH secret at all, and the mode is forced to None.
        let mut agent = saved.clone();
        agent.ssh = Some(ssh_settings(SshAuth::Agent, PasswordMode::Keyring));
        let agent = save_connection(
            &store,
            &sec,
            agent,
            Some("db-pw".into()),
            Some("ignored".into()),
        )
        .unwrap();
        assert_eq!(agent.ssh.unwrap().secret_mode, PasswordMode::None);
        assert_eq!(sec.get(&pp_key).unwrap(), None);
        assert_eq!(sec.get(&pw_key).unwrap(), None);
    }

    #[test]
    fn removing_ssh_deletes_both_ssh_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        sec.set(
            &SecretKey::new(saved.id.clone(), SecretKind::SshPassphrase),
            "stale",
        )
        .unwrap();
        let mut direct = saved.clone();
        direct.ssh = None;
        save_connection(&store, &sec, direct, Some("db-pw".into()), None).unwrap();
        for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
            assert_eq!(
                sec.get(&SecretKey::new(saved.id.clone(), kind)).unwrap(),
                None
            );
        }
    }

    #[test]
    fn ssh_secret_ask_mode_is_not_stored() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = ssh_cfg(SshAuth::Password);
        c.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Ask));
        let saved =
            save_connection(&store, &sec, c, Some("db-pw".into()), Some("typed".into())).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        assert_eq!(sec.get(&key).unwrap(), None);
    }

    #[test]
    fn keyring_ssh_secret_is_kept_when_identity_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let mut renamed = saved.clone();
        renamed.name = "renamed".into();
        save_connection(&store, &sec, renamed, None, None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("ssh-pw"));
        assert_eq!(store.get(&saved.id).unwrap().name, "renamed");
    }

    #[test]
    fn changing_ssh_host_requires_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("db-pw".into()),
            Some("ssh-pw".into()),
        )
        .unwrap();
        let ssh_key = SecretKey::new(saved.id.clone(), SecretKind::SshPassword);
        let db_key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        let unchanged = |store: &ConnectionStore| {
            assert_eq!(
                store.get(&saved.id).unwrap(),
                saved,
                "row must be unchanged"
            );
            assert_eq!(sec.get(&db_key).unwrap().as_deref(), Some("db-pw"));
            assert_eq!(sec.get(&ssh_key).unwrap().as_deref(), Some("ssh-pw"));
        };
        let mut moved = saved.clone();
        moved.ssh.as_mut().unwrap().host = "other-bastion".into();
        let err = save_connection(&store, &sec, moved.clone(), None, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "password required");
        unchanged(&store);

        // A new DB password alone is not enough: the SSH secret must be typed again too.
        let err =
            save_connection(&store, &sec, moved.clone(), Some("db-pw2".into()), None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Auth);
        assert_eq!(err.message, "ssh password required");
        unchanged(&store);

        type Edit = fn(&mut SshSettings);
        let edits: [Edit; 4] = [
            |s| s.port = Some(2222),
            |s| s.user = Some("root".into()),
            |s| s.key_file = Some("/other/key".into()),
            |s| s.port = None,
        ];
        for edit in edits {
            let mut changed = saved.clone();
            edit(changed.ssh.as_mut().unwrap());
            let err =
                save_connection(&store, &sec, changed, Some("db-pw".into()), None).unwrap_err();
            assert_eq!(err.message, "ssh password required");
            unchanged(&store);
        }
        // Key auth reports the passphrase as the missing secret.
        let mut key = saved.clone();
        key.ssh = Some(ssh_settings(SshAuth::Key, PasswordMode::Keyring));
        let err = save_connection(&store, &sec, key, Some("db-pw".into()), None).unwrap_err();
        assert_eq!(err.message, "ssh passphrase required");
        unchanged(&store);

        // With both secrets the edit goes through.
        save_connection(
            &store,
            &sec,
            moved.clone(),
            Some("db-pw2".into()),
            Some("ssh-pw2".into()),
        )
        .unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), moved);
        assert_eq!(sec.get(&ssh_key).unwrap().as_deref(), Some("ssh-pw2"));
    }

    #[test]
    fn same_identity_covers_ssh_target() {
        let a = ssh_cfg(SshAuth::Password);
        let mut b = a.clone();
        b.name = "other name".into();
        b.ssh.as_mut().unwrap().secret_mode = PasswordMode::Ask;
        assert!(same_identity(&a, &b));
        // TLS settings are part of the identity: a downgrade needs the secrets again.
        let mut tls = a.clone();
        tls.ssl.mode = SslMode::VerifyFull;
        assert!(!same_identity(&a, &tls));
        let mut c = a.clone();
        c.ssh.as_mut().unwrap().auth = SshAuth::Agent;
        assert!(!same_identity(&a, &c));
        let mut d = a.clone();
        d.ssh = None;
        assert!(!same_identity(&a, &d));
    }

    const MODES: [SslMode; 5] = [
        SslMode::Disable,
        SslMode::Prefer,
        SslMode::Require,
        SslMode::VerifyCa,
        SslMode::VerifyFull,
    ];

    /// #597: every pair of TLS modes (stored → edited). The DB password follows an equal
    /// or stronger mode, never a weaker one; an SSH secret follows whatever the TLS mode.
    #[test]
    fn secret_follows_every_pair_of_tls_modes() {
        for (i, from) in MODES.iter().enumerate() {
            for (j, to) in MODES.iter().enumerate() {
                let stored = SslConfig { mode: *from, ..SslConfig::default() };
                let edited = SslConfig { mode: *to, ..SslConfig::default() };
                let a = ConnectionConfig { ssl: stored, ..ssh_cfg(SshAuth::Password) };
                let b = ConnectionConfig { ssl: edited, ..a.clone() };
                let pair = format!("{from:?} -> {to:?}");
                assert_eq!(secret_follows(&a, &b, SecretKind::DbPassword), j >= i, "{pair}");
                for kind in [SecretKind::SshPassword, SecretKind::SshPassphrase] {
                    assert!(secret_follows(&a, &b, kind), "{pair} {kind:?}");
                }
            }
        }
    }

    /// The CA file: another one (or the system roots instead of one) while the stored mode
    /// verifies certificates trusts other servers, so the DB password is asked again; under
    /// a mode that checks no certificate it changes nothing. A client certificate or key
    /// never matters. Another target never keeps a secret.
    /// MongoDB: an added host, a switch to or from SRV, or another authentication mechanism
    /// (PLAIN sends the password in clear) is another target: no stored secret follows it.
    /// The other Mongo settings (auth source, replica set, options) keep it.
    #[test]
    fn secret_follows_mongo_topology_by_rule() {
        let mut base = cfg("m", PasswordMode::Keyring);
        base.kind = DriverKind::MongoDb;
        base.mongo = Some(MongoSettings {
            srv: false,
            extra_hosts: vec!["h2:27017".into()],
            auth_source: None,
            auth_mechanism: MongoAuth::Default,
            replica_set: None,
            options: vec![],
        });
        type Edit = fn(&mut MongoSettings);
        let other_target: [Edit; 4] = [
            |m| m.srv = true,
            |m| m.extra_hosts.push("evil.example:27017".into()),
            |m| m.extra_hosts.clear(),
            |m| m.auth_mechanism = MongoAuth::Plain,
        ];
        for edit in other_target {
            let mut b = base.clone();
            edit(b.mongo.as_mut().unwrap());
            for kind in SecretKind::ALL {
                assert!(!secret_follows(&base, &b, kind), "{:?} {kind:?}", b.mongo);
            }
        }
        let same_target: [Edit; 3] = [
            |m| m.auth_source = Some("admin".into()),
            |m| m.replica_set = Some("rs0".into()),
            |m| m.options.push(("appName".into(), "tm".into())),
        ];
        for edit in same_target {
            let mut b = base.clone();
            edit(b.mongo.as_mut().unwrap());
            assert!(secret_follows(&base, &b, SecretKind::DbPassword), "{:?}", b.mongo);
        }
    }

    #[test]
    fn secret_follows_tls_files_and_never_another_target() {
        let ca = |mode, ca_file: Option<&str>| SslConfig {
            mode,
            ca_file: ca_file.map(Into::into),
            ..SslConfig::default()
        };
        let base = ssh_cfg(SshAuth::Password);
        let follows = |from: SslConfig, to: SslConfig| {
            let a = ConnectionConfig { ssl: from, ..base.clone() };
            let b = ConnectionConfig { ssl: to, ..base.clone() };
            assert!(secret_follows(&a, &b, SecretKind::SshPassword));
            secret_follows(&a, &b, SecretKind::DbPassword)
        };
        use SslMode::{Prefer, Require, VerifyCa, VerifyFull};
        let x = Some("/ca/x.pem");
        let y = Some("/ca/y.pem");
        for verify in [VerifyCa, VerifyFull] {
            assert!(!follows(ca(verify, x), ca(VerifyFull, y)), "{verify:?}: another CA");
            assert!(!follows(ca(verify, None), ca(VerifyFull, x)), "{verify:?}: a CA instead of the system roots");
            assert!(!follows(ca(verify, x), ca(VerifyFull, None)), "{verify:?}: the system roots instead of a CA");
            assert!(follows(ca(verify, x), ca(VerifyFull, x)), "{verify:?}: same CA, stronger or equal");
        }
        for unverified in [Prefer, Require] {
            assert!(follows(ca(unverified, x), ca(VerifyFull, y)), "{unverified:?} checked no certificate");
            assert!(follows(ca(unverified, None), ca(unverified, x)), "{unverified:?}");
        }
        let mut client = ca(VerifyFull, x);
        client.cert_file = Some("/other/client.pem".into());
        client.key_file = Some("/other/client.key".into());
        assert!(follows(ca(VerifyFull, x), client));
        type Edit = fn(&mut ConnectionConfig);
        let targets: [Edit; 5] = [
            |c| c.host = "elsewhere".into(),
            |c| c.user = "other".into(),
            |c| c.database = Some("other".into()),
            |c| c.ssh.as_mut().unwrap().host = "other-bastion".into(),
            |c| c.ssh = None,
        ];
        for edit in targets {
            let mut b = base.clone();
            edit(&mut b);
            for kind in SecretKind::ALL {
                assert!(!secret_follows(&base, &b, kind), "{kind:?}");
            }
        }
    }

    /// Save keeps the stored password through a stronger mode and a new client certificate;
    /// a weaker mode needs it again (nothing changed), then takes the one typed.
    #[test]
    fn save_keeps_password_through_tls_changes_by_rule() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let mut c = cfg("x", PasswordMode::Keyring);
        c.ssl.mode = SslMode::Require;
        let saved = save_connection(&store, &sec, c, Some("pw".into()), None).unwrap();
        let key = SecretKey::new(saved.id.clone(), SecretKind::DbPassword);
        let with = |mode| ConnectionConfig {
            ssl: SslConfig { mode, ..saved.ssl.clone() },
            ..saved.clone()
        };
        let err = save_connection(&store, &sec, with(SslMode::Disable), None, None).unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Auth, "password required"));
        assert_eq!(store.get(&saved.id).unwrap(), saved, "row must be unchanged");
        let mut stricter = with(SslMode::VerifyFull);
        stricter.ssl.cert_file = Some("/c/client.pem".into());
        let stricter = save_connection(&store, &sec, stricter, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), stricter);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw"));
        let lowered = with(SslMode::Disable);
        save_connection(&store, &sec, lowered.clone(), Some("pw2".into()), None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), lowered);
        assert_eq!(sec.get(&key).unwrap().as_deref(), Some("pw2"));
    }

    #[test]
    fn config_json_has_no_secret() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let sec = MemorySecretStore::new();
        let saved = save_connection(
            &store,
            &sec,
            ssh_cfg(SshAuth::Password),
            Some("DB-s3cret".into()),
            Some("SSH-s3cret".into()),
        )
        .unwrap();
        let json: String = store
            .lock()
            .unwrap()
            .query_row(
                "SELECT config_json FROM connections WHERE id = ?1",
                params![saved.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(json.contains("bastion.example.com"), "{json}");
        assert!(!json.contains("DB-s3cret"), "{json}");
        assert!(!json.contains("SSH-s3cret"), "{json}");
    }

    #[test]
    fn sqlite_save_drops_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = sqlite_cfg(PasswordMode::None);
        c.ssh = Some(ssh_settings(SshAuth::Password, PasswordMode::Keyring));
        let saved = save_connection(&store, &BrokenSecrets, c, None, Some("x".into())).unwrap();
        assert_eq!(saved.ssh, None);
        assert_eq!(store.get(&saved.id).unwrap().ssh, None);
    }

    #[test]
    fn new_connection_without_secrets_needs_no_keyring() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let mut c = ssh_cfg(SshAuth::Key);
        c.password_mode = PasswordMode::Ask;
        c.ssh.as_mut().unwrap().secret_mode = PasswordMode::None;
        // A fresh id owns no secret: nothing to remove, so the keyring is not touched.
        let saved = save_connection(&store, &BrokenSecrets, c, None, None).unwrap();
        assert_eq!(store.get(&saved.id).unwrap(), saved);
        // Editing it removes stale secrets, which needs the keyring.
        let err = save_connection(&store, &BrokenSecrets, saved, None, None).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Secret);
    }

    #[test]
    fn legacy_sqlite_config_keeps_default_ssl() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(&dir);
        let json = r##"{"id":"lite","name":"old","color":"#888","envTag":"dev","kind":"sqlite",
            "host":"","port":0,"user":"","database":null,"sqlitePath":"/tmp/x.db",
            "passwordMode":"none","group":null}"##;
        store
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO connections(id, name, config_json) VALUES('lite', 'old', ?1)",
                params![json],
            )
            .unwrap();
        // An empty host is not "local": without the SQLite exception it would get VerifyFull.
        assert_eq!(store.get("lite").unwrap().ssl, SslConfig::default());
    }

    #[test]
    fn old_config_has_no_mongo_settings() {
        let json = r##"{"id":"pg","name":"old","color":"#888","envTag":"dev","kind":"postgres",
            "host":"h","port":5432,"user":"u","database":null,"sqlitePath":null,
            "passwordMode":"keyring","group":null}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.mongo, None);
    }

    #[test]
    fn old_config_has_no_redis_settings() {
        let json = r##"{"id":"pg","name":"old","color":"#888","envTag":"dev","kind":"postgres",
            "host":"h","port":5432,"user":"u","database":null,"sqlitePath":null,
            "passwordMode":"keyring","group":null}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.redis, None);
        // A Redis config: the settings round-trip; a missing separator is ":".
        let json = r##"{"id":"r","name":"cache","color":"#888","envTag":"dev","kind":"redis",
            "host":"h","port":6379,"user":"","database":"3","sqlitePath":null,
            "passwordMode":"none","group":null,
            "ssl":{"mode":"verifyFull","caFile":null,"certFile":null,"keyFile":null},
            "redis":{"separator":"/"}}"##;
        let cfg: ConnectionConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.kind, DriverKind::Redis);
        assert_eq!(
            cfg.redis,
            Some(RedisSettings {
                separator: "/".into()
            })
        );
        let v = serde_json::to_value(&cfg).unwrap();
        assert_eq!(v["redis"], serde_json::json!({"separator": "/"}));
        assert_eq!(v["kind"], "redis");
        let defaults: RedisSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(defaults.separator, ":");
        assert_eq!(RedisSettings::default(), defaults);
    }

    #[test]
    fn legacy_redis_config_without_ssl_gets_a_redis_mode() {
        let json = |host: &str| {
            format!(
                r##"{{"id":"r","name":"n","color":"#888","envTag":"dev","kind":"redis",
                "host":"{host}","port":6379,"user":"","database":null,"sqlitePath":null,
                "passwordMode":"none","group":null}}"##
            )
        };
        assert_eq!(
            ConnectionStore::parse(&json("localhost")).unwrap().ssl.mode,
            SslMode::Disable
        );
        assert_eq!(
            ConnectionStore::parse(&json("cache.example.com"))
                .unwrap()
                .ssl
                .mode,
            SslMode::VerifyFull
        );
    }

    #[test]
    fn mongo_settings_wire_shape() {
        let m = MongoSettings {
            srv: true,
            extra_hosts: vec!["h2:27018".into()],
            auth_source: Some("admin".into()),
            auth_mechanism: MongoAuth::ScramSha256,
            replica_set: None,
            options: vec![("appName".into(), "tm".into())],
        };
        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(
            v,
            serde_json::json!({
                "srv": true, "extraHosts": ["h2:27018"], "authSource": "admin",
                "authMechanism": "scramSha256", "replicaSet": null,
                "options": [["appName", "tm"]]
            })
        );
        assert_eq!(serde_json::from_value::<MongoSettings>(v).unwrap(), m);
        assert_eq!(
            serde_json::to_value(DriverKind::MongoDb).unwrap(),
            serde_json::json!("mongoDb")
        );
    }

    /// Every table and index of the file, sorted.
    fn schema(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare(
                "SELECT type || ' ' || name FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%' ORDER BY 1",
            )
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn every_older_version_migrates_to_the_latest() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.db");
        drop(ConnectionStore::open(&fresh).unwrap());
        let latest = schema(&Connection::open(&fresh).unwrap());
        assert_eq!(SCHEMA_VERSION, MIGRATIONS.len() as i64);
        for table in [
            "connections",
            "query_history",
            "session_state",
            "boards",
            "mongo_queries",
        ] {
            assert!(latest.contains(&format!("table {table}")), "{latest:?}");
        }
        for k in 0..MIGRATIONS.len() {
            // A file written by the build whose last migration was number k.
            let path = dir.path().join(format!("v{k}.db"));
            {
                let c = Connection::open(&path).unwrap();
                for sql in &MIGRATIONS[..k] {
                    c.execute_batch(sql).unwrap();
                }
                c.pragma_update(None, "user_version", k as i64).unwrap();
            }
            drop(ConnectionStore::open(&path).unwrap());
            let c = Connection::open(&path).unwrap();
            assert_eq!(user_version(&c), SCHEMA_VERSION, "from {k}");
            assert_eq!(schema(&c), latest, "from {k}");
        }
    }

    /// A file of the build before `mongo_queries` (version 3) keeps its data and gains the
    /// table; a query recorded afterwards is listed.
    #[test]
    fn migration_from_previous_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        {
            let c = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..3] {
                c.execute_batch(sql).unwrap();
            }
            c.pragma_update(None, "user_version", 3).unwrap();
            c.execute_batch(
                r##"INSERT INTO connections VALUES('c', 'c', '{"id":"c","name":"c","color":"#888","envTag":"local","kind":"mongoDb","host":"h","port":27017,"user":"u","database":null,"sqlitePath":null,"passwordMode":"none","group":null}');
                   INSERT INTO query_history(connection_id, sql, executed_at) VALUES('c', 'select 1', 1);
                   INSERT INTO boards VALUES('b', 'c', 'Board', '{}', 1);"##,
            )
            .unwrap();
        }
        let store = ConnectionStore::open(&path).unwrap();
        let q = crate::driver::mongo::query::DocumentQuery {
            filter: "{a: 1}".into(),
            ..Default::default()
        };
        assert!(crate::mongo_queries::record(&store, "c", "db", "coll", &q).unwrap());
        drop(store);
        let c = Connection::open(&path).unwrap();
        assert_eq!(user_version(&c), SCHEMA_VERSION);
        assert!(MIGRATIONS[3].contains("CREATE TABLE IF NOT EXISTS mongo_queries("));
        let count = |table: &str| -> i64 {
            c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        };
        for table in ["connections", "query_history", "boards", "mongo_queries"] {
            assert_eq!(count(table), 1, "{table}");
        }
    }

    #[test]
    fn deleting_connection_deletes_its_queries() {
        use crate::driver::mongo::query::DocumentQuery;
        use crate::mongo_queries::{list, record, set_favorite};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("app.db");
        let store = ConnectionStore::open(&path).unwrap();
        let sec = MemorySecretStore::new();
        let a = save_connection(&store, &sec, cfg("a", PasswordMode::Ask), None, None).unwrap();
        let b = save_connection(&store, &sec, cfg("b", PasswordMode::Ask), None, None).unwrap();
        let q = |f: &str| DocumentQuery {
            filter: f.into(),
            ..Default::default()
        };
        for id in [&a.id, &b.id] {
            record(&store, id, "db", "coll", &q("{email: 'ann@example.com'}")).unwrap();
            record(&store, id, "db", "coll", &q("{n: 1}")).unwrap();
            let fav = list(&store, id, "db", "coll").unwrap()[0].id;
            set_favorite(&store, id, fav, Some("Mine")).unwrap();
        }
        delete_connection(&store, &sec, &a.id).unwrap();
        // Favorites included; the other connection keeps its queries.
        assert!(list(&store, &a.id, "db", "coll").unwrap().is_empty());
        assert_eq!(list(&store, &b.id, "db", "coll").unwrap().len(), 2);
        let left: i64 = store
            .with_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM mongo_queries WHERE connection_id = ?1",
                    params![a.id],
                    |r| r.get(0),
                )
                .map_err(io_err)
            })
            .unwrap();
        assert_eq!(left, 0);
        // Rows an older build left behind for a deleted connection go at the next open.
        store
            .with_conn(|c| {
                c.execute(
                    "INSERT INTO mongo_queries(connection_id, \"database\", collection, query_json, used_at)
                     VALUES('gone', 'db', 'coll', '{}', 1)",
                    [],
                )
                .map_err(io_err)
            })
            .unwrap();
        drop(store);
        let store = ConnectionStore::open(&path).unwrap();
        assert!(list(&store, "gone", "db", "coll").unwrap().is_empty());
        assert_eq!(list(&store, &b.id, "db", "coll").unwrap().len(), 2);
    }

    #[test]
    fn a_newer_version_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        {
            let c = Connection::open(&path).unwrap();
            c.execute_batch("CREATE TABLE later(x);").unwrap();
            c.pragma_update(None, "user_version", SCHEMA_VERSION + 5)
                .unwrap();
        }
        drop(ConnectionStore::open(&path).unwrap());
        let c = Connection::open(&path).unwrap();
        assert_eq!(user_version(&c), SCHEMA_VERSION + 5);
        assert_eq!(schema(&c), ["table later"]);
    }
}
