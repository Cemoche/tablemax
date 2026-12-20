//! Redis driver (key-value family, experimental behind the `redis` flag): see
//! `docs/superpowers/specs/2026-12-08-tablemax-redis-design.md`.
//!
//! A session is one redis-rs `MultiplexedConnection` over a stream TableMax opened itself
//! ([`stream::open`]: TCP or an SSH channel, TLS by rustls, replies bounded by
//! [`stream::RespGuard`]), in RESP2. Its handshake is redis-rs's (`AUTH [user] password`
//! when there is a password, `SELECT` when the database is not 0, `CLIENT SETINFO
//! LIB-NAME TableMax`), then `HELLO` (else `INFO server`) for the version and the mode
//! (cluster and sentinel refused), then `CONFIG GET databases` (else `INFO keyspace`,
//! else 16) for the logical databases, all within [`HANDSHAKE_TIMEOUT`]. The password is
//! dropped once the connection is open: a lost connection is reopened by the
//! `SessionManager`, which reads it again.
//!
//! The browser's calls share the connection: each is one pipeline that starts with
//! `SELECT <db>` ([`RedisSession::pipeline`], spec R4), bounded by [`CALL_TIMEOUT`]. The
//! task that drives the connection is kept: a cancel or `close` aborts it (Redis cannot
//! interrupt a command, spec R19), every call in flight returns `Cancelled` at once, and
//! the session is lost from then on.

pub mod command;
pub mod key;
pub mod keys;
pub mod server;
pub mod stream;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use redis::aio::MultiplexedConnection;
use redis::{AsyncConnectionConfig, Cmd, RedisConnectionInfo, RedisError, ServerError, Value};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::catalog::Catalog;
use super::keyvalue::{DbKeyspace, KeyInfo, KeyScan, KeyScanPage, KeyValueSession};
use super::tls::TlsState;
use super::{AnySession, Canceller, ConnectParams, DbObject, ObjectRef, RowCount, SessionBase};
use crate::error::{AppError, AppResult, ErrorKind, withhold_if_password};
use key::is_format;
use server::ServerInfo;
use stream::{GuardReport, Opened, RESP_LIMITS, RespGuard, Violation};

/// Bound on the Redis handshake and the questions asked right after it (spec R18); the
/// stream and its TLS handshake have their own bounds (`relay::CONNECT_TIMEOUT`,
/// [`stream::TLS_TIMEOUT`]).
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Bound on one call of the key browser (spec R18): its commands are bounded by
/// construction (`SCAN … COUNT`, pages), so a call that takes longer means a server that
/// does not answer, and the connection is closed.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The name the connection gives itself (`CLIENT SETINFO LIB-NAME`, Redis 7.2+, spec R17).
pub const LIB_NAME: &str = "TableMax";

/// What a connection authenticates with: `AUTH [user] password` when there is a
/// password, nothing otherwise. Kept only until the connection is open.
struct Credentials {
    /// Empty = Redis' `default` user.
    user: Option<String>,
    password: Option<String>,
}

impl Credentials {
    fn of(p: &ConnectParams) -> Self {
        Self {
            user: Some(p.user.clone()).filter(|u| !u.is_empty()),
            password: p.password.clone().filter(|p| !p.is_empty()),
        }
    }
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redacted = |v: &Option<String>| v.as_ref().map(|_| "<redacted>");
        f.debug_struct("Credentials")
            .field("user", &redacted(&self.user))
            .field("password", &redacted(&self.password))
            .finish()
    }
}

/// The database of the connection settings: `""` or none = 0. The schema form `db<n>`
/// is the workspace's own database, which a rebuilt connection (a reconnect, a dedicated
/// session) is pointed at.
fn database_index(database: Option<&str>) -> AppResult<u32> {
    let db = database.unwrap_or_default();
    if db.is_empty() {
        return Ok(0);
    }
    if db.starts_with("db") {
        return key::schema_db(db);
    }
    match db.bytes().all(|b| b.is_ascii_digit()).then(|| db.parse()) {
        Some(Ok(n)) => Ok(n),
        _ => Err(AppError::new(
            ErrorKind::Invalid,
            "the Redis database must be a number (0, 1, 2…)",
        )),
    }
}

fn connection_info(db: u32, creds: &Credentials) -> RedisConnectionInfo {
    let mut info = RedisConnectionInfo::default()
        .set_db(i64::from(db))
        .set_lib_name(LIB_NAME, env!("CARGO_PKG_VERSION"));
    if let Some(password) = &creds.password {
        info = info.set_password(password);
        if let Some(user) = &creds.user {
            info = info.set_username(user);
        }
    }
    info
}

fn needs_password() -> AppError {
    AppError::new(
        ErrorKind::Auth,
        "the server requires a password: set one in the connection",
    )
}

fn timed_out() -> AppError {
    AppError::new(
        ErrorKind::Connection,
        "the Redis server did not answer in time (connection timed out)",
    )
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

fn closed() -> AppError {
    AppError::new(ErrorKind::ConnectionLost, "the connection is closed")
}

/// At most 200 characters of a server's text: no control nor format character.
fn cut_text(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !is_format(*c))
        .take(200)
        .collect()
}

/// A server's error code and detail as one cut text (the code is the server's too: one
/// word of any length).
fn server_words(code: &str, detail: &str) -> String {
    cut_text(&format!("{code} {detail}")).trim_end().to_string()
}

/// A refused `AUTH` (spec R14): fixed messages for what Redis says, never the command.
fn auth_refused(code: &str, detail: &str) -> AppError {
    let message = if code == "WRONGPASS" {
        "authentication failed: wrong user name or password, or the user is disabled".into()
    } else if detail.contains("without any password configured")
        || detail.contains("no password is set")
    {
        "the server has no password for this user: remove the password from the connection".into()
    } else if detail.contains("invalid password") {
        "authentication failed: wrong password".into()
    } else {
        format!("authentication failed: {}", server_words(code, detail))
    };
    AppError::new(ErrorKind::Auth, message)
}

/// A server error reply as an error of TableMax: `NOAUTH` is `Auth`, the rest `Query`
/// with the server's text (Redis' own words, e.g. "NOPERM User reader has no
/// permissions…").
fn server_error(e: &ServerError) -> AppError {
    if e.code() == "NOAUTH" {
        return needs_password();
    }
    let words = server_words(e.code(), e.details().unwrap_or_default());
    AppError::new(ErrorKind::Query, words)
}

/// Whether `c` is a `SELECT` (it would move the connection to another database).
fn is_select(c: &Cmd) -> bool {
    matches!(c.args_iter().next(), Some(redis::Arg::Simple(name)) if name.eq_ignore_ascii_case(b"SELECT"))
}

/// A `SELECT db` the server refused.
fn select_refused(db: u32, e: &ServerError) -> AppError {
    if e.details().is_some_and(|d| d.contains("out of range")) {
        return AppError::new(
            ErrorKind::Invalid,
            format!("database {db} does not exist on this server"),
        );
    }
    server_error(e)
}

/// How a failed connect attempt is told (spec R13, R14). `report`: what the stream guard
/// saw; `tls`: the stream is TLS; `db`: the database asked for.
fn connect_error(
    e: &RedisError,
    report: &GuardReport,
    tls: bool,
    db: u32,
    password: Option<&str>,
) -> AppError {
    use redis::ErrorKind as K;
    let err = if let Some(v) = report.message() {
        AppError::new(ErrorKind::Connection, v)
    } else {
        let detail = e.detail().unwrap_or_default();
        match e.kind() {
            K::AuthenticationFailed => auth_refused(e.code().unwrap_or_default(), detail),
            // The handshake checks only `AUTH` and `SELECT`: a server error is `SELECT`'s.
            K::Server(_) | K::Extension => {
                if detail.contains("out of range") {
                    AppError::new(
                        ErrorKind::Invalid,
                        format!("database {db} does not exist on this server"),
                    )
                } else if detail.contains("Authentication required") || e.code() == Some("NOAUTH") {
                    needs_password()
                } else {
                    AppError::new(
                        ErrorKind::Connection,
                        format!("the server refused database {db}: {}", cut_text(detail)),
                    )
                }
            }
            K::Parse => AppError::new(
                ErrorKind::Connection,
                Violation::NotRedis.message(&RESP_LIMITS),
            ),
            K::Io if e.is_connection_dropped() && !tls => {
                AppError::new(ErrorKind::Connection, stream::CLOSED_ON_PLAIN)
            }
            K::Io if e.is_connection_dropped() => AppError::new(
                ErrorKind::Connection,
                "the server closed the connection during the handshake",
            ),
            _ => AppError::new(
                ErrorKind::Connection,
                format!(
                    "cannot connect to the Redis server: {}",
                    cut_text(&e.to_string())
                ),
            ),
        }
    };
    withhold_if_password(err, password, "Redis")
}

/// Opens a Redis session (see the module docs).
pub async fn connect_redis(p: &ConnectParams) -> AppResult<AnySession> {
    let session = RedisSession::connect(p).await?;
    Ok(AnySession::KeyValue(Arc::new(session)))
}

/// Aborts the task it holds when dropped (a connect that fails or is given up).
struct AbortOnDrop(Option<JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

/// What a session and its canceller share.
struct Shared {
    /// True once closed or cancelled: the calls in flight return, the session is lost.
    stopped: watch::Sender<bool>,
    /// The task that drives the connection (aborted by a stop).
    driver: Mutex<Option<JoinHandle<()>>>,
    /// The driver task ended by itself (the server closed, a read failed).
    ended: Arc<AtomicBool>,
}

impl Shared {
    fn stop(&self) {
        self.stopped.send_replace(true);
        let task = self.driver.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(task) = task {
            task.abort();
        }
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.borrow()
    }
}

/// Redis cannot interrupt a command: cancelling closes the connection (spec R19).
struct RedisCanceller(Arc<Shared>);

#[async_trait]
impl Canceller for RedisCanceller {
    async fn cancel(&self) -> AppResult<()> {
        self.0.stop();
        Ok(())
    }
}

pub struct RedisSession {
    conn: MultiplexedConnection,
    shared: Arc<Shared>,
    server: ServerInfo,
    /// Logical databases listed (`db0`…).
    databases: u32,
    /// The database of the connection settings.
    db: u32,
    report: GuardReport,
    /// What the stream's handshake negotiated ([`Opened::tls`], #709).
    tls: TlsState,
    /// The database the connection is on, as far as a checked `SELECT` reply says; `None`
    /// when unknown. Held by a call for all its rounds: the calls take turns
    /// ([`Self::pipeline`]).
    selected: tokio::sync::Mutex<Option<u32>>,
}

impl std::fmt::Debug for RedisSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedisSession")
            .field("server", &self.server)
            .field("databases", &self.databases)
            .field("db", &self.db)
            .field("lost", &self.is_lost())
            .finish()
    }
}

impl Drop for RedisSession {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

/// One command of the session's pipelines.
fn command(name: &str, args: &[&[u8]]) -> Cmd {
    let mut c = redis::cmd(name);
    for a in args {
        c.arg(*a);
    }
    c
}

impl RedisSession {
    /// [`connect_redis`], as the session itself (its [`Self::pipeline`] for the key reads
    /// and their tests). The experimental flag is the caller's to check.
    pub async fn connect(p: &ConnectParams) -> AppResult<RedisSession> {
        let db = database_index(p.database.as_deref())?;
        let creds = Credentials::of(p);
        let opened = stream::open(p).await?;
        RedisSession::start(opened, db, creds).await
    }

    /// The handshake on `opened`, a stream already open (TLS done unless its state is
    /// `Off`), within [`HANDSHAKE_TIMEOUT`]. Dropping the future drops the stream and
    /// stops everything.
    async fn start(opened: Opened, db: u32, creds: Credentials) -> AppResult<RedisSession> {
        let Opened { io, tls: state } = opened;
        let tls = state != TlsState::Off;
        let (guarded, report) = RespGuard::new(io, !tls, RESP_LIMITS);
        let info = connection_info(db, &creds);
        let password = creds.password.as_deref();
        let fail = |e: &RedisError| connect_error(e, &report, tls, db, password);
        let opening = async {
            // No response timeout of redis-rs (500 ms by default): the browser bounds its
            // calls itself, the console bounds nothing.
            let config = AsyncConnectionConfig::new()
                .set_response_timeout(None)
                .set_connection_timeout(None);
            let (conn, driver) = MultiplexedConnection::new_with_config(&info, guarded, config)
                .await
                .map_err(|e| fail(&e))?;
            let ended = Arc::new(AtomicBool::new(false));
            let flag = ended.clone();
            let task = AbortOnDrop(Some(tokio::spawn(async move {
                driver.await;
                flag.store(true, Ordering::SeqCst);
            })));
            let ask = |c: Cmd| {
                let mut conn = conn.clone();
                async move { conn.send_packed_command(&c).await.map_err(|e| fail(&e)) }
            };
            let server = ask_server(&ask).await?;
            server::check_mode(&server)?;
            let databases = ask_databases(&ask).await?;
            Ok::<_, AppError>((conn, task, ended, server, databases))
        };
        let (conn, mut task, ended, server, databases) =
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, opening).await {
                Ok(opened) => opened?,
                Err(_) => {
                    return Err(match report.message() {
                        Some(m) => AppError::new(ErrorKind::Connection, m),
                        None => timed_out(),
                    });
                }
            };
        // The server took `SELECT db`: that database exists even if it was not counted.
        let databases = databases.max(db.saturating_add(1).min(server::MAX_DATABASES));
        let (stopped, _) = watch::channel(false);
        Ok(RedisSession {
            conn,
            shared: Arc::new(Shared {
                stopped,
                driver: Mutex::new(task.0.take()),
                ended,
            }),
            server,
            databases,
            db,
            report,
            tls: state,
            // Unknown: the first call selects its database (alone) and checks the reply.
            selected: tokio::sync::Mutex::new(None),
        })
    }

    /// Runs `work` on the connection: `Cancelled` as soon as the session is cancelled or
    /// closed; past [`CALL_TIMEOUT`] the connection is closed.
    async fn call<T>(&self, work: impl Future<Output = Result<T, RedisError>>) -> AppResult<T> {
        let mut stopped = self.shared.stopped.subscribe();
        if *stopped.borrow_and_update() || self.shared.ended.load(Ordering::SeqCst) {
            return Err(closed());
        }
        tokio::select! {
            biased;
            _ = stopped.wait_for(|s| *s) => Err(cancelled()),
            done = tokio::time::timeout(CALL_TIMEOUT, work) => match done {
                Ok(Ok(v)) => Ok(v),
                Ok(Err(e)) => Err(self.lost(&e)),
                Err(_) => {
                    self.shared.stop();
                    Err(AppError::new(
                        ErrorKind::Query,
                        "the Redis server did not answer within 60 s; the connection was closed",
                    ))
                }
            },
        }
    }

    /// A failure of the connection while the session is open.
    fn lost(&self, e: &RedisError) -> AppError {
        let message = match self.report.message() {
            Some(m) => m,
            None if e.kind() == redis::ErrorKind::Parse => {
                Violation::Malformed.message(&RESP_LIMITS)
            }
            None => "the connection to the Redis server was lost".into(),
        };
        AppError::new(ErrorKind::ConnectionLost, message)
    }

    /// `cmds` on database `db`, in one round trip on the shared connection (spec R4): their
    /// replies, a server error being a `Value::ServerError` of its own. For the key reads
    /// and writes of Tasks 4 and 5.
    ///
    /// Redis runs every command that follows a refused `SELECT`, on the database the
    /// connection was on: an `UNLINK` after a refused `SELECT 99` would delete a key of
    /// database 0. So the driver never sends a command in the same round as a `SELECT`.
    /// The session tracks the database its connection is on (`selected`), set only by a
    /// `SELECT` whose reply said OK and forgotten after any failure of the connection; a
    /// call on another database first sends `SELECT db` ALONE and checks its reply (refused:
    /// `Invalid` for a database that does not exist, `Query` for an ACL refusal, and
    /// nothing else is sent); a call on the tracked database sends no `SELECT` at all. The
    /// calls of a session take turns (`selected` is held from the `SELECT` to the last
    /// reply), so no other call can move the connection in between. `cmds` must not
    /// change the database themselves (`SELECT` is refused here).
    pub async fn pipeline(&self, db: u32, cmds: &[Cmd]) -> AppResult<Vec<Value>> {
        if cmds.iter().any(is_select) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "SELECT is sent by the driver itself, never in a call's commands",
            ));
        }
        let mut stopped = self.shared.stopped.subscribe();
        if *stopped.borrow_and_update() || self.shared.ended.load(Ordering::SeqCst) {
            return Err(closed());
        }
        // Waiting for its turn: a cancel meanwhile ends it.
        let mut selected = tokio::select! {
            biased;
            _ = stopped.wait_for(|s| *s) => return Err(cancelled()),
            held = self.selected.lock() => held,
        };
        if *selected != Some(db) {
            // Unknown until the reply says otherwise.
            let previous = selected.take();
            let mut conn = self.conn.clone();
            let select = command("SELECT", &[db.to_string().as_bytes()]);
            match self
                .call(async move { conn.send_packed_command(&select).await })
                .await?
            {
                Value::Okay => *selected = Some(db),
                Value::ServerError(e) => {
                    // A refused SELECT leaves the connection where it was.
                    *selected = previous;
                    return Err(select_refused(db, &e));
                }
                _ => {
                    self.shared.stop();
                    return Err(AppError::new(
                        ErrorKind::ConnectionLost,
                        format!("unexpected reply to SELECT {db}; the connection was closed"),
                    ));
                }
            }
        }
        if cmds.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for c in cmds {
            pipe.add_command(c.clone());
        }
        let count = cmds.len();
        let mut conn = self.conn.clone();
        let replies = match self
            .call(async move { conn.send_packed_commands(&pipe, 0, count).await })
            .await
        {
            Ok(replies) => replies,
            Err(e) => {
                *selected = None;
                return Err(e);
            }
        };
        if replies.len() != count {
            *selected = None;
            self.shared.stop();
            return Err(AppError::new(
                ErrorKind::ConnectionLost,
                Violation::Malformed.message(&RESP_LIMITS),
            ));
        }
        Ok(replies)
    }

    /// The database a schema names (`db3` → 3); none = the connection's.
    fn schema_db(&self, schema: Option<&str>) -> AppResult<u32> {
        schema.map_or(Ok(self.db), key::schema_db)
    }

    fn schemas(&self) -> Vec<String> {
        (0..self.databases).map(key::schema_name).collect()
    }
}

/// `HELLO` (no argument), else `INFO server` (Redis 5, a `HELLO` refused by the ACL or
/// renamed), else unknown. `NOAUTH` on either: a password is needed.
async fn ask_server<F, Fut>(ask: &F) -> AppResult<ServerInfo>
where
    F: Fn(Cmd) -> Fut,
    Fut: Future<Output = AppResult<Value>>,
{
    match ask(redis::cmd("HELLO")).await? {
        Value::ServerError(e) if e.code() == "NOAUTH" => return Err(needs_password()),
        Value::ServerError(_) => {}
        v => {
            if let Some(info) = server::parse_hello(&v) {
                return Ok(info);
            }
        }
    }
    match ask(command("INFO", &[b"server"])).await? {
        Value::ServerError(e) if e.code() == "NOAUTH" => Err(needs_password()),
        v => Ok(server::text(&v)
            .as_deref()
            .and_then(server::parse_info_server)
            .unwrap_or_else(ServerInfo::unknown)),
    }
}

/// `CONFIG GET databases`, else `INFO keyspace` (both may be refused by the ACL or
/// renamed on a managed service), see [`server::database_count`].
async fn ask_databases<F, Fut>(ask: &F) -> AppResult<u32>
where
    F: Fn(Cmd) -> Fut,
    Fut: Future<Output = AppResult<Value>>,
{
    let config =
        server::parse_config_databases(&ask(command("CONFIG", &[b"GET", b"databases"])).await?);
    let keyspace = match config {
        Some(_) => Vec::new(),
        None => server::text(&ask(command("INFO", &[b"keyspace"])).await?)
            .map(|t| server::parse_info_keyspace(&t))
            .unwrap_or_default(),
    };
    Ok(server::database_count(config, &keyspace))
}

#[async_trait]
impl SessionBase for RedisSession {
    fn server_version(&self) -> String {
        self.server.version.clone()
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        Ok(self.schemas())
    }

    /// Nothing: keys are listed by `scan_keys`, a page at a time.
    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        self.schema_db(schema)?;
        Ok(Vec::new())
    }

    /// The elements of a key (bytes of a string): `TYPE`, then its length command.
    async fn count_rows(&self, obj: &ObjectRef, _exact_threshold: u64) -> AppResult<RowCount> {
        let db = self.schema_db(obj.schema.as_deref())?;
        let k = key::unescape(&obj.name)?;
        let kind = match self
            .pipeline(db, &[command("TYPE", &[k.as_slice()])])
            .await?
            .pop()
        {
            Some(Value::ServerError(e)) => return Err(server_error(&e)),
            Some(v) => server::text(&v).unwrap_or_default(),
            None => String::new(),
        };
        let length = match kind.as_str() {
            "none" => return Err(AppError::new(ErrorKind::NotFound, "key not found")),
            "string" => "STRLEN",
            "hash" => "HLEN",
            "list" => "LLEN",
            "set" => "SCARD",
            "zset" => "ZCARD",
            "stream" => "XLEN",
            other => {
                return Err(AppError::new(
                    ErrorKind::Invalid,
                    format!("keys of type {} have no element count", cut_text(other)),
                ));
            }
        };
        match self
            .pipeline(db, &[command(length, &[k.as_slice()])])
            .await?
            .pop()
        {
            Some(Value::Int(n)) => Ok(RowCount::Exact(n.max(0) as u64)),
            Some(Value::ServerError(e)) => Err(server_error(&e)),
            _ => Err(AppError::new(
                ErrorKind::Query,
                format!("unexpected reply to {length}"),
            )),
        }
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(RedisCanceller(self.shared.clone()))
    }

    async fn close(&self) -> AppResult<()> {
        self.shared.stop();
        Ok(())
    }

    fn is_lost(&self) -> bool {
        self.shared.is_stopped() || self.shared.ended.load(Ordering::SeqCst)
    }

    fn tls_state(&self) -> TlsState {
        self.tls
    }

    /// Nothing to complete: Redis has no tables nor columns.
    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        self.schema_db(schema)?;
        Ok(Catalog {
            schema: schema.map(String::from),
            tables: Vec::new(),
        })
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        Ok(self.schemas())
    }
}

#[async_trait]
impl KeyValueSession for RedisSession {
    async fn keyspace(&self) -> AppResult<Vec<DbKeyspace>> {
        self.read_keyspace().await
    }

    async fn scan_keys(&self, db: u32, scan: &KeyScan) -> AppResult<KeyScanPage> {
        self.scan_page(db, scan).await
    }

    async fn key_info(&self, db: u32, key: &[u8]) -> AppResult<KeyInfo> {
        self.read_key_info(db, key).await
    }

    async fn delete_key(&self, db: u32, key: &[u8]) -> AppResult<bool> {
        self.unlink_key(db, key).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::tls::SslMode;
    use stream::RedisIo;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    #[test]
    fn credentials_debug_redacts_user_and_password() {
        let c = Credentials {
            user: Some("acl-user-x".into()),
            password: Some("s3cret-value".into()),
        };
        let out = format!("{c:?}");
        assert!(
            !out.contains("s3cret-value") && !out.contains("acl-user-x"),
            "{out}"
        );
        assert!(out.contains("<redacted>"));
        let none = format!(
            "{:?}",
            Credentials {
                user: None,
                password: None
            }
        );
        assert!(none.contains("None"), "{none}");
    }

    #[test]
    fn database_index_reads_the_setting() {
        assert_eq!(database_index(None).unwrap(), 0);
        assert_eq!(database_index(Some("")).unwrap(), 0);
        assert_eq!(database_index(Some("15")).unwrap(), 15);
        // The workspace's schema, as a reconnect gives it back.
        assert_eq!(database_index(Some("db3")).unwrap(), 3);
        assert_eq!(database_index(Some("db0")).unwrap(), 0);
        for bad in ["x", "-1", "+1", " 1", "4294967296", "db", "db01", "DB3"] {
            assert_eq!(
                database_index(Some(bad)).unwrap_err().kind,
                ErrorKind::Invalid,
                "{bad}"
            );
        }
    }

    #[test]
    fn auth_messages_are_fixed() {
        let e = auth_refused(
            "WRONGPASS",
            "invalid username-password pair or user is disabled.",
        );
        assert_eq!(e.kind, ErrorKind::Auth);
        assert!(
            e.message.contains("wrong user name or password"),
            "{}",
            e.message
        );
        let e = auth_refused(
            "ERR",
            "AUTH <password> called without any password configured for the default user. \
             Are you sure your configuration is correct?",
        );
        assert!(e.message.contains("remove the password"), "{}", e.message);
        let e = auth_refused("ERR", "Client sent AUTH, but no password is set");
        assert!(e.message.contains("remove the password"), "{}", e.message);
        assert_eq!(
            auth_refused("ERR", "invalid password").message,
            "authentication failed: wrong password"
        );
    }

    /// One command of a RESP request (`*N` then N bulk strings), read off the stream.
    async fn read_command(s: &mut DuplexStream) -> Option<Vec<Vec<u8>>> {
        async fn line(s: &mut DuplexStream) -> Option<String> {
            let mut out = Vec::new();
            loop {
                let b = s.read_u8().await.ok()?;
                if b == b'\n' {
                    out.pop();
                    return String::from_utf8(out).ok();
                }
                out.push(b);
            }
        }
        let n: usize = line(s).await?.strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::new();
        for _ in 0..n {
            let len: usize = line(s).await?.strip_prefix('$')?.parse().ok()?;
            let mut arg = vec![0u8; len + 2];
            s.read_exact(&mut arg).await.ok()?;
            arg.truncate(len);
            args.push(arg);
        }
        Some(args)
    }

    /// The commands a fake server received, each as its arguments.
    type Received = Arc<Mutex<Vec<Vec<Vec<u8>>>>>;

    /// A fake Redis on a duplex stream: `reply(command)` answers each command, `None`
    /// never answers again. Returns the stream to give the session, and every command
    /// received.
    fn fake(
        reply: impl Fn(&[Vec<u8>]) -> Option<Vec<u8>> + Send + 'static,
    ) -> (Box<dyn RedisIo>, Received) {
        let (client, mut server) = tokio::io::duplex(64 * 1024);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Some(cmd) = read_command(&mut server).await {
                log.lock().unwrap().push(cmd.clone());
                match reply(&cmd) {
                    Some(bytes) => {
                        if server.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            }
        });
        (Box::new(client), seen)
    }

    /// A clear-text stream.
    fn plain(io: Box<dyn RedisIo>) -> Opened {
        Opened {
            io,
            tls: TlsState::Off,
        }
    }

    /// A RESP bulk string.
    fn bulk(text: &str) -> Vec<u8> {
        format!("${}\r\n{text}\r\n", text.len()).into_bytes()
    }

    const HELLO7: &[u8] = b"*8\r\n$6\r\nserver\r\n$5\r\nredis\r\n$7\r\nversion\r\n$5\r\n7.4.1\r\n\
                            $4\r\nmode\r\n$10\r\nstandalone\r\n$4\r\nrole\r\n$6\r\nmaster\r\n";

    /// A standalone Redis 7 that answers the handshake, `TYPE` (a hash) and `HLEN` 3, and
    /// keeps `BLOCK` forever.
    fn redis7(cmd: &[Vec<u8>]) -> Option<Vec<u8>> {
        let name = String::from_utf8_lossy(&cmd[0]).to_ascii_uppercase();
        Some(match name.as_str() {
            "HELLO" => HELLO7.to_vec(),
            "CONFIG" => b"*2\r\n$9\r\ndatabases\r\n$2\r\n20\r\n".to_vec(),
            "TYPE" => b"+hash\r\n".to_vec(),
            "HLEN" => b":3\r\n".to_vec(),
            "BLOCK" => return None,
            _ => b"+OK\r\n".to_vec(),
        })
    }

    fn no_creds() -> Credentials {
        Credentials {
            user: None,
            password: None,
        }
    }

    fn obj(schema: &str, name: &str) -> ObjectRef {
        ObjectRef {
            schema: Some(schema.into()),
            name: name.into(),
        }
    }

    #[tokio::test]
    async fn handshake_reads_version_mode_and_databases() {
        let (io, seen) = fake(redis7);
        let creds = Credentials {
            user: Some("app".into()),
            password: Some("pw".into()),
        };
        let s = RedisSession::start(plain(io), 3, creds).await.unwrap();
        assert_eq!(s.server_version(), "Redis 7.4.1");
        assert_eq!(s.list_schemas().await.unwrap().len(), 20);
        assert_eq!(s.list_databases().await.unwrap()[19], "db19");
        assert_eq!(
            s.count_rows(&obj("db5", "a:\\x00"), 0).await.unwrap(),
            RowCount::Exact(3)
        );
        let names: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|c| {
                c.iter()
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        assert_eq!(names[0], "AUTH app pw");
        assert_eq!(names[1], "SELECT 3");
        assert!(
            names.contains(&"CLIENT SETINFO LIB-NAME TableMax".to_string()),
            "{names:?}"
        );
        assert!(names.contains(&"HELLO".to_string()), "{names:?}");
        assert!(
            !names.iter().any(|n| n.starts_with("INFO")),
            "HELLO answered: {names:?}"
        );
        // Each browser call starts with SELECT of its database; the key is sent as bytes.
        // The first call on db 5 selects it alone; the next one is already there.
        let tail = &names[names.len() - 3..];
        assert_eq!(tail, ["SELECT 5", "TYPE a:\u{0}", "HLEN a:\u{0}"]);
        // Database 3 (the settings', selected by the handshake) is selected again, alone.
        let before = names.len();
        s.count_rows(&obj("db3", "k"), 0).await.unwrap();
        let names = seen.lock().unwrap().len();
        assert_eq!(names - before, 3, "SELECT 3, TYPE, HLEN");
        s.close().await.unwrap();
        assert!(s.is_lost());
        let e = s.count_rows(&obj("db5", "k"), 0).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }

    /// #709: the session reports what its stream negotiated (#612), for every mode Redis
    /// takes.
    #[tokio::test]
    async fn the_session_reports_its_negotiated_tls_state() {
        let cases = [
            (SslMode::Disable, TlsState::Off),
            (SslMode::Require, TlsState::Unverified),
            (SslMode::VerifyCa, TlsState::VerifiedCa),
            (SslMode::VerifyFull, TlsState::Verified),
        ];
        for (mode, want) in cases {
            let (io, _) = fake(redis7);
            let opened = stream::Opened {
                io,
                tls: TlsState::negotiated(mode, mode != SslMode::Disable),
            };
            let s = RedisSession::start(opened, 0, no_creds()).await.unwrap();
            assert_eq!(SessionBase::tls_state(&s), want, "{mode:?}");
            s.close().await.unwrap();
        }
    }

    #[tokio::test]
    async fn no_auth_without_a_password_and_old_servers_fall_back() {
        // Redis 5: no HELLO, no CONFIG for this user; INFO answers.
        let (io, seen) = fake(|cmd| {
            let name = String::from_utf8_lossy(&cmd[0]).to_ascii_uppercase();
            Some(match name.as_str() {
                "HELLO" => b"-ERR unknown command 'HELLO'\r\n".to_vec(),
                "CONFIG" => b"-ERR unknown command 'CONFIG'\r\n".to_vec(),
                "INFO" if cmd[1] == b"server" => {
                    bulk("# Server\r\nredis_version:5.0.14\r\nredis_mode:standalone\r\n")
                }
                "INFO" => bulk("# Keyspace\r\ndb40:keys=1,expires=0\r\n"),
                _ => b"+OK\r\n".to_vec(),
            })
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        assert_eq!(s.server_version(), "Redis 5.0.14");
        assert_eq!(s.list_schemas().await.unwrap().len(), 41);
        let seen = seen.lock().unwrap();
        assert!(
            !seen.iter().any(|c| c[0] == b"AUTH" || c[0] == b"SELECT"),
            "{seen:?}"
        );
    }

    /// `reply` for one command name, `+OK` for every other.
    fn on(name: &'static str, reply: &'static [u8]) -> impl Fn(&[Vec<u8>]) -> Option<Vec<u8>> {
        move |c| {
            let hit = c[0].eq_ignore_ascii_case(name.as_bytes());
            Some(if hit {
                reply.to_vec()
            } else {
                b"+OK\r\n".to_vec()
            })
        }
    }

    async fn start_with(io: Box<dyn RedisIo>, tls: bool) -> AppError {
        let creds = Credentials {
            user: Some("app".into()),
            password: Some("pw-x".into()),
        };
        let tls = if tls {
            TlsState::Unverified
        } else {
            TlsState::Off
        };
        let e = RedisSession::start(Opened { io, tls }, 7, creds)
            .await
            .unwrap_err();
        assert!(!e.message.contains("pw-x"), "{}", e.message);
        e
    }

    #[tokio::test]
    async fn refusals_at_connect_are_explained() {
        let wrongpass = b"-WRONGPASS invalid username-password pair or user is disabled.\r\n";
        let cluster = b"*4\r\n$7\r\nversion\r\n$5\r\n7.4.1\r\n$4\r\nmode\r\n$7\r\ncluster\r\n";
        let sentinel = b"*4\r\n$7\r\nversion\r\n$5\r\n7.2.4\r\n$4\r\nmode\r\n$8\r\nsentinel\r\n";
        let cases: [(&'static str, &'static [u8], ErrorKind, &str); 6] = [
            (
                "AUTH",
                wrongpass,
                ErrorKind::Auth,
                "wrong user name or password",
            ),
            (
                "HELLO",
                b"-NOAUTH Authentication required.\r\n",
                ErrorKind::Auth,
                "requires a password",
            ),
            (
                "SELECT",
                b"-ERR DB index is out of range\r\n",
                ErrorKind::Invalid,
                "database 7 does not exist",
            ),
            ("HELLO", cluster, ErrorKind::Connection, "Redis Cluster"),
            ("HELLO", sentinel, ErrorKind::Connection, "Sentinel"),
            // A server error that happens to quote the password is withheld whole.
            (
                "SELECT",
                b"-ERR pw-x is not a database\r\n",
                ErrorKind::Connection,
                "cannot connect to the Redis server",
            ),
        ];
        for (name, reply, kind, text) in cases {
            let (io, _) = fake(on(name, reply));
            let e = start_with(io, false).await;
            assert_eq!(e.kind, kind, "{name}: {}", e.message);
            assert!(e.message.contains(text), "{name}: {}", e.message);
        }
    }

    /// What a wrong or hostile server sends instead of a Redis reply: a fixed message,
    /// at once, and nothing of the announced size is kept.
    #[tokio::test]
    async fn hostile_replies_end_the_handshake() {
        let ssh: &[u8] = b"SSH-2.0-OpenSSH_9.6\r\n";
        // Nesting 10,000 deep.
        let deep: &'static [u8] = b"*1\r\n".repeat(10_000).leak();
        let cases: [(&[u8], Violation); 9] = [
            (b"$536870912\r\nabc", Violation::ReplyTooLarge),
            (b":000000000000000000000000000000", Violation::NotRedis),
            (ssh, Violation::NotRedis),
            (b"HTTP/1.1 400 Bad Request\r\n\r\n", Violation::NotRedis),
            (b"\x15\x03\x03\x00\x02\x02\x46", Violation::TlsRecord),
            (b"$-5\r\n", Violation::NotRedis),
            (b"$99999999999\r\n", Violation::BulkTooLarge),
            (b"*2147483648\r\n", Violation::TooManyElements),
            (deep, Violation::TooDeep),
        ];
        for (bytes, violation) in cases {
            let (io, _) = fake(move |_| Some(bytes.to_vec()));
            let start = Instant::now();
            let e = start_with(io, false).await;
            assert_eq!(
                (e.kind, e.message.clone()),
                (ErrorKind::Connection, violation.message(&RESP_LIMITS)),
                "{:?}",
                String::from_utf8_lossy(bytes)
            );
            assert!(start.elapsed() < Duration::from_secs(2));
        }
        // A plain client whose server closes the connection: does it need TLS?
        let (client, server) = tokio::io::duplex(1024);
        drop(server);
        let e = start_with(Box::new(client), false).await;
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Connection, stream::CLOSED_ON_PLAIN)
        );
        let (client, server) = tokio::io::duplex(1024);
        drop(server);
        let e = start_with(Box::new(client), true).await;
        assert_eq!(e.kind, ErrorKind::Connection);
        assert_ne!(e.message, stream::CLOSED_ON_PLAIN);
    }

    /// A server that never answers, or whose reply never ends: the handshake gives up at
    /// HANDSHAKE_TIMEOUT.
    #[tokio::test(start_paused = true)]
    async fn silent_or_endless_servers_time_out() {
        let replies: [Option<&'static [u8]>; 3] =
            [None, Some(b"$1000\r\nabc"), Some(b"+OK still going")];
        for reply in replies {
            let (io, _) = fake(move |_| reply.map(<[u8]>::to_vec));
            let start = tokio::time::Instant::now();
            let e = start_with(io, false).await;
            assert_eq!(e.kind, ErrorKind::Connection, "{}", e.message);
            assert!(
                e.message.contains("did not answer in time"),
                "{}",
                e.message
            );
            let took = start.elapsed();
            assert!(took >= HANDSHAKE_TIMEOUT && took < HANDSHAKE_TIMEOUT + Duration::from_secs(1));
        }
    }

    #[tokio::test]
    async fn cancel_returns_at_once_and_marks_lost() {
        let (io, _) = fake(|c| if c[0] == b"TYPE" { None } else { redis7(c) });
        let s = Arc::new(RedisSession::start(plain(io), 0, no_creds()).await.unwrap());
        let busy = {
            let s = s.clone();
            tokio::spawn(async move { s.count_rows(&obj("db0", "k"), 0).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!busy.is_finished() && !s.is_lost());
        let start = Instant::now();
        s.canceller().cancel().await.unwrap();
        let e = busy.await.unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(start.elapsed() < Duration::from_millis(500));
        assert!(s.is_lost());
        // Later calls do not wait either: the connection is gone.
        let e = s.count_rows(&obj("db0", "k"), 0).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConnectionLost);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_without_answer_closes_the_connection_at_the_bound() {
        let (io, _) = fake(|c| if c[0] == b"TYPE" { None } else { redis7(c) });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let start = tokio::time::Instant::now();
        let e = s.count_rows(&obj("db0", "k"), 0).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        let took = start.elapsed();
        assert!(took >= CALL_TIMEOUT && took < CALL_TIMEOUT + Duration::from_secs(1));
        assert!(s.is_lost());
    }

    #[tokio::test]
    async fn a_hostile_reply_in_a_session_loses_the_connection() {
        let (io, _) = fake(|c| {
            if c[0] == b"TYPE" {
                Some(b"*2147483648\r\n".to_vec())
            } else {
                redis7(c)
            }
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let e = s.count_rows(&obj("db0", "k"), 0).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message),
            (
                ErrorKind::ConnectionLost,
                Violation::TooManyElements.message(&RESP_LIMITS)
            )
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !s.is_lost() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the driver task ends");
    }

    #[tokio::test]
    async fn browser_calls_check_their_database_and_key() {
        let (io, _) = fake(|c| {
            if c[0] == b"SELECT" && c[1] == b"99" {
                Some(b"-ERR DB index is out of range\r\n".to_vec())
            } else if c[0] == b"TYPE" && c[1] == b"gone" {
                Some(b"+none\r\n".to_vec())
            } else if c[0] == b"TYPE" && c[1] == b"mod" {
                Some(b"+ReJSON-RL\r\n".to_vec())
            } else {
                redis7(c)
            }
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let kind = |r: AppResult<RowCount>| r.unwrap_err().kind;
        assert_eq!(
            kind(s.count_rows(&obj("db99", "k"), 0).await),
            ErrorKind::Invalid
        );
        assert_eq!(
            kind(s.count_rows(&obj("db0", "gone"), 0).await),
            ErrorKind::NotFound
        );
        assert_eq!(
            kind(s.count_rows(&obj("db0", "mod"), 0).await),
            ErrorKind::Invalid
        );
        assert_eq!(
            kind(s.count_rows(&obj("DB0", "k"), 0).await),
            ErrorKind::Invalid
        );
        assert_eq!(
            kind(s.count_rows(&obj("db0", "bad\\q"), 0).await),
            ErrorKind::Invalid
        );
        assert_eq!(
            s.list_objects(Some("x")).await.unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert!(s.list_objects(Some("db3")).await.unwrap().is_empty());
        assert!(s.catalog(Some("db3")).await.unwrap().tables.is_empty());
        assert!(!s.is_lost(), "refusals keep the connection");
    }

    /// A database the server refuses (out of range, or an ACL that refuses `SELECT`):
    /// the commands of the call are never sent, so they cannot run on the database the
    /// connection used last.
    #[tokio::test]
    async fn a_refused_select_sends_nothing_after_it() {
        let refusals: [(&'static [u8], ErrorKind); 2] = [
            (b"-ERR DB index is out of range\r\n", ErrorKind::Invalid),
            (
                b"-NOPERM User app has no permissions to run the 'select' command\r\n",
                ErrorKind::Query,
            ),
        ];
        for (refusal, kind) in refusals {
            let (io, seen) = fake(move |c| {
                if c[0] == b"SELECT" && c[1] == b"3" {
                    Some(refusal.to_vec())
                } else {
                    redis7(c)
                }
            });
            let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
            // The connection last used database 0.
            s.count_rows(&obj("db0", "victim"), 0).await.unwrap();
            let unlink = command("UNLINK", &[b"victim"]);
            let e = s
                .pipeline(3, std::slice::from_ref(&unlink))
                .await
                .unwrap_err();
            assert_eq!(e.kind, kind, "{}", e.message);
            // Asked again: checked again, still nothing sent.
            assert_eq!(s.pipeline(3, &[unlink]).await.unwrap_err().kind, kind);
            let seen = seen.lock().unwrap();
            assert!(!seen.iter().any(|c| c[0] == b"UNLINK"), "{seen:?}");
            let selects = seen.iter().filter(|c| c[0] == b"SELECT" && c[1] == b"3");
            assert_eq!(selects.count(), 2, "SELECT 3 alone, twice");
            assert!(!s.is_lost());
        }
    }

    /// The names of the commands a fake received, with their arguments.
    fn names(seen: &Received) -> Vec<String> {
        seen.lock()
            .unwrap()
            .iter()
            .map(|c| {
                c.iter()
                    .map(|a| String::from_utf8_lossy(a).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    fn get(key: &str) -> Cmd {
        command("GET", &[key.as_bytes()])
    }

    /// A `SELECT` that passed once and is refused later, after another database was used
    /// in between: the call fails and its write never reaches the server; the session
    /// still knows where its connection is.
    #[tokio::test]
    async fn a_select_refused_later_sends_nothing_either() {
        let selects_of_3 = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = selects_of_3.clone();
        let (io, seen) = fake(move |c| {
            if c[0] == b"SELECT" && c[1] == b"3" && count.fetch_add(1, Ordering::SeqCst) > 0 {
                return Some(
                    b"-NOPERM User app has no permissions to run the 'select' command\r\n".to_vec(),
                );
            }
            redis7(c)
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        s.pipeline(3, &[get("a")]).await.unwrap();
        s.pipeline(0, &[get("b")]).await.unwrap();
        let unlink = command("UNLINK", &[b"a"]);
        let e = s.pipeline(3, &[unlink]).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query, "{}", e.message);
        // Still on database 0: no SELECT for it.
        s.pipeline(0, &[get("c")]).await.unwrap();
        // After the handshake (two CLIENT SETINFO, HELLO, CONFIG GET).
        assert_eq!(
            names(&seen)[4..],
            [
                "SELECT 3", "GET a", "SELECT 0", "GET b", "SELECT 3", "GET c"
            ]
        );
        assert!(!s.is_lost());
    }

    /// Two calls on the same database: one `SELECT`, alone, and never a `SELECT` in a
    /// call's commands.
    #[tokio::test]
    async fn calls_on_the_same_database_select_it_once() {
        let (io, seen) = fake(redis7);
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        s.pipeline(5, &[get("a")]).await.unwrap();
        s.pipeline(5, &[get("b"), get("c")]).await.unwrap();
        assert_eq!(names(&seen)[4..], ["SELECT 5", "GET a", "GET b", "GET c"]);
        let select = command("SELECT", &[b"1"]);
        let e = s.pipeline(5, &[get("d"), select]).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Invalid);
        assert_eq!(names(&seen).len(), 8, "nothing sent");
    }

    /// A new connection (a reconnect opens a new session) knows nothing of where it is:
    /// its first call selects, even the database of the settings.
    #[tokio::test]
    async fn a_new_connection_selects_again() {
        for _ in 0..2 {
            let (io, seen) = fake(redis7);
            let s = RedisSession::start(plain(io), 3, no_creds()).await.unwrap();
            s.pipeline(3, &[get("a")]).await.unwrap();
            let names = names(&seen);
            assert_eq!(names[0], "SELECT 3", "the handshake's");
            assert_eq!(names[names.len() - 2..], ["SELECT 3", "GET a"]);
        }
    }

    /// Calls on two databases at once take turns: each runs on its own database (the fake
    /// answers `GET` with the database its connection is on).
    #[tokio::test]
    async fn concurrent_calls_run_on_their_own_database() {
        let current = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let on = current.clone();
        let (io, _) = fake(move |c| {
            if c[0] == b"SELECT" {
                let db = String::from_utf8_lossy(&c[1]).parse().unwrap();
                on.store(db, Ordering::SeqCst);
                return Some(b"+OK\r\n".to_vec());
            }
            if c[0] == b"GET" {
                return Some(format!(":{}\r\n", on.load(Ordering::SeqCst)).into_bytes());
            }
            redis7(c)
        });
        let s = Arc::new(RedisSession::start(plain(io), 0, no_creds()).await.unwrap());
        let mut calls = Vec::new();
        for i in 0..40u32 {
            let s = s.clone();
            calls.push(tokio::spawn(async move {
                let db = 1 + i % 2;
                let got = s.pipeline(db, &[get("k"), get("k")]).await.unwrap();
                assert_eq!(got, [Value::Int(db.into()), Value::Int(db.into())]);
            }));
        }
        for call in calls {
            call.await.unwrap();
        }
    }

    /// A RESP bulk string of any bytes.
    fn bulk_bytes(b: &[u8]) -> Vec<u8> {
        let mut out = format!("${}\r\n", b.len()).into_bytes();
        out.extend_from_slice(b);
        out.extend_from_slice(b"\r\n");
        out
    }

    /// The browser sends `SCAN` with the pattern and the type as arguments of their own,
    /// never `KEYS`; binary keys come back escaped; a key gone between `SCAN` and `TYPE`
    /// is left out; `PTTL -1` is "no expiry".
    #[tokio::test]
    async fn scan_sends_scan_only_with_its_arguments() {
        const BIN: &[u8] = b"\x00\xff:a\\b\n c";
        let (io, seen) = fake(|c| {
            Some(match c[0].as_slice() {
                b"SCAN" => {
                    let mut r = b"*2\r\n$1\r\n0\r\n*3\r\n".to_vec();
                    for k in [BIN, b"gone", b"t"] {
                        r.extend(bulk_bytes(k));
                    }
                    r
                }
                b"TYPE" if c[1] == b"gone" => b"+none\r\n".to_vec(),
                b"TYPE" => b"+hash\r\n".to_vec(),
                b"PTTL" if c[1] == b"t" => b":1500\r\n".to_vec(),
                b"PTTL" if c[1] == b"gone" => b":-2\r\n".to_vec(),
                b"PTTL" => b":-1\r\n".to_vec(),
                _ => return redis7(c),
            })
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let scan = KeyScan {
            cursor: "0".into(),
            search: "user".into(),
            kind: Some("hash".into()),
        };
        let page = s.scan_keys(4, &scan).await.unwrap();
        assert_eq!(page.cursor, "0");
        let keys: Vec<(&str, Option<i64>)> =
            page.keys.iter().map(|k| (k.key.as_str(), k.ttl_ms)).collect();
        assert_eq!(keys, [("\\x00\\xff:a\\\\b\\x0a c", None), ("t", Some(1500))]);
        assert_eq!(key::unescape(&page.keys[0].key).unwrap(), BIN);
        let seen = seen.lock().unwrap();
        let scan = seen.iter().find(|c| c[0] == b"SCAN").unwrap();
        let expected: [&[u8]; 8] = [
            b"SCAN",
            b"0",
            b"MATCH",
            b"*[uU][sS][eE][rR]*",
            b"COUNT",
            b"1000",
            b"TYPE",
            b"hash",
        ];
        assert_eq!(scan, &expected.map(<[u8]>::to_vec));
        assert!(!seen.iter().any(|c| c[0].eq_ignore_ascii_case(b"KEYS")));
        assert!(seen.iter().any(|c| c[0] == b"TYPE" && c[1] == BIN));
    }

    /// The header of a key: what the server refuses is unknown (`None`), never 0, and does
    /// not fail the rest; a missing key is `NotFound`.
    #[tokio::test]
    async fn key_info_keeps_what_the_server_gives() {
        let noperm = b"-NOPERM User app has no permissions to run the 'memory|usage' command\r\n";
        let (io, seen) = fake(move |c| {
            Some(match c[0].as_slice() {
                b"TYPE" if c[1] == b"gone" => b"+none\r\n".to_vec(),
                b"TYPE" => b"+list\r\n".to_vec(),
                b"PTTL" => b":-1\r\n".to_vec(),
                b"OBJECT" => b"-ERR unknown command 'OBJECT'\r\n".to_vec(),
                b"MEMORY" => noperm.to_vec(),
                b"LLEN" => b":0\r\n".to_vec(),
                // "raced" is deleted between TYPE and its length.
                b"EXISTS" if c[1] == b"raced" => b":0\r\n".to_vec(),
                b"EXISTS" => b":1\r\n".to_vec(),
                _ => return redis7(c),
            })
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let info = s.key_info(2, b"l").await.unwrap();
        assert_eq!(
            info,
            KeyInfo {
                key: "l".into(),
                kind: "list".into(),
                ttl_ms: None,
                length: Some(0),
                encoding: None,
                memory_bytes: None,
            }
        );
        let raced = s.key_info(2, b"raced").await.unwrap();
        assert_eq!(raced.length, None, "a key gone since TYPE has no length, not 0");
        let e = s.key_info(2, b"gone").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound);
        let seen = names(&seen);
        assert!(seen.contains(&"MEMORY USAGE l SAMPLES 5".to_string()), "{seen:?}");
    }

    /// `UNLINK`, `DEL` on a server without it; the count says whether a key went.
    #[tokio::test]
    async fn delete_unlinks_or_falls_back_to_del() {
        let (io, seen) = fake(|c| {
            Some(match c[0].as_slice() {
                b"UNLINK" => b"-ERR unknown command 'UNLINK', with args beginning with: 'k' \r\n".to_vec(),
                b"DEL" if c[1] == b"k" => b":1\r\n".to_vec(),
                b"DEL" => b":0\r\n".to_vec(),
                _ => return redis7(c),
            })
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        assert!(s.delete_key(1, b"k").await.unwrap());
        assert!(!s.delete_key(1, b"other").await.unwrap());
        let seen = names(&seen);
        assert_eq!(
            seen[seen.len() - 4..],
            ["UNLINK k", "DEL k", "UNLINK other", "DEL other"]
        );
        let (io, _) = fake(|c| {
            if c[0] == b"UNLINK" {
                Some(b"-NOPERM User reader has no permissions to run the 'unlink' command\r\n".to_vec())
            } else {
                redis7(c)
            }
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let e = s.delete_key(0, b"k").await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::Query);
        assert!(e.message.starts_with("NOPERM"), "{}", e.message);
    }

    /// A cancel while `UNLINK` is in flight (the server never answers): `Cancelled` at
    /// once and the session lost; whether the key went is unknown to the driver.
    #[tokio::test]
    async fn a_cancel_during_unlink_returns_and_loses_the_session() {
        let (io, seen) = fake(|c| if c[0] == b"UNLINK" { None } else { redis7(c) });
        let s = Arc::new(RedisSession::start(plain(io), 0, no_creds()).await.unwrap());
        let busy = {
            let s = s.clone();
            tokio::spawn(async move { s.delete_key(0, b"k").await })
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            while !names(&seen).iter().any(|n| n == "UNLINK k") {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("UNLINK sent");
        s.canceller().cancel().await.unwrap();
        let e = busy.await.unwrap().unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled);
        assert!(s.is_lost());
        assert!(!names(&seen).iter().any(|n| n.starts_with("DEL")), "no fallback after a cancel");
    }

    /// Server error texts reach the interface cut, without control nor format
    /// characters, the code included (one "word" of any length).
    #[tokio::test]
    async fn server_texts_are_cut_and_cleaned() {
        fn hostile() -> Vec<u8> {
            let mut e = b"-E".to_vec();
            e.extend(std::iter::repeat_n(b'x', 300_000));
            e.extend_from_slice("\x1b[2J\x07\0 detail \u{202E}txet\u{200B}\r\n".as_bytes());
            e
        }
        let (io, _) = fake(|c| {
            if c[0] == b"TYPE" {
                Some(hostile())
            } else {
                redis7(c)
            }
        });
        let s = RedisSession::start(plain(io), 0, no_creds()).await.unwrap();
        let e = s.count_rows(&obj("db0", "k"), 0).await.unwrap_err();
        let (io, _) = fake(|c| {
            if c[0] == b"AUTH" {
                Some(hostile())
            } else {
                redis7(c)
            }
        });
        let auth = start_with(io, false).await;
        for e in [e, auth] {
            assert!(
                e.message.chars().count() <= 230,
                "{} chars",
                e.message.len()
            );
            assert!(
                !e.message.chars().any(|c| c.is_control() || is_format(c)),
                "{:?}",
                e.message
            );
        }
        assert_eq!(
            cut_text("a\u{202E}b\u{2066}c\u{FEFF}d\u{E0041}e\u{1b}f"),
            "abcdef"
        );
    }
}
