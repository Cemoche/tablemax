//! `ClickHouseSession` (Task 7 of the ClickHouse plan; spec §6.4, §6.5, §6.8): a SQL
//! session over the HTTP transport (`http.rs`), its results decoded by `tsv.rs`.
//!
//! # Connection
//!
//! Opening sends one probe without any setting (a `readonly = 1` user refuses every
//! setting): the server's version, the user, the current database and the user's
//! `readonly` level. That level decides the settings of every later request
//! ([`settings_for`], the table of spec §6.4) and is handed to the transport, which then
//! refuses to send a setting at level 1.
//!
//! # Requests
//!
//! Every request is independent (HTTP): no server session here (the SQL tab's comes with
//! Task 9), the configured database named in each, `FORMAT TabSeparatedWithNamesAndTypes`
//! written after TableMax's own SQL ([`with_format`]). A result is capped at
//! `MAX_RESULT_ROWS` rows (then the response is dropped and the set marked truncated); a
//! body cut or ending in the server's exception is an error, never a partial result.
//!
//! # Cancel (spec §6.8)
//!
//! Each running request is registered with its `query_id` and its [`AbortHandle`]. The
//! session's canceller aborts all of them (each call returns `Cancelled` at once, its
//! connection closed), then sends `KILL QUERY WHERE query_id IN (…) AND user = currentUser()
//! ASYNC` on a new
//! connection to the address each one reached (through SSH: the tunnel), without any
//! server session and without `readonly`: a query that has sent nothing yet, or one of a
//! `readonly = 1` user, is not stopped by the abort alone. `query_cancellable` arms a
//! canceller for its own request only. On 25.8 the `KILL QUERY … WHERE` needs
//! `SELECT(query_id, user, query) ON system.processes`, even for the user's own queries
//! (verified: code 497 without it). A user without that right gets `Cancelled` at once and a
//! cancel that fails with the server's refusal; its query runs on server side until it ends
//! (at level 0 or 2 the server stops a read when its client goes away, through
//! `readonly=2` and `cancel_http_readonly_queries_on_client_close=1`).
//!
//! # What is not here yet
//!
//! `execute` (Task 9) is `Invalid`; grid edits (`apply`) always are: ClickHouse is read
//! only in the grid. `table_info` / `table_ddl` / `table_identity` (Task 8) read the
//! `system.*` tables and `SHOW CREATE` (`meta.rs`).

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;

use super::http::{
    AbortHandle, AbortSignal, ChRequest, Chunk, HttpClient, HttpTarget, abort_pair,
};
use super::meta;
use super::tsv::{BodyEnd, Fidelity, TsvDecoder};
use crate::driver::catalog::{Catalog, DbRoutine};
use crate::driver::cancel::StatementCancel;
use crate::driver::meta::{TableInfo, object_not_found};
use crate::driver::query::{FilterCombine, SqlParam, Statement, build_filtered_count, read_count};
use crate::driver::tls::{self, TlsState};
use crate::driver::dml::ApplyOutcome;
use crate::driver::{
    Canceller, ConnectParams, DbObject, Dialect, ObjectKind, ObjectRef, ResultSet,
    RowCount, Session, SessionBase, StatementOutcome,
};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::{CONNECT_TIMEOUT, Route};
use crate::value::{CellValue, MAX_RESULT_ROWS, filtered_count_cap};

/// The format of every result (spec §6.2).
pub const FORMAT: &str = "TabSeparatedWithNamesAndTypes";

/// ClickHouse's `ACCESS_DENIED` (the user lacks a grant).
const ACCESS_DENIED: u16 = 497;

/// How long `close()` waits for the `KILL QUERY` of what was running.
pub const CLOSE_KILL_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The probe sent at connection, without any setting (spec §6.4).
pub const PROBE_SQL: &str = "SELECT version(), currentUser(), currentDatabase(), \
     toUInt8(getSetting('readonly'))";

/// Who a request is for: its settings depend on it ([`settings_for`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// TableMax's own reads: metadata, counts, grid pages.
    Internal,
    /// A statement of the user that the safe-mode classifier calls a read (Task 9).
    UserRead,
    /// Any other statement of the user (Task 9).
    UserWrite,
    /// The `KILL QUERY` of a cancel.
    Kill,
}

/// The settings of a request of `kind` for a user whose `readonly` level is
/// `server_readonly` (spec §6.4):
///
/// | setting | level 0 | level 2 | level 1 |
/// |---|---|---|---|
/// | `cancel_http_readonly_queries_on_client_close=1` | every kind | every kind | none |
/// | `readonly=2` | `Internal`, `UserRead` | `Internal`, `UserRead` | none |
/// | `stream_like_engine_allow_direct_select=0` | `Internal` | `Internal` | none |
/// | `default_format=TabSeparatedWithNamesAndTypes` | `UserRead`, `UserWrite` | same | none |
///
/// A level 1 user may not change any setting (code 164): nothing is sent, and the format
/// goes in the SQL. A level the server never reports (above 2) is treated as 1: nothing.
/// `readonly=2` is sent at level 2 too (a level 2 user may send it): the level is read once
/// at connection, and a read must stay guarded if an administrator lowers it meanwhile.
/// For the same reason Task 9's `UserRead` must not rely on the cached level to skip the
/// guard.
pub fn settings_for(kind: RequestKind, server_readonly: u8) -> Vec<(&'static str, String)> {
    if !matches!(server_readonly, 0 | 2) {
        return Vec::new();
    }
    let mut out = vec![("cancel_http_readonly_queries_on_client_close", "1".to_string())];
    if matches!(kind, RequestKind::Internal | RequestKind::UserRead) {
        out.push(("readonly", "2".to_string()));
    }
    if kind == RequestKind::Internal {
        out.push(("stream_like_engine_allow_direct_select", "0".to_string()));
    }
    if matches!(kind, RequestKind::UserRead | RequestKind::UserWrite) {
        out.push(("default_format", FORMAT.to_string()));
    }
    out
}

/// `sql` with the result format written after it, on a line of its own (a trailing `--`
/// comment cannot swallow it). For TableMax's own statements, which end with no `;`.
pub(crate) fn with_format(sql: &str) -> String {
    format!("{}\nFORMAT {FORMAT}", sql.trim_end())
}

/// A new `query_id`: `tablemax-<uuid v4>` (the characters `KILL QUERY` accepts).
fn new_query_id() -> String {
    format!("tablemax-{}", uuid::Uuid::new_v4())
}

/// TableMax's own `query_id`s only: `[a-z0-9-]`, written in a `KILL QUERY` literal.
fn killable(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `KILL QUERY WHERE query_id IN ('…', …) AND user = currentUser() ASYNC` (never another
/// user's query, whatever rights the session's user has) for the ids [`killable`] accepts; `None`
/// when none is.
pub(crate) fn kill_sql(ids: &[String]) -> Option<String> {
    let list: Vec<String> = ids
        .iter()
        .filter(|id| killable(id))
        .map(|id| format!("'{id}'"))
        .collect();
    (!list.is_empty()).then(|| {
        format!(
            "KILL QUERY WHERE query_id IN ({}) AND user = currentUser() ASYNC",
            list.join(", ")
        )
    })
}

/// Whether a server of `version` cuts a response that fails mid-stream (25.8 and later,
/// verified on 25.8): then the decoder's "old-style" rule (a complete body whose last line
/// looks like an exception) is off, as it gives false positives there.
fn cuts_failed_responses(version: &str) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(major), Some(minor)) => (major, minor) >= (25, 8),
        _ => false,
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn not_yet(what: &str) -> AppError {
    AppError::new(
        ErrorKind::Invalid,
        format!("{what} is not supported by this connection yet"),
    )
}

/// The requests running now, by registration number.
#[derive(Default)]
struct Running {
    next: AtomicU64,
    map: Mutex<HashMap<u64, (String, AbortHandle)>>,
}

impl Running {
    fn register(self: &Arc<Self>, query_id: String, handle: AbortHandle) -> Registered {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        lock(&self.map).insert(n, (query_id, handle));
        Registered {
            running: self.clone(),
            n,
        }
    }

    fn all(&self) -> Vec<(String, AbortHandle)> {
        lock(&self.map).values().cloned().collect()
    }
}

/// A request's place in [`Running`], left when it ends (also when its future is dropped).
struct Registered {
    running: Arc<Running>,
    n: u64,
}

impl Drop for Registered {
    fn drop(&mut self) {
        lock(&self.running.map).remove(&self.n);
    }
}

/// Aborts `targets` at once, then asks the server to stop them: one `KILL QUERY … ASYNC`
/// per address the requests reached. The first error of a kill is returned (the abort
/// itself cannot fail).
async fn abort_and_kill(
    client: &HttpClient,
    server_readonly: u8,
    targets: Vec<(String, AbortHandle)>,
) -> AppResult<()> {
    let mut by_peer: BTreeMap<Option<SocketAddr>, Vec<String>> = BTreeMap::new();
    for (id, handle) in targets {
        handle.abort();
        by_peer.entry(handle.peer()).or_default().push(id);
    }
    let mut first_err = None;
    for (peer, ids) in by_peer {
        let Some(sql) = kill_sql(&ids) else { continue };
        let req = ChRequest {
            sql,
            params: Vec::new(),
            settings: settings_for(RequestKind::Kill, server_readonly),
            query_id: new_query_id(),
            database: None,
            session: None,
            retry_safe: false,
        };
        if let Err(e) = client.send_on(peer, &req).await {
            first_err.get_or_insert(e);
        }
    }
    first_err.map_or(Ok(()), Err)
}

/// The canceller of a whole session: every request running when it is called.
struct SessionCanceller {
    client: HttpClient,
    server_readonly: u8,
    running: Arc<Running>,
}

#[async_trait]
impl Canceller for SessionCanceller {
    async fn cancel(&self) -> AppResult<()> {
        abort_and_kill(&self.client, self.server_readonly, self.running.all()).await
    }
}

/// The canceller of one request (`query_cancellable`).
struct RequestCanceller {
    client: HttpClient,
    server_readonly: u8,
    query_id: String,
    handle: AbortHandle,
}

#[async_trait]
impl Canceller for RequestCanceller {
    async fn cancel(&self) -> AppResult<()> {
        let target = vec![(self.query_id.clone(), self.handle.clone())];
        abort_and_kill(&self.client, self.server_readonly, target).await
    }
}

/// A live ClickHouse session (see the module docs).
pub struct ClickHouseSession {
    client: HttpClient,
    version: String,
    server_readonly: u8,
    /// The database named in each request: the configured one, else `None` (the user's
    /// default, which is [`Self::current_database`]).
    database: Option<String>,
    /// The database the probe ran in.
    current_database: String,
    user: String,
    tls_state: TlsState,
    old_style_exceptions: bool,
    running: Arc<Running>,
    lost: AtomicBool,
}

impl std::fmt::Debug for ClickHouseSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClickHouseSession")
            .field("client", &self.client)
            .field("version", &self.version)
            .field("server_readonly", &self.server_readonly)
            .field("database", &self.database)
            .finish_non_exhaustive()
    }
}

impl ClickHouseSession {
    /// Opens a session: the route (the workspace's tunnel or counter, else a direct TCP
    /// route of its own), TLS from `p.ssl`, then the probe, bounded by `CONNECT_TIMEOUT`.
    pub async fn connect(p: &ConnectParams) -> AppResult<ClickHouseSession> {
        let tls_config = tls::rustls_client_config_async(&p.ssl).await?;
        // Every connection of the client goes through this TLS configuration or fails:
        // there is no clear-text fallback (no `prefer`).
        let tls_state = TlsState::negotiated(p.ssl.mode, tls_config.is_some());
        let route = p.route().unwrap_or_else(|| Route {
            host: p.host.clone(),
            port: p.port,
            traffic: Arc::default(),
            tunnel: None,
        });
        let client = HttpClient::new(HttpTarget {
            route,
            tls: tls_config,
            host: p.host.clone(),
            port: p.port,
            user: p.user.clone(),
            password: p.password.clone(),
        })?;
        let database = p.database.clone().filter(|d| !d.is_empty());
        let mut session = ClickHouseSession {
            client,
            version: String::new(),
            server_readonly: 1,
            database,
            current_database: String::new(),
            user: String::new(),
            tls_state,
            old_style_exceptions: true,
            running: Arc::default(),
            lost: AtomicBool::new(false),
        };
        let probe = tokio::time::timeout(CONNECT_TIMEOUT, session.probe())
            .await
            .map_err(|_| AppError::new(ErrorKind::Connection, "connection timed out"))??;
        let [version, user, current, readonly] = probe;
        let readonly = match readonly {
            CellValue::Int(n) => u8::try_from(n).ok(),
            _ => None,
        };
        let (Some(version), Some(user), Some(current), Some(readonly)) = (
            meta::text(&version),
            meta::text(&user),
            meta::text(&current),
            readonly,
        ) else {
            return Err(AppError::new(
                ErrorKind::Connection,
                "the server's answer to the connection probe is not ClickHouse's",
            ));
        };
        session.client.set_server_readonly(readonly);
        session.server_readonly = readonly;
        session.old_style_exceptions = !cuts_failed_responses(&version);
        session.version = version;
        session.user = user;
        session.current_database = current;
        Ok(session)
    }

    /// The probe, sent without any setting (`settings_for` is not consulted: the level is
    /// not known yet).
    async fn probe(&self) -> AppResult<[CellValue; 4]> {
        let rs = self
            .send_read(&with_format(PROBE_SQL), &[], Vec::new(), Fidelity::Full, None)
            .await?;
        let row = rs.rows.into_iter().next().unwrap_or_default();
        <[CellValue; 4]>::try_from(row).map_err(|_| {
            AppError::new(
                ErrorKind::Connection,
                "the server's answer to the connection probe is not ClickHouse's",
            )
        })
    }

    /// The user's `readonly` level read at connection (0, 1 or 2).
    pub fn server_readonly(&self) -> u8 {
        self.server_readonly
    }

    /// The database the session works in: the configured one, else the user's default.
    pub fn current_database(&self) -> &str {
        self.database.as_deref().unwrap_or(&self.current_database)
    }

    /// The user the server says the session runs as.
    pub fn user(&self) -> &str {
        &self.user
    }

    /// The transport's count of connections opened (tests).
    pub fn connections_opened(&self) -> u64 {
        self.client.connections_opened()
    }

    fn live(&self) -> AppResult<()> {
        if self.lost.load(Ordering::SeqCst) {
            return Err(AppError::new(ErrorKind::ConnectionLost, "connection lost"));
        }
        Ok(())
    }

    /// One of TableMax's own reads: `sql` (without its `FORMAT`) and its parameters.
    async fn internal(
        &self,
        sql: &str,
        params: &[SqlParam],
        fidelity: Fidelity,
        cancel: Option<&StatementCancel>,
    ) -> AppResult<ResultSet> {
        self.live()?;
        let settings = settings_for(RequestKind::Internal, self.server_readonly);
        self.send_read(&with_format(sql), params, settings, fidelity, cancel)
            .await
    }

    /// Sends a read, registered for the session's cancel (and armed on `cancel` for its
    /// own), and decodes its whole result.
    async fn send_read(
        &self,
        sql: &str,
        params: &[SqlParam],
        settings: Vec<(&'static str, String)>,
        fidelity: Fidelity,
        cancel: Option<&StatementCancel>,
    ) -> AppResult<ResultSet> {
        let query_id = new_query_id();
        let (handle, signal) = abort_pair();
        let _registered = self.running.register(query_id.clone(), handle.clone());
        let req = ChRequest {
            sql: sql.to_string(),
            params: params.to_vec(),
            settings,
            query_id: query_id.clone(),
            database: self.database.clone(),
            session: None,
            retry_safe: true,
        };
        let Some(cancel) = cancel else {
            return self.read(&req, fidelity, &signal).await;
        };
        cancel.arm(Arc::new(RequestCanceller {
            client: self.client.clone(),
            server_readonly: self.server_readonly,
            query_id,
            handle,
        }))?;
        let out = self.read(&req, fidelity, &signal).await;
        cancel.disarm().await;
        out
    }

    async fn read(
        &self,
        req: &ChRequest,
        fidelity: Fidelity,
        signal: &AbortSignal,
    ) -> AppResult<ResultSet> {
        let mut resp = self.client.send(req, signal).await?;
        let tag = resp.exception_tag.clone();
        let mut dec = TsvDecoder::new(fidelity, Some(MAX_RESULT_ROWS));
        dec.set_old_style_exceptions(self.old_style_exceptions);
        let mut rows = Vec::new();
        let end = loop {
            match resp.next_chunk(signal).await? {
                Chunk::Data(bytes) => {
                    dec.push(&bytes)
                        .map_err(|e| self.client.redact_password(e))?;
                    rows.extend(dec.take_rows());
                    if dec.is_full() {
                        break BodyEnd::Abandoned;
                    }
                }
                Chunk::End => break BodyEnd::Complete,
                Chunk::Broken => break BodyEnd::Broken,
            }
        };
        // An abandoned response closes its connection (never pooled half read).
        drop(resp);
        // The decoder's errors quote what the server wrote in a 200 body (a mid-stream
        // exception can echo the query): the password out, as the transport does for the
        // other answers.
        let (columns, rest) = dec
            .finish(end, tag.as_deref())
            .map_err(|e| self.client.redact_password(e))?;
        rows.extend(rest);
        Ok(ResultSet {
            columns,
            rows,
            truncated: end == BodyEnd::Abandoned,
        })
    }

    fn schema_or_current<'a>(&'a self, schema: Option<&'a str>) -> &'a str {
        schema.unwrap_or_else(|| self.current_database())
    }

    /// Whether `total_rows` of `db.table` counts exactly the rows this user reads: no row
    /// policy on the server (it filters reads, never `total_rows`, which would also show a
    /// restricted user the unfiltered count) and no part with lightweight-deleted rows (still
    /// counted until a merge). A check the server refuses (no right to list row policies)
    /// is a no: the capped count is right whatever the reason.
    async fn total_rows_is_visible(&self, db: &str, table: &str) -> AppResult<bool> {
        for (sql, params) in [
            (meta::ROW_POLICIES_SQL, Vec::new()),
            (
                meta::LIGHTWEIGHT_DELETED_PARTS_SQL,
                vec![db.to_string(), table.to_string()],
            ),
        ] {
            match self.metadata(sql, params).await {
                Ok(rows) => {
                    if rows.first().and_then(|r| r.first()).and_then(meta::count) != Some(0) {
                        return Ok(false);
                    }
                }
                Err(e) if matches!(e.kind, ErrorKind::Query | ErrorKind::Auth) => {
                    return Ok(false);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// The database and name of `obj` (its database, else the session's).
    fn place(&self, obj: &ObjectRef) -> (String, String) {
        (
            self.schema_or_current(obj.schema.as_deref()).to_string(),
            obj.name.clone(),
        )
    }

    async fn metadata(&self, sql: &str, params: Vec<String>) -> AppResult<Vec<Vec<CellValue>>> {
        let params: Vec<SqlParam> = params.into_iter().map(SqlParam::Text).collect();
        Ok(self
            .internal(sql, &params, Fidelity::Full, None)
            .await?
            .rows)
    }
}

#[async_trait]
impl SessionBase for ClickHouseSession {
    fn server_version(&self) -> String {
        format!("ClickHouse {}", self.version)
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        let rows = self.metadata(meta::DATABASES_SQL, Vec::new()).await?;
        Ok(rows
            .iter()
            .filter_map(|r| r.first().and_then(meta::text))
            .collect())
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        let db = self.schema_or_current(schema).to_string();
        let rows = self.metadata(&meta::objects_sql(), vec![db.clone()]).await?;
        Ok(meta::objects(&db, rows))
    }

    /// `system.tables.total_rows` where the engine keeps it (the `MergeTree` family:
    /// exact and free, whatever the threshold) and it is what the user sees
    /// ([`Self::total_rows_is_visible`]), else a count capped above `exact_threshold`.
    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount> {
        let db = self.schema_or_current(obj.schema.as_deref()).to_string();
        let rows = self
            .metadata(meta::TOTAL_ROWS_SQL, vec![db.clone(), obj.name.clone()])
            .await?;
        let Some(row) = rows.first() else {
            return Err(AppError::new(ErrorKind::NotFound, "table not found"));
        };
        if let Some(n) = row.first().and_then(meta::count)
            && self.total_rows_is_visible(&db, &obj.name).await?
        {
            return Ok(RowCount::Exact(n));
        }
        let info = TableInfo {
            object: ObjectRef {
                schema: Some(db),
                name: obj.name.clone(),
            },
            kind: ObjectKind::Table,
            columns: Vec::new(),
            primary_key: Vec::new(),
            indexes: Vec::new(),
            foreign_keys: Vec::new(),
            row_key: None,
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        };
        let cap = filtered_count_cap(exact_threshold);
        let stmt = build_filtered_count(Dialect::ClickHouse, &info, &[], FilterCombine::And, cap)?;
        let rs = self.query(&stmt).await?;
        read_count(&rs, cap)
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        Arc::new(SessionCanceller {
            client: self.client.clone(),
            server_readonly: self.server_readonly,
            running: self.running.clone(),
        })
    }

    /// Aborts what runs, asks the server to stop it (best effort, at most
    /// [`CLOSE_KILL_LIMIT`]: a `readonly = 1` user's read is not stopped by the abort
    /// alone, no setting can make it so) and closes the idle connections.
    async fn close(&self) -> AppResult<()> {
        self.lost.store(true, Ordering::SeqCst);
        let running = self.running.all();
        // The aborts happen before the first await: the kill only follows them.
        let kill = abort_and_kill(&self.client, self.server_readonly, running);
        let _ = tokio::time::timeout(CLOSE_KILL_LIMIT, kill).await;
        self.client.close_idle();
        Ok(())
    }

    fn is_lost(&self) -> bool {
        self.lost.load(Ordering::SeqCst)
    }

    /// The TLS state of the configuration every connection of the session uses: TLS with
    /// its verifier, or clear text; no connection falls back to another.
    fn tls_state(&self) -> TlsState {
        self.tls_state
    }

    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        let db = self.schema_or_current(schema).to_string();
        let rows = self.metadata(&meta::catalog_sql(), vec![db]).await?;
        Ok(meta::catalog(schema, rows))
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        self.list_schemas().await
    }
}

#[async_trait]
impl Session for ClickHouseSession {
    fn dialect(&self) -> Dialect {
        Dialect::ClickHouse
    }

    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.internal(&stmt.sql, &stmt.params, Fidelity::Preview, None)
            .await
    }

    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet> {
        self.internal(&stmt.sql, &stmt.params, Fidelity::Full, None)
            .await
    }

    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        self.internal(&stmt.sql, &stmt.params, Fidelity::Preview, Some(cancel))
            .await
    }

    /// Read only in the grid (spec §5): never a write from there.
    async fn apply(&self, _stmts: &[Statement], _expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        Err(AppError::new(
            ErrorKind::Invalid,
            "not supported by this connection",
        ))
    }

    /// The identity first, then the rest: a change between them makes the metadata newer
    /// than the identity, never older (`meta::identity_of` says what it sees and misses).
    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
        let (db, name) = self.place(obj);
        let at = vec![db.clone(), name.clone()];
        let identity = self.metadata(meta::IDENTITY_SQL, at.clone()).await?;
        let table = self.metadata(meta::TABLE_SQL, at.clone()).await?;
        let (Some(identity), Some(table)) = (identity.first(), table.first()) else {
            return Err(object_not_found(&db, &name));
        };
        let columns = self.metadata(meta::COLUMNS_SQL, at.clone()).await?;
        // `system.data_skipping_indices` needs its own grant (code 497 without it, unlike
        // `system.tables` / `system.columns`, which show what the user may read): without
        // it the skip indexes are left out (the DDL still shows them).
        let indexes = match self.metadata(meta::SKIP_INDEXES_SQL, at).await {
            Err(e) if e.code == Some(ACCESS_DENIED) => Vec::new(),
            other => other?,
        };
        let object = ObjectRef {
            schema: Some(db),
            name,
        };
        Ok(meta::table_info(
            object,
            table,
            &columns,
            &indexes,
            Some(identity),
        ))
    }

    /// The identity of `obj` now, as `table_info` reads it (one request).
    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        let (db, name) = self.place(obj);
        let rows = self
            .metadata(meta::IDENTITY_SQL, vec![db.clone(), name.clone()])
            .await?;
        match rows.first() {
            Some(row) => Ok(meta::identity_of(row)),
            None => Err(object_not_found(&db, &name)),
        }
    }

    /// `SHOW CREATE TABLE`, or `SHOW CREATE DICTIONARY` for a dictionary (the engine read
    /// first; no such object: `NotFound`).
    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String> {
        let (db, name) = self.place(obj);
        let table = self
            .metadata(meta::TABLE_SQL, vec![db.clone(), name.clone()])
            .await?;
        let Some(engine) = table.first().and_then(|r| r.first()).and_then(meta::text) else {
            return Err(object_not_found(&db, &name));
        };
        let rows = self
            .metadata(&meta::ddl_sql(&engine, &db, &name), Vec::new())
            .await?;
        rows.first()
            .and_then(|r| r.first())
            .and_then(meta::text)
            .ok_or_else(|| AppError::new(ErrorKind::Query, "the server returned no DDL"))
    }

    async fn execute(&self, _sql: &str) -> AppResult<StatementOutcome> {
        Err(not_yet("the SQL editor"))
    }

    /// ClickHouse has no routines (its functions are not listed in stage 1).
    async fn list_routines(&self, _schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(s: &[(&'static str, String)]) -> Vec<String> {
        s.iter().map(|(k, v)| format!("{k}={v}")).collect()
    }

    #[test]
    fn settings_policy_by_kind_and_readonly() {
        use RequestKind::*;
        let cancel = "cancel_http_readonly_queries_on_client_close=1";
        let ro = "readonly=2";
        let stream = "stream_like_engine_allow_direct_select=0";
        let format = "default_format=TabSeparatedWithNamesAndTypes";
        let cases: &[(RequestKind, u8, &[&str])] = &[
            (Internal, 0, &[cancel, ro, stream]),
            (Internal, 2, &[cancel, ro, stream]),
            (UserRead, 0, &[cancel, ro, format]),
            (UserRead, 2, &[cancel, ro, format]),
            (UserWrite, 0, &[cancel, format]),
            (UserWrite, 2, &[cancel, format]),
            (Kill, 0, &[cancel]),
            (Kill, 2, &[cancel]),
        ];
        for (kind, level, want) in cases {
            assert_eq!(names(&settings_for(*kind, *level)), *want, "{kind:?} {level}");
        }
        // A readonly = 1 user may change no setting: nothing, whatever the request. Nor
        // a level the server never reports.
        for kind in [Internal, UserRead, UserWrite, Kill] {
            for level in [1, 3, 255] {
                assert!(settings_for(kind, level).is_empty(), "{kind:?} {level}");
            }
        }
        // Every setting is one the transport allows, with its allowed value.
        for kind in [Internal, UserRead, UserWrite, Kill] {
            for level in [0, 2] {
                for (k, v) in settings_for(kind, level) {
                    let allowed = super::super::http::ALLOWED_SETTINGS
                        .iter()
                        .find(|(name, _)| *name == k)
                        .unwrap_or_else(|| panic!("{k} not allowed"));
                    assert!(allowed.1.contains(&v.as_str()), "{k}={v}");
                }
            }
        }
    }

    #[test]
    fn with_format_puts_the_format_on_its_own_line() {
        assert_eq!(
            with_format("SELECT 1 -- note  \n"),
            "SELECT 1 -- note\nFORMAT TabSeparatedWithNamesAndTypes"
        );
        assert_eq!(
            with_format(PROBE_SQL),
            format!("{PROBE_SQL}\nFORMAT TabSeparatedWithNamesAndTypes")
        );
    }

    #[test]
    fn kill_names_only_tablemax_query_ids() {
        let id = new_query_id();
        assert!(killable(&id), "{id}");
        assert_eq!(
            kill_sql(&[id.clone(), "x') OR 1 --".into(), "".into(), "ABC".into()]),
            Some(format!(
                "KILL QUERY WHERE query_id IN ('{id}') AND user = currentUser() ASYNC"
            ))
        );
        assert_eq!(
            kill_sql(&["a".into(), "b-1".into()]),
            Some("KILL QUERY WHERE query_id IN ('a', 'b-1') AND user = currentUser() ASYNC".into())
        );
        assert_eq!(kill_sql(&["'".into()]), None);
        assert_eq!(kill_sql(&[]), None);
    }

    #[test]
    fn old_style_exceptions_off_from_25_8() {
        for v in ["25.8.33.6", "25.10.1", "26.1"] {
            assert!(cuts_failed_responses(v), "{v}");
        }
        for v in ["25.7.1", "24.12.3.1", "23.8", "", "x.y", "25"] {
            assert!(!cuts_failed_responses(v), "{v}");
        }
    }

    #[test]
    fn registrations_leave_when_dropped() {
        let running: Arc<Running> = Arc::default();
        let (h, _s) = abort_pair();
        let a = running.register("a".into(), h.clone());
        let b = running.register("b".into(), h);
        assert_eq!(running.all().len(), 2);
        drop(a);
        let left: Vec<String> = running.all().into_iter().map(|(id, _)| id).collect();
        assert_eq!(left, ["b"]);
        drop(b);
        assert!(running.all().is_empty());
    }
}
