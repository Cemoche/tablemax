//! MongoDB driver (official `mongodb` crate, rustls + ring): a database is a TableMax
//! schema, a collection a table, a view a view. Read only.
//!
//! Cancel: every call of a session races its session's cancel signal, so `canceller()`
//! returns at once from whatever is in flight (`Cancelled`; the abandoned operation's
//! connection is dropped by the driver). Reads that can run long carry a `maxTimeMS`, so
//! nothing abandoned keeps running on the server. The document reads of one collection
//! (`query`) also race a signal of their own (`reads_canceller`), so the interface stops
//! one tab's query without failing what the rest of the workspace has in flight.

pub mod bson_value;
pub mod explain;
pub mod export;
pub mod info;
pub mod input;
pub mod options;
pub mod query;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mongodb::bson::{Document, doc};
use mongodb::results::CollectionType;
use mongodb::{Client, Database};
use tokio::sync::Notify;

use super::catalog::{Catalog, CatalogTable};
use super::{
    AnySession, Canceller, ConnectParams, DbObject, ObjectKind, ObjectRef, RowCount, SessionBase,
};
use crate::error::{AppError, AppResult, ErrorKind, withhold_if_password};
use crate::ssh::tunnel::SshTunnel;

/// Lowest wire version the driver speaks: MongoDB 4.4.
pub const MIN_WIRE_VERSION: i32 = 9;
/// MongoDB error codes this driver branches on.
pub(crate) const UNAUTHORIZED: i32 = 13;
const AUTHENTICATION_FAILED: i32 = 18;
/// `CommandNotFound`: what MongoDB 4.4.0 and 4.4.1 answer to `hello` (it exists from 4.4.2;
/// checked on a real 4.4.0 server, #774).
const COMMAND_NOT_FOUND: i32 = 59;

/// Whether the server refused the app's `hello` as an unknown command, so the legacy
/// `isMaster` (same fields, answered by every version) is sent instead.
fn hello_is_unknown(e: &mongodb::error::Error) -> bool {
    matches!(e.kind.as_ref(), mongodb::error::ErrorKind::Command(c) if c.code == COMMAND_NOT_FOUND)
}

fn too_old(found: Option<i64>) -> AppError {
    let found = found.map_or_else(String::new, |v| format!(" (it reports wire version {v})"));
    AppError::new(
        ErrorKind::Connection,
        format!("MongoDB 4.4 or newer is required: this server is older{found}"),
    )
}

/// The largest message a MongoDB server announces (`maxMessageSizeBytes` of `hello`, the
/// same from 4.4 to 8). The driver reads a reply of whatever size a server announced in a
/// connection's handshake, up to 2 GiB (#672).
pub const MAX_MESSAGE_SIZE_BYTES: i64 = 48_000_000;

/// A number of a `hello` reply. A missing field, a string and any other type are `None`
/// (not refused: the driver's own handshake requires an `i32` there and fails the
/// connection otherwise); a `Double` is cut to a whole number (`NaN` is 0).
fn hello_number(hello: &Document, key: &str) -> Option<i64> {
    match hello.get(key) {
        Some(mongodb::bson::Bson::Int32(v)) => Some(i64::from(*v)),
        Some(mongodb::bson::Bson::Int64(v)) => Some(*v),
        Some(mongodb::bson::Bson::Double(v)) => Some(*v as i64),
        _ => None,
    }
}

/// Refuses a server older than MongoDB 4.4 from its `hello` reply (`maxWireVersion`), and
/// one that announces larger messages than a MongoDB server does (`maxMessageSizeBytes`).
///
/// This only makes the app refuse to go on USING a server whose own `hello` announces an
/// oversized limit (#672). The app's own `hello`, the authentication replies and the
/// monitors' heartbeats are read before it, under the limit of their connection's handshake,
/// which the app never sees: what bounds every read is the vendored driver's cap at 48 MiB
/// (`vendor/mongodb/src/tablemax.rs`, #770).
pub fn check_hello(hello: &Document) -> AppResult<()> {
    match hello_number(hello, "maxWireVersion") {
        Some(v) if v >= i64::from(MIN_WIRE_VERSION) => {}
        other => return Err(too_old(other)),
    }
    if hello_number(hello, "maxMessageSizeBytes").is_some_and(|v| v > MAX_MESSAGE_SIZE_BYTES) {
        return Err(AppError::new(ErrorKind::Connection, TOO_LARGE));
    }
    Ok(())
}

/// Said when a server announces (or sends) more than a MongoDB server does. No number: the
/// limit that refused a reply is the driver's (48 MiB before the handshake) or the one the
/// server announced, and the server's values stay out of the message.
const TOO_LARGE: &str =
    "this server announces or sends replies larger than a MongoDB server sends: refused";

/// A server selection timeout's message cut down to why the last server could not be used
/// (bad certificate, refused connection...), without the topology dump.
fn selection_message(message: &str) -> String {
    const CAUSE: &str = "Error: Kind: ";
    match message.find(CAUSE) {
        Some(i) => {
            let cause = &message[i + CAUSE.len()..];
            let cause = cause.find(", labels:").map_or(cause, |j| &cause[..j]);
            format!("cannot reach the server: {cause}")
        }
        None => message.to_string(),
    }
}

/// The driver's "proxy host" is the SSH tunnel's local end (the only proxy this app ever
/// gives it, see `options`): said as what the user set up.
fn name_the_tunnel(message: &str) -> String {
    message.replace(
        "An error occurred when connecting to a proxy host",
        "cannot connect through the SSH tunnel",
    )
}

/// The message of a driver error without its debug wrapping (labels, sources).
fn describe(e: &mongodb::error::Error) -> String {
    use mongodb::error::ErrorKind as K;
    match e.kind.as_ref() {
        K::Command(c) if c.code == UNAUTHORIZED => unauthorized_message(&c.message),
        K::Command(c) => format!("{} ({})", c.message, c.code_name),
        K::ServerSelection { message, .. } => name_the_tunnel(&selection_message(message)),
        kind => name_the_tunnel(&kind.to_string()),
    }
}

/// The server's "not authorized on <db> to execute command { … }" without the command it
/// echoes (the whole filter, the session id): which database, and that it was refused.
fn unauthorized_message(message: &str) -> String {
    let refused = match message.find(" to execute command") {
        Some(end) => &message[..end],
        None => "not authorized",
    };
    format!("{refused} to run this command (Unauthorized)")
}

/// The driver refused the server for its version (see `compatibility_error_message` in
/// the crate).
fn is_too_old(message: &str) -> bool {
    message.contains("driver requires at least")
}

/// The message of a reply refused for its nesting (#619): the `bson` crate (our copy,
/// `vendor/bson`) decodes at most `MAX_NESTING` levels, in the driver's own reads (handshake,
/// heartbeats, `$clusterTime`, errors) as in ours.
pub(crate) fn too_deep_message() -> String {
    format!(
        "the server's reply is nested too deeply (more than {} levels)",
        mongodb::bson::nesting::MAX_NESTING
    )
}

/// The driver refused a reply for the size its header announced (`Message::read_from`:
/// over the connection's `maxMessageSizeBytes`, 48 MiB before the handshake).
fn is_too_large(message: &str) -> bool {
    message.contains("Message length ") && message.contains(" over maximum ")
}

/// The message of a reply refused for its size (#672): the same words as [`TOO_LARGE`].
pub(crate) fn too_large_message() -> String {
    TOO_LARGE.to_string()
}

/// A driver error as an `AppError`. `connected`: the session was open, so a network
/// failure means the connection was lost (the manager then rebuilds it).
fn map_error(e: &mongodb::error::Error, connected: bool) -> AppError {
    use mongodb::error::ErrorKind as K;
    let network = if connected {
        ErrorKind::ConnectionLost
    } else {
        ErrorKind::Connection
    };
    // Anywhere in the error: a handshake refused for it comes back as a server selection
    // failure, with the cause inside the topology's description.
    if e.to_string().contains(mongodb::bson::nesting::NESTING_ERROR) {
        let kind = match e.kind.as_ref() {
            K::ServerSelection { .. } => network,
            _ => ErrorKind::Query,
        };
        return AppError::new(kind, too_deep_message());
    }
    if is_too_large(&e.to_string()) {
        let kind = match e.kind.as_ref() {
            K::ServerSelection { .. } => network,
            _ => ErrorKind::Query,
        };
        return AppError::new(kind, too_large_message());
    }
    let message = describe(e);
    if is_too_old(&message) {
        return too_old(None);
    }
    let kind = match e.kind.as_ref() {
        K::Authentication { .. } => ErrorKind::Auth,
        K::Command(c) if c.code == AUTHENTICATION_FAILED => ErrorKind::Auth,
        K::Command(_) | K::Write(_) | K::BulkWrite(_) | K::InsertMany(_) => ErrorKind::Query,
        K::InvalidArgument { .. } | K::InvalidTlsConfig { .. } => ErrorKind::Invalid,
        K::Io(_)
        | K::ServerSelection { .. }
        | K::ConnectionPoolCleared { .. }
        | K::DnsResolve { .. }
        | K::ProxyConnect { .. }
        | K::Shutdown => network,
        _ => ErrorKind::Query,
    };
    AppError::new(kind, message)
}

/// `map_error` for a connection attempt, through [`withhold_if_password`].
fn map_connect_error(e: &mongodb::error::Error, password: Option<&str>) -> AppError {
    withhold_if_password(map_error(e, false), password, "MongoDB")
}

/// [`map_connect_error`] for a command the connect runs (`hello`, `buildInfo`). The options
/// were accepted by then, so whatever the server does (a refused or malformed reply, one over
/// the size limit, a command error) the attempt failed: `Connection`, not `Query` or `Invalid`
/// (#785). `Auth` keeps its kind.
fn map_connect_command_error(e: &mongodb::error::Error, password: Option<&str>) -> AppError {
    let mut error = map_connect_error(e, password);
    if matches!(error.kind, ErrorKind::Query | ErrorKind::Invalid) {
        error.kind = ErrorKind::Connection;
    }
    error
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

fn closed() -> AppError {
    AppError::new(ErrorKind::ConnectionLost, "the connection is closed")
}

/// How long a server that accepted the connection may take to answer the app's own `hello`
/// and `buildInfo`, on top of `serverSelectionTimeoutMS` (the driver has no socket timeout:
/// `connectTimeoutMS` bounds the TCP connection and server selection bounds finding a
/// server, nothing bounds a command that never gets its reply).
const CONNECT_REPLY_GRACE: Duration = Duration::from_secs(5);
/// How long closing a client that connect gave up on may take.
const CONNECT_SHUTDOWN_BOUND: Duration = Duration::from_secs(3);

/// Runs a command of the connect on `session` (see [`connect_mongo`]); a server that has no
/// sessions (no `logicalSessionTimeoutMinutes`) refuses an explicit one: the command is then
/// run without it.
async fn connect_command(
    admin: &Database,
    command: Document,
    session: &mut Option<mongodb::ClientSession>,
) -> mongodb::error::Result<Document> {
    if let Some(s) = session.as_mut() {
        match admin.run_command(command.clone()).session(s).await {
            Err(e) if matches!(e.kind.as_ref(), mongodb::error::ErrorKind::SessionsNotSupported) => {
                *session = None;
            }
            other => return other,
        }
    }
    admin.run_command(command).await
}

/// Opens a MongoDB session: client options (see `options`), then `hello` (reachability,
/// authentication, version ≥ 4.4, announced message size) and `buildInfo` (version string).
///
/// Both run on one explicit session, which stays out of the driver's session pool until the
/// connect is over: closing a client sends `endSessions` for the pooled sessions, and a server
/// refused for its `hello` must get no further command, whose reply would be read under the
/// limit it announced (#672). The whole exchange is bounded in time.
pub async fn connect_mongo(p: &ConnectParams) -> AppResult<AnySession> {
    let opts = options::client_options(p).await?;
    let bound = opts
        .server_selection_timeout
        .unwrap_or(options::DEFAULT_SERVER_SELECTION_TIMEOUT)
        + CONNECT_REPLY_GRACE;
    // `with_options` reads the CA / client certificate files: keep it off the runtime.
    let client = super::tls::off_runtime(move || {
        Client::with_options(opts).map_err(|e| map_connect_error(&e, None))
    })
    .await?;
    let admin = client.database("admin");
    let password = p.password.as_deref();
    let mut session = client.start_session().await.ok();
    let version = tokio::time::timeout(bound, async {
        let hello = match connect_command(&admin, doc! { "hello": 1 }, &mut session).await {
            // MongoDB 4.4.0 / 4.4.1 have no `hello`: `isMaster` carries the same fields.
            Err(e) if hello_is_unknown(&e) => {
                connect_command(&admin, doc! { "isMaster": 1 }, &mut session).await
            }
            other => other,
        }
        .map_err(|e| map_connect_command_error(&e, password))?;
        check_hello(&hello)?;
        let info = connect_command(&admin, doc! { "buildInfo": 1 }, &mut session)
            .await
            .map_err(|e| map_connect_command_error(&e, password))?;
        Ok::<_, AppError>(info.get_str("version").unwrap_or("unknown").to_string())
    })
    .await
    .unwrap_or_else(|_| {
        Err(AppError::new(
            ErrorKind::Connection,
            "the server accepted the connection but did not answer in time",
        ))
    });
    let version = match version {
        Ok(v) => v,
        Err(e) => {
            // The session is still checked out: the pool is empty, so the shutdown sends
            // nothing (`endSessions` lists the pooled sessions). Dropped after, it is
            // returned to a pool nobody uses.
            let _ = tokio::time::timeout(
                CONNECT_SHUTDOWN_BOUND,
                client.shutdown().immediate(true),
            )
            .await;
            drop(session);
            return Err(e);
        }
    };
    drop(session);
    let database = p
        .database
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(String::from);
    Ok(AnySession::Documents(Arc::new(MongoSession {
        client,
        version,
        database,
        cancel: Arc::new(Notify::new()),
        read_scopes: Mutex::default(),
        plain: Mutex::default(),
        closed: AtomicBool::new(false),
        _tunnel: p.tunnel.clone(),
    })))
}

pub struct MongoSession {
    client: Client,
    version: String,
    /// The connection's database: listed when the user may not list databases, and the
    /// one `list_objects(None)` reads.
    database: Option<String>,
    /// Woken by the canceller: every call in flight returns `Cancelled`.
    cancel: Arc<Notify>,
    /// Cancel signals of the document reads, one per collection that has (or had) reads
    /// in flight, by [`MongoSession::scope_key`]. Short lock, never held across `.await`.
    read_scopes: Mutex<HashMap<String, Arc<Notify>>>,
    /// Whether each collection read so far is a plain one (not a view, not a time series),
    /// by [`MongoSession::scope_key`]: asked once per collection and session
    /// (`MongoSession::plain_collection`). It decides the default sort and how to count.
    plain: Mutex<HashMap<String, bool>>,
    closed: AtomicBool,
    /// The SSH tunnel the client goes through: kept so that the tunnel's SOCKS end, which
    /// the client dials at any time, stays this app's for as long as the client exists.
    _tunnel: Option<Arc<SshTunnel>>,
}

struct MongoCanceller(Arc<Notify>);

#[async_trait]
impl Canceller for MongoCanceller {
    async fn cancel(&self) -> AppResult<()> {
        self.0.notify_waiters();
        Ok(())
    }
}

impl MongoSession {
    /// Runs `fut` unless the session is closed, giving up with `Cancelled` when the
    /// canceller fires meanwhile.
    async fn run<T, F>(&self, fut: F) -> AppResult<T>
    where
        F: Future<Output = AppResult<T>>,
    {
        if self.closed.load(SeqCst) {
            return Err(closed());
        }
        // Created before the call starts: `notify_waiters` reaches it from now on.
        let cancel = self.cancel.notified();
        tokio::select! {
            biased;
            _ = cancel => Err(cancelled()),
            r = fut => r,
        }
    }

    /// [`Self::run`] for a document read of `obj`: also given up (`Cancelled`) when the
    /// reads of that collection are cancelled (`DocumentSession::reads_canceller`).
    async fn run_read<T, F>(&self, obj: &ObjectRef, fut: F) -> AppResult<T>
    where
        F: Future<Output = AppResult<T>>,
    {
        let scope = self.read_scope(obj);
        // Created before the read starts, as in `run`.
        let scoped = scope.notified();
        self.run(async {
            tokio::select! {
                biased;
                _ = scoped => Err(cancelled()),
                r = fut => r,
            }
        })
        .await
    }

    /// `database.collection` of `obj` (a database name has no `.`): the key of its cancel
    /// signal and of what the session remembers about it.
    fn scope_key(&self, obj: &ObjectRef) -> String {
        let db = obj
            .schema
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.database.as_deref())
            .unwrap_or_default();
        format!("{db}.{}", obj.name)
    }

    /// The cancel signal of the document reads of `obj`.
    fn read_scope(&self, obj: &ObjectRef) -> Arc<Notify> {
        /// Signals kept before the ones nobody waits on are dropped.
        const KEPT: usize = 64;
        let mut scopes = self.read_scopes.lock().unwrap_or_else(|e| e.into_inner());
        if scopes.len() >= KEPT {
            scopes.retain(|_, signal| Arc::strong_count(signal) > 1);
        }
        scopes.entry(self.scope_key(obj)).or_default().clone()
    }

    fn db(&self, schema: Option<&str>) -> Option<Database> {
        schema
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(self.database.as_deref())
            .map(|name| self.client.database(name))
    }

    fn db_of(&self, obj: &ObjectRef) -> AppResult<Database> {
        self.db(obj.schema.as_deref())
            .ok_or_else(|| AppError::new(ErrorKind::Invalid, "no database selected"))
    }

    /// Collections and views of `db` (no `system.*`), sorted by name. A user who may not
    /// list them in full gets the names it is authorized on, as collections.
    async fn objects(&self, db: &Database) -> AppResult<Vec<(String, ObjectKind)>> {
        let full = async {
            let mut cursor = db.list_collections().await?;
            let mut out = Vec::new();
            while cursor.advance().await? {
                let spec = cursor.deserialize_current()?;
                let kind = match spec.collection_type {
                    CollectionType::View => ObjectKind::View,
                    _ => ObjectKind::Table,
                };
                out.push((spec.name, kind));
            }
            Ok::<_, mongodb::error::Error>(out)
        }
        .await;
        let mut out = match full {
            Ok(out) => out,
            Err(e) if is_unauthorized(&e) => db
                .list_collection_names()
                .authorized_collections(true)
                .await
                .map_err(|e| map_error(&e, true))?
                .into_iter()
                .map(|n| (n, ObjectKind::Table))
                .collect(),
            Err(e) => return Err(map_error(&e, true)),
        };
        out.retain(|(name, _)| !name.starts_with("system."));
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
}

fn is_unauthorized(e: &mongodb::error::Error) -> bool {
    matches!(e.kind.as_ref(), mongodb::error::ErrorKind::Command(c) if c.code == UNAUTHORIZED)
}

#[async_trait]
impl SessionBase for MongoSession {
    fn server_version(&self) -> String {
        self.version.clone()
    }

    /// The databases the user may see (`authorizedDatabases`), plus the connection's
    /// own; only the latter when listing is refused.
    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        let listed = self
            .run(async {
                self.client
                    .list_database_names()
                    .authorized_databases(true)
                    .await
                    .map_err(|e| map_error(&e, true))
            })
            .await;
        let mut names = match listed {
            Ok(names) => names,
            Err(e) if matches!(e.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost) => {
                return Err(e);
            }
            Err(_) => Vec::new(),
        };
        if let Some(db) = &self.database
            && !names.contains(db)
        {
            names.push(db.clone());
        }
        names.sort();
        Ok(names)
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        let Some(db) = self.db(schema) else {
            return Ok(Vec::new());
        };
        let objects = self.run(self.objects(&db)).await?;
        let schema = Some(db.name().to_string());
        Ok(objects
            .into_iter()
            .map(|(name, kind)| DbObject {
                schema: schema.clone(),
                name,
                kind,
            })
            .collect())
    }

    /// A plain collection: the server's estimate (collection metadata). A view or a time
    /// series (for which that "estimate" scans everything): its documents, counted up to
    /// `exact_threshold + 1`; above the threshold an estimate. Both end at the default
    /// time limit of a read (`MongoSession::count_all`).
    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount> {
        let db = self.db_of(obj)?;
        let max_time = Duration::from_millis(query::DEFAULT_MAX_TIME_MS);
        self.run(self.count_all(&db, obj, exact_threshold, max_time))
            .await
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(MongoCanceller(self.cancel.clone()))
    }

    async fn close(&self) -> AppResult<()> {
        if self.closed.swap(true, SeqCst) {
            return Ok(());
        }
        self.cancel.notify_waiters();
        self.client.clone().shutdown().immediate(true).await;
        Ok(())
    }

    fn is_lost(&self) -> bool {
        self.closed.load(SeqCst)
    }

    /// Collections and views without columns (documents have no fixed fields).
    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        let Some(db) = self.db(schema) else {
            return Ok(Catalog {
                schema: None,
                tables: Vec::new(),
            });
        };
        let objects = self.run(self.objects(&db)).await?;
        Ok(Catalog {
            schema: Some(db.name().to_string()),
            tables: objects
                .into_iter()
                .map(|(name, kind)| CatalogTable {
                    name,
                    kind,
                    columns: Vec::new(),
                })
                .collect(),
        })
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        self.list_schemas().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::Bson;

    #[test]
    fn server_too_old_is_explained() {
        for hello in [
            doc! { "isWritablePrimary": true, "maxWireVersion": 8 },
            doc! { "isWritablePrimary": true, "maxWireVersion": 6_i64 },
            doc! { "isWritablePrimary": true },
        ] {
            let e = check_hello(&hello).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Connection);
            assert!(e.message.contains("MongoDB 4.4 or newer"), "{}", e.message);
        }
        assert!(check_hello(&doc! { "maxWireVersion": 9 }).is_ok());
        assert!(check_hello(&doc! { "maxWireVersion": 21 }).is_ok());
    }

    #[test]
    fn server_announcing_larger_replies_is_refused() {
        // What MongoDB 4.4 to 8 announce, as the driver reads them (#672).
        let real = doc! {
            "maxWireVersion": 21,
            "maxBsonObjectSize": 16_777_216,
            "maxMessageSizeBytes": 48_000_000,
        };
        assert!(check_hello(&real).is_ok());
        for value in [
            Bson::Int32(i32::MAX),
            Bson::Int32(48_000_001),
            Bson::Int64(1 << 40),
            Bson::Double(1e12),
        ] {
            let mut hello = real.clone();
            hello.insert("maxMessageSizeBytes", value.clone());
            let e = check_hello(&hello).unwrap_err();
            assert_eq!(e.kind, ErrorKind::Connection, "{value}");
            assert!(e.message.contains("larger than a MongoDB server sends"), "{}", e.message);
            assert!(!e.message.contains(&value.to_string()), "{}", e.message);
        }
        // `maxBsonObjectSize` bounds nothing the driver reads: not checked.
        let mut big_documents = real.clone();
        big_documents.insert("maxBsonObjectSize", i32::MAX);
        assert!(check_hello(&big_documents).is_ok());
    }

    /// What the check does with a `maxMessageSizeBytes` that is not a plain size, pinned so
    /// that changing it is a decision (the driver's own handshake requires an `i32` there
    /// and fails the connection otherwise, which is why none of these is refused here).
    #[test]
    fn odd_message_sizes_are_pinned() {
        let accepted = |value: Option<Bson>| {
            let mut hello = doc! { "maxWireVersion": 21 };
            if let Some(v) = value {
                hello.insert("maxMessageSizeBytes", v);
            }
            check_hello(&hello).is_ok()
        };
        assert!(accepted(None), "missing: accepted");
        assert!(accepted(Some(Bson::String("2147483647".into()))), "string: accepted");
        assert!(accepted(Some(Bson::Null)), "null: accepted");
        assert!(accepted(Some(Bson::Double(f64::NAN))), "NaN: accepted (reads as 0)");
        assert!(accepted(Some(Bson::Int32(-1))), "negative: accepted");
        assert!(accepted(Some(Bson::Double(48_000_000.9))), "double within the limit: accepted");
        assert!(!accepted(Some(Bson::Double(2_147_483_647.0))), "large double: refused");
        assert!(!accepted(Some(Bson::Double(f64::INFINITY))), "infinity: refused (saturates)");
        assert!(!accepted(Some(Bson::Int64(i64::MAX))), "large int64: refused");
    }

    /// The driver's own text (`Message::read_from`; its error kind cannot be built here: the
    /// mapping is checked end to end by `tests/mongo_reply_size.rs`).
    #[test]
    fn replies_refused_for_their_size_are_recognised() {
        assert!(is_too_large(
            "The server returned an invalid reply to a database operation: Message length \
             268435456 over maximum 48000000"
        ));
        assert!(!is_too_large("Message length mismatch"));
        assert!(!too_large_message().contains("268435456"));
    }

    #[test]
    fn driver_errors_have_short_messages() {
        let selection = "Server selection timeout: No available servers. Topology: { Type: \
                         Single, Servers: [ { Address: localhost:1, Type: Unknown, Error: \
                         Kind: I/O error: invalid peer certificate: UnknownIssuer, labels: {}, \
                         source: None } ] }";
        assert_eq!(
            selection_message(selection),
            "cannot reach the server: I/O error: invalid peer certificate: UnknownIssuer"
        );
        assert_eq!(selection_message("no servers"), "no servers");
        // Through SSH the driver's "proxy host" is the tunnel: the user set up no proxy.
        let through_ssh = "Server selection timeout: No available servers. Topology: { Type: \
                           Single, Servers: [ { Address: db:27017, Type: Unknown, Error: Kind: \
                           An error occurred when connecting to a proxy host: Host unreachable, \
                           labels: {}, source: None } ] }";
        assert_eq!(
            name_the_tunnel(&selection_message(through_ssh)),
            "cannot reach the server: cannot connect through the SSH tunnel: Host unreachable"
        );
        assert!(is_too_old(
            "Server at h:1 reports wire version 8, but this version of the MongoDB Rust \
             driver requires at least 9 (MongoDB 4.4)."
        ));
        assert!(!is_too_old("Authentication failed."));
        // The command the server echoes (filter, session id) is left out.
        assert_eq!(
            unauthorized_message(
                "not authorized on admin to execute command { find: \"system.users\", filter: \
                 { user: \"root\" }, lsid: { id: UUID(\"0b0c7f5e-3f0a-4c53-9d3b-6a1d2c3e4f50\") }, \
                 $db: \"admin\" }"
            ),
            "not authorized on admin to run this command (Unauthorized)"
        );
        assert_eq!(
            unauthorized_message("Unauthorized"),
            "not authorized to run this command (Unauthorized)"
        );
    }

    /// `{a: {a: … {}}}` (or arrays, `kind` 0x04), `levels` containers deep, built as bytes.
    fn nested(levels: usize, kind: u8) -> mongodb::bson::RawDocumentBuf {
        let level = match kind {
            0x04 => Level::Array,
            _ => Level::Doc,
        };
        chain(levels, &[level])
    }

    /// One level of a [`chain`]: what holds the next one.
    #[derive(Clone, Copy, PartialEq)]
    enum Level {
        Doc,
        Array,
        /// Code with scope, whose scope holds the next level: two levels for `MAX_NESTING`.
        Code,
    }

    /// Levels of `MAX_NESTING` a [`chain`] of `levels` takes.
    fn weight(levels: usize, pattern: &[Level]) -> usize {
        (0..levels)
            .map(|i| match i {
                0 => 1,
                _ if pattern[(i - 1) % pattern.len()] == Level::Code => 2,
                _ => 1,
            })
            .sum()
    }

    /// A document `levels` levels deep, the levels below the outermost one of the kinds of
    /// `pattern` in turn, built as bytes in linear time (no recursion: a million levels).
    fn chain(levels: usize, pattern: &[Level]) -> mongodb::bson::RawDocumentBuf {
        let kind = |i: usize| if i == 0 { Level::Doc } else { pattern[(i - 1) % pattern.len()] };
        // Size of each level's value, the innermost first: a container is 5 bytes and its
        // one element (type, one-byte key, NUL); code with scope adds its length and "x".
        let mut size = vec![0_usize; levels];
        for i in (0..levels).rev() {
            let child = if i + 1 < levels { 3 + size[i + 1] } else { 0 };
            size[i] = if kind(i) == Level::Code { 10 + 5 + child } else { 5 + child };
        }
        let mut bytes = Vec::with_capacity(size[0]);
        for i in 0..levels {
            let child = if i + 1 < levels { 3 + size[i + 1] } else { 0 };
            if kind(i) == Level::Code {
                bytes.extend_from_slice(&(size[i] as i32).to_le_bytes());
                bytes.extend_from_slice(&2_i32.to_le_bytes());
                bytes.extend_from_slice(b"x\0");
            }
            bytes.extend_from_slice(&((5 + child) as i32).to_le_bytes());
            if i + 1 < levels {
                let ty = match kind(i + 1) {
                    Level::Doc => 0x03,
                    Level::Array => 0x04,
                    Level::Code => 0x0F,
                };
                let key = if kind(i) == Level::Array { b'0' } else { b'a' };
                bytes.extend_from_slice(&[ty, key, 0]);
            }
        }
        bytes.extend(std::iter::repeat_n(0_u8, levels));
        mongodb::bson::RawDocumentBuf::from_bytes(bytes).unwrap()
    }

    #[test]
    fn chains_are_valid_bson() {
        use mongodb::bson::Bson;
        let doc = Document::try_from(chain(4, &[Level::Array, Level::Code, Level::Doc]).as_ref());
        let Ok(doc) = doc else { panic!("{doc:?}") };
        let Some(Bson::Array(a)) = doc.get("a") else { panic!("{doc:?}") };
        let Some(Bson::JavaScriptCodeWithScope(c)) = a.first() else { panic!("{doc:?}") };
        assert_eq!(c.code, "x");
        assert_eq!(c.scope.get_document("a").map(Document::len), Ok(0), "{doc:?}");
        assert_eq!(weight(4, &[Level::Array, Level::Code, Level::Doc]), 5);
    }

    /// Every way the `bson` crate decodes (ours, and the driver's for each reply, fields it
    /// ignores included, failed commands it reads again from a decoded value) stops at
    /// `MAX_NESTING` levels with an error (#619): our copy of the crate is the one built
    /// (`[patch.crates-io]`). On the 2 MiB stack of a test thread.
    #[test]
    fn only_command_not_found_makes_the_connect_fall_back_to_is_master() {
        use mongodb::error::{CommandError, Error, ErrorKind as K};
        let failed = |code: i32, name: &str| {
            let c: CommandError = mongodb::bson::from_document(
                doc! { "code": code, "codeName": name, "errmsg": "no such command: 'hello'" },
            )
            .unwrap();
            Error::from(K::Command(c))
        };
        assert!(hello_is_unknown(&failed(59, "CommandNotFound")));
        assert!(!hello_is_unknown(&failed(UNAUTHORIZED, "Unauthorized")));
        assert!(!hello_is_unknown(&failed(AUTHENTICATION_FAILED, "AuthenticationFailed")));
        assert!(!hello_is_unknown(&Error::custom("no such command")));
        // `isMaster` answers with the fields `check_hello` reads: a 4.4.0 reply passes.
        let reply = doc! { "ismaster": true, "maxWireVersion": 9, "maxMessageSizeBytes": 48_000_000 };
        assert!(check_hello(&reply).is_ok());
    }

    #[test]
    fn bson_decoding_is_bounded_on_every_path() {
        use mongodb::bson::nesting::{MAX_NESTING, NESTING_ERROR};
        use mongodb::bson::{Bson, RawBsonRef, RawDocument};

        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Reply {
            ok: f64,
        }
        /// The shape the driver reads a failed command into (`CommandResponse<CommandErrorBody>`,
        /// `sasl.rs`): flattened fields, so serde buffers every other field, nested ones too.
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct ErrorReply {
            ok: Bson,
            #[serde(rename = "$clusterTime")]
            cluster_time: Option<Document>,
            #[serde(flatten)]
            body: ErrorBody,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct ErrorBody {
            #[serde(rename = "errorLabels")]
            error_labels: Option<Vec<String>>,
            #[serde(flatten)]
            command_error: mongodb::error::CommandError,
        }
        /// `r` with the fields of a failed command, decoded, then read again through the
        /// serde deserializer of decoded values (`from_bson` / `from_document`). That one
        /// counts no depth: its input, a decoded value, is bounded already.
        fn error_reply(r: &RawDocument) -> Result<Document, String> {
            let mut failed = r.to_owned();
            failed.append("ok", 0.0);
            failed.append("errmsg", "Authentication failed.");
            failed.append("code", 18);
            Document::try_from(failed.as_ref()).map_err(|e| e.to_string())
        }
        type Decode = fn(&RawDocument) -> Result<(), String>;
        let paths: [(&str, Decode); 8] = [
            ("from_bson::<ErrorReply>", |r| {
                let doc = error_reply(r)?;
                let reply = mongodb::bson::from_bson::<ErrorReply>(Bson::Document(doc));
                assert_eq!(reply.map_err(|e| e.to_string())?.body.command_error.code, 18);
                Ok(())
            }),
            ("from_document::<ErrorReply>", |r| {
                let reply = mongodb::bson::from_document::<ErrorReply>(error_reply(r)?);
                assert_eq!(reply.map_err(|e| e.to_string())?.body.command_error.code, 18);
                Ok(())
            }),
            ("Document::try_from", |r| {
                Document::try_from(r).map(drop).map_err(|e| e.to_string())
            }),
            ("Bson::try_from", |r| {
                Bson::try_from(RawBsonRef::Document(r)).map(drop).map_err(|e| e.to_string())
            }),
            ("from_slice::<Document>", |r| {
                mongodb::bson::from_slice::<Document>(r.as_bytes())
                    .map(drop)
                    .map_err(|e| e.to_string())
            }),
            ("from_slice::<Bson>", |r| {
                mongodb::bson::from_slice::<Bson>(r.as_bytes())
                    .map(drop)
                    .map_err(|e| e.to_string())
            }),
            ("Document::from_reader", |r| {
                Document::from_reader(r.as_bytes()).map(drop).map_err(|e| e.to_string())
            }),
            // An ignored field is skipped through serde, which recurses as well.
            ("from_slice::<Reply>", |r| {
                let mut with_ok = r.to_owned();
                with_ok.append("ok", 1.0);
                mongodb::bson::from_slice::<Reply>(with_ok.as_bytes())
                    .map(drop)
                    .map_err(|e| e.to_string())
            }),
        ];
        // Documents, arrays, code with scope (its scope recurses through `$code`'s own
        // serde path), and the three mixed: each refused at a million levels and past the
        // limit, read up to it.
        use Level::{Array, Code, Doc};
        let patterns: [&[Level]; 5] =
            [&[Doc], &[Array], &[Code], &[Doc, Array, Code], &[Code, Array, Code, Doc]];
        for pattern in patterns {
            let limit = (1..).take_while(|&n| weight(n, pattern) <= MAX_NESTING).last().unwrap();
            assert!(limit >= MAX_NESTING / 2, "{limit}");
            for (name, decode) in paths {
                let at = |levels| (name, levels, pattern.len(), weight(levels, pattern));
                let deep = decode(&chain(1_000_000, pattern)).unwrap_err();
                assert!(deep.contains(NESTING_ERROR), "{:?}: {deep}", at(1_000_000));
                let over = decode(&chain(limit + 1, pattern)).unwrap_err();
                assert!(over.contains(NESTING_ERROR), "{:?}: {over}", at(limit + 1));
                decode(&chain(limit, pattern)).unwrap_or_else(|e| panic!("{:?}: {e}", at(limit)));
            }
        }
        let arrays = nested(1_000_000, 0x04);
        let Some(Ok((_, RawBsonRef::Array(inner)))) = arrays.iter().next() else {
            panic!("an array");
        };
        assert!(Vec::<Bson>::try_from(inner).unwrap_err().to_string().contains(NESTING_ERROR));
    }

    #[test]
    fn deep_replies_have_their_own_message() {
        let e = mongodb::error::Error::from(
            Document::try_from(nested(1_000, 0x03).as_ref()).unwrap_err(),
        );
        let out = map_error(&e, true);
        assert_eq!(out.kind, ErrorKind::Query);
        assert_eq!(out.message, too_deep_message());
        assert!(out.message.contains("nested too deeply"), "{}", out.message);
    }

    #[tokio::test]
    async fn cancel_reaches_a_call_in_flight() {
        let notify = Arc::new(Notify::new());
        let canceller = MongoCanceller(notify.clone());
        let cancel = notify.notified();
        let pending = async {
            tokio::select! {
                biased;
                _ = cancel => Err::<(), _>(cancelled()),
                _ = std::future::pending::<()>() => Ok(()),
            }
        };
        let (r, c) = tokio::join!(pending, canceller.cancel());
        c.unwrap();
        assert_eq!(r.unwrap_err().kind, ErrorKind::Cancelled);
    }
}
