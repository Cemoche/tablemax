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
use crate::error::{AppError, AppResult, ErrorKind};
use crate::ssh::tunnel::SshTunnel;

/// Lowest wire version the driver speaks: MongoDB 4.4.
pub const MIN_WIRE_VERSION: i32 = 9;
/// MongoDB error codes this driver branches on.
pub(crate) const UNAUTHORIZED: i32 = 13;
const AUTHENTICATION_FAILED: i32 = 18;

fn too_old(found: Option<i64>) -> AppError {
    let found = found.map_or_else(String::new, |v| format!(" (it reports wire version {v})"));
    AppError::new(
        ErrorKind::Connection,
        format!("MongoDB 4.4 or newer is required: this server is older{found}"),
    )
}

/// Refuses a server older than MongoDB 4.4 from its `hello` reply (`maxWireVersion`).
pub fn check_hello(hello: &Document) -> AppResult<()> {
    let max = match hello.get("maxWireVersion") {
        Some(mongodb::bson::Bson::Int32(v)) => Some(i64::from(*v)),
        Some(mongodb::bson::Bson::Int64(v)) => Some(*v),
        Some(mongodb::bson::Bson::Double(v)) => Some(*v as i64),
        _ => None,
    };
    match max {
        Some(v) if v >= i64::from(MIN_WIRE_VERSION) => Ok(()),
        other => Err(too_old(other)),
    }
}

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
    withhold_if_password(map_error(e, false), password)
}

/// Defence in depth: the driver never puts the password in a message, so a message that
/// contains it does so by coincidence (password `admin`, "not authorized on admin").
/// Substituting it would point at the password; the whole message is replaced instead,
/// by a generic one of the same kind.
fn withhold_if_password(err: AppError, password: Option<&str>) -> AppError {
    match password {
        Some(p) if !p.is_empty() && err.message.contains(p) => {
            let message = match err.kind {
                ErrorKind::Auth => "authentication failed",
                _ => "cannot connect to the MongoDB server",
            };
            AppError::new(err.kind, message)
        }
        _ => err,
    }
}

fn cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

fn closed() -> AppError {
    AppError::new(ErrorKind::ConnectionLost, "the connection is closed")
}

/// Opens a MongoDB session: client options (see `options`), then `hello` (reachability,
/// authentication, version ≥ 4.4) and `buildInfo` (version string).
pub async fn connect_mongo(p: &ConnectParams) -> AppResult<AnySession> {
    let opts = options::client_options(p).await?;
    // `with_options` reads the CA / client certificate files: keep it off the runtime.
    let client = super::tls::off_runtime(move || {
        Client::with_options(opts).map_err(|e| map_connect_error(&e, None))
    })
    .await?;
    let admin = client.database("admin");
    let password = p.password.as_deref();
    let version = async {
        let hello = admin
            .run_command(doc! { "hello": 1 })
            .await
            .map_err(|e| map_connect_error(&e, password))?;
        check_hello(&hello)?;
        let info = admin
            .run_command(doc! { "buildInfo": 1 })
            .await
            .map_err(|e| map_connect_error(&e, password))?;
        Ok::<_, AppError>(info.get_str("version").unwrap_or("unknown").to_string())
    }
    .await;
    let version = match version {
        Ok(v) => v,
        Err(e) => {
            client.shutdown().immediate(true).await;
            return Err(e);
        }
    };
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

    #[test]
    fn a_message_containing_the_password_is_withheld_whole() {
        let err = AppError::new(
            ErrorKind::Query,
            "not authorized on admin to execute command { hello: 1 }",
        );
        let out = withhold_if_password(err, Some("admin"));
        assert_eq!(out.kind, ErrorKind::Query);
        assert_eq!(out.message, "cannot connect to the MongoDB server");
        assert!(!out.message.contains("<redacted>"));
        assert!(!out.message.contains("admin"));

        let auth = AppError::new(
            ErrorKind::Auth,
            "SCRAM failure for user a: Authentication failed.",
        );
        let out = withhold_if_password(auth, Some("a"));
        assert_eq!(out.kind, ErrorKind::Auth);
        assert_eq!(out.message, "authentication failed");

        // No password, an empty one, or no match: the message is kept as is.
        for pw in [None, Some(""), Some("s3cret-pw")] {
            let err = AppError::new(ErrorKind::Connection, "cannot reach the server: refused");
            let out = withhold_if_password(err, pw);
            assert_eq!(out.message, "cannot reach the server: refused", "{pw:?}");
        }
    }

    /// `{a: {a: … {}}}` (or arrays, `kind` 0x04), `levels` containers deep, built as bytes.
    fn nested(levels: usize, kind: u8) -> mongodb::bson::RawDocumentBuf {
        let mut bytes = Vec::with_capacity(8 * levels);
        for i in (1..levels).rev() {
            bytes.extend_from_slice(&((5 + 8 * i) as i32).to_le_bytes());
            bytes.extend_from_slice(&[kind, if kind == 0x04 { b'0' } else { b'a' }, 0]);
        }
        bytes.extend_from_slice(&[5, 0, 0, 0, 0]);
        bytes.extend(std::iter::repeat_n(0_u8, levels - 1));
        mongodb::bson::RawDocumentBuf::from_bytes(bytes).unwrap()
    }

    /// Every way the `bson` crate decodes (ours, and the driver's for each reply, fields it
    /// ignores included) stops at `MAX_NESTING` levels with an error (#619): our copy of
    /// the crate is the one built (`[patch.crates-io]`). On the 2 MiB stack of a test thread.
    #[test]
    fn bson_decoding_is_bounded_on_every_path() {
        use mongodb::bson::nesting::{MAX_NESTING, NESTING_ERROR};
        use mongodb::bson::{Bson, RawBsonRef, RawDocument};

        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct Reply {
            ok: f64,
        }
        type Decode = fn(&RawDocument) -> Result<(), String>;
        let paths: [(&str, Decode); 6] = [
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
        for kind in [0x03, 0x04] {
            for (name, decode) in paths {
                let deep = decode(&nested(1_000_000, kind)).unwrap_err();
                assert!(deep.contains(NESTING_ERROR), "{name} {kind}: {deep}");
                let over = decode(&nested(MAX_NESTING + 1, kind)).unwrap_err();
                assert!(over.contains(NESTING_ERROR), "{name} {kind}: {over}");
                decode(&nested(MAX_NESTING, kind)).unwrap_or_else(|e| panic!("{name}: {e}"));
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
