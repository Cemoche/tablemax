pub mod accounts;
pub mod bulk;
pub mod cancel;
pub mod catalog;
pub mod clickhouse;
pub mod ddl;
pub mod dml;
pub mod graph;
pub mod keyvalue;
pub mod meta;
pub mod mongo;
pub mod mysql;
pub mod postgres;
pub mod processes;
pub mod query;
pub mod readonly;
pub mod redis;
pub mod retry;
pub mod sql;
pub mod sqlite;
pub mod sqlserver;
pub mod stream_budget;
pub mod tls;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::error::{AppError, AppResult, ErrorKind};
use crate::relay::Route;
use crate::ssh::tunnel::SshTunnel;
use crate::store::MongoSettings;
use crate::traffic::Traffic;
use crate::value::CellValue;
use bulk::{BulkOutcome, BulkReceiver, BulkTarget};
use cancel::StatementCancel;
use catalog::{Catalog, DbRoutine};
use dml::ApplyOutcome;
use graph::SchemaGraph;
use keyvalue::KeyValueSession;
use meta::TableInfo;
use mongo::bson_value::DocFormat;
use mongo::explain::ExplainResult;
use mongo::export::{ChunkSender, DocExportFormat, ExportScope, ExportSummary};
use mongo::info::{CollectionInfo, DbStats};
use mongo::query::{DocumentPage, DocumentQuery};
use query::{Filter, FilterCombine, Statement};
use tls::SslConfig;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum DriverKind {
    Postgres,
    MySql,
    MariaDb,
    Sqlite,
    SqlServer,
    ClickHouse,
    MongoDb,
    Redis,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Dialect {
    Postgres,
    MySql,
    Sqlite,
    SqlServer,
    ClickHouse,
}

impl DriverKind {
    /// The SQL dialect of the driver; `None` for a document or key-value database.
    pub fn dialect(self) -> Option<Dialect> {
        match self {
            DriverKind::Postgres => Some(Dialect::Postgres),
            DriverKind::MySql | DriverKind::MariaDb => Some(Dialect::MySql),
            DriverKind::SqlServer => Some(Dialect::SqlServer),
            DriverKind::Sqlite => Some(Dialect::Sqlite),
            DriverKind::ClickHouse => Some(Dialect::ClickHouse),
            DriverKind::MongoDb | DriverKind::Redis => None,
        }
    }
}

/// Built by the session manager from a stored `ConnectionConfig`; never deserialized
/// from the frontend (`tunnel` is one the app opened).
#[derive(Clone)]
pub struct ConnectParams {
    pub kind: DriverKind,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: Option<String>,
    pub database: Option<String>,
    pub sqlite_path: Option<PathBuf>,
    pub ssl: SslConfig,
    /// The SSH tunnel the connection goes through, when there is one; `host` and `port`
    /// stay the server's as the SSH server sees it (`host` is also the TLS name). The
    /// tunnel leads to the `host:port` it was opened for.
    pub tunnel: Option<Arc<SshTunnel>>,
    /// MongoDB-only settings (`None` for the other drivers).
    pub mongo: Option<MongoSettings>,
    /// Counts the bytes of a direct connection (no `tunnel`) into the workspace's traffic
    /// (#112; PostgreSQL, MySQL, MariaDB). Through a tunnel, the tunnel counts.
    pub traffic: Option<Arc<Traffic>>,
}

impl ConnectParams {
    /// How the app itself reaches the server (see `relay`): through the tunnel, or for
    /// a direct connection with a counter, over TCP. `None`: the driver dials.
    pub fn route(&self) -> Option<Route> {
        let (traffic, tunnel) = match (&self.tunnel, &self.traffic) {
            (Some(tunnel), _) => (tunnel.traffic().clone(), Some(tunnel.clone())),
            (None, Some(traffic)) => (traffic.clone(), None),
            (None, None) => return None,
        };
        Some(Route {
            host: self.host.clone(),
            port: self.port,
            traffic,
            tunnel,
        })
    }
}

impl std::fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let password = self.password.as_ref().map(|_| "<redacted>");
        f.debug_struct("ConnectParams")
            .field("kind", &self.kind)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &password)
            .field("database", &self.database)
            .field("sqlite_path", &self.sqlite_path)
            .field("ssl", &self.ssl)
            .field("tunnel", &self.tunnel.is_some())
            .field("mongo", &self.mongo)
            .field("counted", &self.traffic.is_some())
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObjectRef {
    pub schema: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum ObjectKind {
    Table,
    View,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DbObject {
    pub schema: Option<String>,
    pub name: String,
    pub kind: ObjectKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ColumnMeta {
    pub name: String,
    pub type_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResultSet {
    pub columns: Vec<ColumnMeta>,
    pub rows: Vec<Vec<CellValue>>,
    /// True when the statement produced more than `MAX_RESULT_ROWS` rows and only the
    /// first `MAX_RESULT_ROWS` were kept.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StatementOutcome {
    /// The statement's (first) result set; `None` for a statement that returned no rows.
    pub result: Option<ResultSet>,
    pub rows_affected: Option<u64>,
    pub elapsed_ms: u64,
    /// The result sets the same statement sent after `result`, in order: a MySQL / MariaDB
    /// `CALL` sends one per SELECT its procedure runs (#36), a SQL Server batch one per
    /// SELECT in it. Empty (and absent on the wire)
    /// for every statement that returns one set or none, so a caller that reads `result`
    /// alone (boards, exports, history, `query`) sees what it always saw. Rows are capped
    /// for the whole statement (`MAX_RESULT_ROWS`), sets at `MAX_RESULT_SETS`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub more: Vec<ResultSet>,
    /// Result sets read past `MAX_RESULT_SETS` and not kept (absent on the wire when 0).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub sets_dropped: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A statement that failed. `received`: the result sets it had sent before the error, for
/// an engine that sends several for one statement (a MySQL / MariaDB procedure that
/// raises an error after a SELECT), as the mysql client prints them before the error.
/// `None` when nothing complete came first, and always for a cancel or a lost link.
#[derive(Debug)]
pub struct ExecFailure {
    pub error: AppError,
    pub received: Option<StatementOutcome>,
}

impl From<AppError> for ExecFailure {
    fn from(error: AppError) -> Self {
        ExecFailure {
            error,
            received: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PageRequest {
    pub object: ObjectRef,
    pub limit: u32,
    pub offset: u64,
    pub sort: Option<(String, SortDir)>,
    /// Absent from older frontends: no filter.
    #[serde(default)]
    pub filters: Vec<Filter>,
    /// How `filters` are joined. Absent from older frontends: AND.
    #[serde(default)]
    pub combine: FilterCombine,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum RowCount {
    Exact(u64),
    Estimate(u64),
}

#[async_trait]
pub trait Canceller: Send + Sync {
    async fn cancel(&self) -> AppResult<()>;
}

/// One message of [`Session::stream_rows`].
#[derive(Debug, Clone, PartialEq)]
pub enum RowBatch {
    /// The statement's columns: the first message, sent once.
    Columns(Vec<ColumnMeta>),
    /// The next rows (1 to `STREAM_BATCH_ROWS`), every value whole.
    Rows(Vec<Vec<CellValue>>),
}

pub use stream_budget::{ByteBudget, Held, RowSender};

/// Rows per `RowBatch::Rows`, at most.
pub const STREAM_BATCH_ROWS: usize = 256;
/// Bytes per `RowBatch::Rows` (cells as held, `stream_budget::row_bytes`): a batch closes
/// at `STREAM_BATCH_ROWS` rows or once it holds this much, whichever comes first, so one
/// batch holds at most this plus one row. The same bound as an import's batches
/// (`bulk::MAX_BATCH_BYTES`).
pub const STREAM_BATCH_BYTES: usize = 4 * 1024 * 1024;
/// Batches a stream's channel holds.
pub const STREAM_QUEUE: usize = 4;
/// Bytes a file export keeps in flight, from the channel to the file's writer thread
/// ([`ByteBudget`]): eight full batches, room for the channel's `STREAM_QUEUE` and the
/// text of those being written; twice `value::MAX_EDIT_BYTES`, so any value the grid can
/// load for editing travels without the oversized rule (a larger row goes alone).
pub const STREAM_IN_FLIGHT_BYTES: usize = 8 * STREAM_BATCH_BYTES;

/// Groups the rows of a stream into `RowBatch::Rows` of at most `STREAM_BATCH_ROWS` rows
/// and about `STREAM_BATCH_BYTES` bytes, and counts them.
pub(crate) struct RowBuffer {
    rows: Vec<Vec<CellValue>>,
    count: u64,
    /// Bytes of `rows`.
    bytes: usize,
    /// Bytes at which a batch closes.
    max_bytes: usize,
}

impl Default for RowBuffer {
    fn default() -> Self {
        RowBuffer {
            rows: Vec::new(),
            count: 0,
            bytes: 0,
            max_bytes: STREAM_BATCH_BYTES,
        }
    }
}

impl RowBuffer {
    /// A buffer whose batches close at `max_bytes` (tests).
    #[cfg(test)]
    pub(crate) fn with_max_bytes(max_bytes: usize) -> Self {
        RowBuffer {
            max_bytes,
            ..RowBuffer::default()
        }
    }

    /// Adds a row; returns the batch to send once it is full (in rows or in bytes).
    pub(crate) fn push(&mut self, row: Vec<CellValue>) -> Option<RowBatch> {
        self.bytes += stream_budget::row_bytes(&row);
        self.rows.push(row);
        self.count += 1;
        (self.rows.len() == STREAM_BATCH_ROWS || self.bytes >= self.max_bytes).then(|| {
            self.bytes = 0;
            RowBatch::Rows(std::mem::take(&mut self.rows))
        })
    }

    /// The last, partial batch (`None` when nothing is left).
    pub(crate) fn rest(&mut self) -> Option<RowBatch> {
        self.bytes = 0;
        (!self.rows.is_empty()).then(|| RowBatch::Rows(std::mem::take(&mut self.rows)))
    }

    /// Rows pushed so far.
    pub(crate) fn count(&self) -> u64 {
        self.count
    }

    /// Sends the last batch: the row count, or `Cancelled` when the reader is gone.
    pub(crate) async fn finish(mut self, out: &RowSender) -> AppResult<u64> {
        if let Some(batch) = self.rest() {
            out.send(batch).await.map_err(|_| stream_cancelled())?;
        }
        Ok(self.count)
    }
}

/// A stream ended by a cancel or by its reader going away.
pub(crate) fn stream_cancelled() -> AppError {
    AppError::new(ErrorKind::Cancelled, "query cancelled")
}

/// A statement `stream_rows` refuses: not a plain read, or no result columns.
pub(crate) fn not_a_read() -> AppError {
    AppError::new(ErrorKind::Invalid, "only a read-only query can be exported")
}

/// `stream_rows` runs reads only, whatever the safe mode: refused before anything runs
/// unless the safe-mode classifier calls `sql` a plain read (a write, a lock, a side-effect
/// function, several statements: never streamed). Each driver also requires result columns.
/// SQL Server is the exception for "several statements": a T-SQL read may be several
/// `SELECT`s (`safety::classify`), so its `stream_rows` has to check that itself.
pub(crate) fn refuse_unless_read(d: Dialect, sql: &str) -> AppResult<()> {
    match crate::safety::classify(d, sql) {
        crate::safety::StatementClass::Read => Ok(()),
        _ => Err(not_a_read()),
    }
}

/// What every live session does, whatever its data model: list, count, cancel, close.
/// All methods take `&self`: each driver guards its connection with an internal mutex
/// so `canceller()` stays usable during a running call. A cancelled call returns
/// `ErrorKind::Cancelled`.
#[async_trait]
pub trait SessionBase: Send + Sync {
    fn server_version(&self) -> String;
    async fn list_schemas(&self) -> AppResult<Vec<String>>;
    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>>;
    /// Rows of a table or view without filters: an estimate above `exact_threshold`
    /// where the engine keeps one (filtered counts use `query::build_filtered_count`).
    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount>;
    fn canceller(&self) -> Arc<dyn Canceller>;
    async fn close(&self) -> AppResult<()>;
    /// True once the session knows its connection is gone (closed, dropped after a failed
    /// ROLLBACK, or a lost link already seen): every call would fail with
    /// `ConnectionLost`. Never blocks. A link that died unnoticed still reports false.
    fn is_lost(&self) -> bool {
        false
    }
    /// What the session's handshake negotiated (#612): TLS with or without a verified
    /// certificate, or clear text. `Unknown` for a driver that does not report it (the
    /// interface then keeps the configured mode's wording).
    fn tls_state(&self) -> tls::TlsState {
        tls::TlsState::Unknown
    }
    /// Tables, views and their columns (definition order) of `schema` in one query,
    /// for completion and the palette. `None` = the default schema of the engine.
    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog>;
    /// Databases the connection can switch to (PostgreSQL), or the schemas for
    /// MySQL / attached databases for SQLite.
    async fn list_databases(&self) -> AppResult<Vec<String>>;
}

/// A live SQL session: statements, grid pages and edits, table metadata.
#[async_trait]
pub trait Session: SessionBase {
    fn dialect(&self) -> Dialect;
    /// Runs a parameterized statement (see `query`) and returns its rows, decoded and
    /// capped (`MAX_RESULT_ROWS`) like `execute`.
    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet>;
    /// `query` with text and JSON values whole (no `TEXT_PREVIEW_CHARS` cut); bytes stay
    /// a preview. For loading one cell to edit it.
    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet>;
    /// `query` that `cancel` stops: the driver arms it only once the statement holds the
    /// connection alone (after a commit or page in progress there), so its cancel never
    /// interrupts anything else, and disarms it before releasing the connection. A cancel
    /// requested before is `Cancelled` without running anything. The default (no driver
    /// support) only honours a cancel requested before it starts.
    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        if cancel.is_requested() {
            return Err(cancel::cancelled());
        }
        self.query(stmt).await
    }
    /// Runs `stmts` in one transaction (see `dml`): each statement whose `expect_one` flag
    /// is set must touch exactly one row. At the first error or other row count everything
    /// is rolled back and the outcome says which statement failed and why (the database's
    /// error, or `dml::STALE_ROW`). A lost connection or a cancel (through `canceller()`)
    /// rolls back too and is returned as `Err`. Nothing else runs on the session meanwhile.
    async fn apply(&self, stmts: &[Statement], expect_one: &[bool]) -> AppResult<ApplyOutcome>;
    /// [`Self::apply`], given for each statement the one that finds its row
    /// (`dml::build_probe`; `None` for an INSERT, and past the end of `probes`): an
    /// UPDATE / DELETE that touched no row is probed in the same transaction, and a row
    /// still there was skipped by the database (a trigger or a rule: `dml::SKIPPED_ROW`),
    /// not deleted or re-keyed meanwhile (`dml::STALE_ROW`). Engines that never skip a
    /// matched row keep this default.
    async fn apply_probed(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
    ) -> AppResult<ApplyOutcome> {
        let _ = probes;
        self.apply(stmts, expect_one).await
    }
    /// What tells the server this session reached from another one the same saved
    /// connection may reach later (#790), read once when the session opened
    /// ([`dml::server_identity_of`] of what the engine says about itself; see each driver for
    /// what it reads and misses). `None` where nothing could be read or the engine has no
    /// table identities. Drivers fold it into every table identity they report
    /// ([`dml::bind_server`]), and `apply_guarded` refuses a guard read on another server.
    fn server_identity(&self) -> Option<&str> {
        None
    }
    /// The identity of `obj` now (`TableInfo::identity`, #791): `Ok(None)` on engines that
    /// have none, `NotFound` when there is no such table. Read by a table page just before
    /// its rows, and by a commit before its safe mode question.
    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        let _ = obj;
        Ok(None)
    }
    /// [`Self::apply_probed`] on the table `guard.object`, which must still be the table
    /// whose `TableInfo::identity` the caller holds (#791): first thing in the transaction,
    /// before any change, the table is locked against `DROP` / `ALTER` until the transaction
    /// ends where the engine allows it, and its identity is read again; when it differs or
    /// the table is gone, everything is rolled back and the result is `Invalid`
    /// ([`dml::not_the_table_read`]): nothing was written. A failure of that check is a failure
    /// before any change was sent (`dml::lost_before_sending`). The default, for engines
    /// whose `TableInfo` names no identity, refuses ([`dml::ROWS_NOT_EDITABLE`]).
    async fn apply_guarded(
        &self,
        stmts: &[Statement],
        expect_one: &[bool],
        probes: &[Option<Statement>],
        guard: &dml::TableGuard,
    ) -> AppResult<ApplyOutcome> {
        let _ = (stmts, expect_one, probes, guard);
        Err(AppError::new(ErrorKind::Invalid, dml::ROWS_NOT_EDITABLE))
    }
    /// Columns, keys, indexes and foreign keys of a table or view (`NotFound` if absent).
    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo>;
    /// The `CREATE` statement(s) of a table or view (`NotFound` if absent).
    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String>;
    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome>;
    /// `execute` for the SQL tab: a failure also carries the result sets the statement
    /// sent before its error (see [`ExecFailure`]). The default has none to report.
    async fn execute_with_received(&self, sql: &str) -> Result<StatementOutcome, ExecFailure> {
        self.execute(sql).await.map_err(ExecFailure::from)
    }
    /// Functions and procedures of `schema` (PostgreSQL: every non-system schema when
    /// `None`). SQLite has none.
    async fn list_routines(&self, schema: Option<&str>) -> AppResult<Vec<DbRoutine>>;
    /// Whether `\` escapes inside this session's string literals: MySQL / MariaDB unless
    /// their sql_mode has `NO_BACKSLASH_ESCAPES`. The SQL preview writes its literals to
    /// match (#44). PostgreSQL (its preview writes `E''`) and SQLite: false.
    async fn backslash_escapes(&self) -> bool {
        false
    }
    /// The tables of `schema` with their keys and foreign keys, for a diagram, in a fixed
    /// number of catalog reads (`graph`); `None` = the default schema of the engine.
    /// Cancellable through `canceller()`. `Invalid` where the driver has none.
    async fn schema_graph(&self, _schema: Option<&str>) -> AppResult<SchemaGraph> {
        Err(not_supported())
    }
    /// Tests only (never in a release build, see `graph::GraphLimits`): [`Self::schema_graph`]
    /// under `limits` instead of `GraphLimits::DEFAULT`, with the bytes of text it charged.
    #[cfg(any(test, feature = "test-hooks"))]
    async fn schema_graph_limited(
        &self,
        _schema: Option<&str>,
        _limits: graph::GraphLimits,
    ) -> (AppResult<SchemaGraph>, usize) {
        (Err(not_supported()), 0)
    }
    /// Runs one statement and sends its rows to `out` as they are read, for a file export:
    /// `RowBatch::Columns` once, then `RowBatch::Rows` of at most `STREAM_BATCH_ROWS` rows
    /// and about `STREAM_BATCH_BYTES` bytes (`RowBuffer`), each sent through `out`, which may
    /// also wait for the batch's bytes in the reader's budget. No row limit, every value whole (text, JSON and bytes: `CellValue::Bytes.hex_preview`
    /// holds all `len * 2` digits). Returns the number of rows. A cancel through
    /// `canceller()` ends it as `Cancelled`; so does a receiver that goes away (the read
    /// stops on the server, no lock or transaction left; the session stays usable, except
    /// on MySQL / MariaDB, whose connection is then closed unread and the session lost:
    /// the reader is an export, which closes its own connection right after anyway).
    /// Reads only: a statement the safe-mode classifier does not call a plain read
    /// (`safety::classify`), one that returns no columns, or more than one statement is
    /// `Invalid`, refused before anything runs. Nothing else runs on the session meanwhile.
    async fn stream_rows(&self, _stmt: &Statement, _out: RowSender) -> AppResult<u64> {
        Err(not_supported())
    }
    /// Whether the session is in a transaction, or may be, as the server says it (MySQL /
    /// MariaDB: the status flags of the OK packet of a statement that does nothing, `DO 0`:
    /// `SERVER_STATUS_IN_TRANS`, or autocommit off, where any statement opens one).
    /// `None`: the driver cannot tell. Nothing else runs on the session meanwhile.
    async fn transaction_open(&self) -> AppResult<Option<bool>> {
        Ok(None)
    }
    /// Writes every row of `rx` to `target` in one transaction, for a file import (see
    /// `bulk`): `prelude` (the caller's statements, one each, e.g. a `CREATE TABLE`) then
    /// multi-row `INSERT`s, every value a bound parameter, and one `COMMIT`. All or
    /// nothing. `Ok` without `failure`: committed. `Ok` with a `failure`: rolled back, with
    /// the line (or line range) the database refused. `Err`: rolled back too (`Cancelled`
    /// when `cancelled` says so or `canceller()` interrupts a statement, a lost
    /// connection, a refused target), except the error `bulk::outcome_unknown` recognises:
    /// the commit was interrupted and nobody knows whether the rows were written.
    /// `progress` gets the rows written so far after each statement. The next batch is
    /// taken from `rx` only once the server took the previous one. Nothing else runs on
    /// the session meanwhile, and no transaction or lock outlives the call (a transaction
    /// that cannot be rolled back closes the connection: the session is then lost).
    /// A write: the caller applies safe mode before calling (`safety::needs_confirmation`).
    async fn insert_batches(
        &self,
        _prelude: &[String],
        _target: &BulkTarget,
        _rx: BulkReceiver,
        _cancelled: &(dyn Fn() -> bool + Send + Sync),
        _progress: &(dyn Fn(u64) + Send + Sync),
    ) -> AppResult<BulkOutcome> {
        Err(not_supported())
    }
    /// The structure of a table as it is in the database now, with what the engine's
    /// generator needs beyond it (`ddl::DialectContext`): read on this connection for each
    /// structure preview and commit, never from a cache. A read only: it changes nothing,
    /// and `canceller()` interrupts it (`Cancelled`). `NotFound` when the table is gone.
    /// The context is of this session's dialect, and holds the session settings the plan is
    /// written for (MySQL / MariaDB: the sql_mode, never a fallback when it is unknown).
    /// `Invalid` ([`ddl::not_available`]) where the driver does not edit structure (the
    /// default).
    async fn ddl_context(&self, _obj: &ObjectRef) -> AppResult<ddl::DdlContext> {
        Err(ddl::not_available())
    }
    /// Runs `plan.statements`, written by `ddl::plan` from `ctx` (this session's own
    /// `ddl_context` of the same commit), exactly as written and in order. Those statements
    /// are what the user approved: the driver adds only what frames them and is not in the
    /// list (`BEGIN`, the lock wait bound of `ddl::ddl_lock_timeout_secs`, PostgreSQL's
    /// table lock taken first (the weakest that covers every statement,
    /// `ddl::postgres::lock_of`), its statement and idle-in-transaction bounds,
    /// `COMMIT` / `ROLLBACK`, SQLite's `foreign_keys` around a rebuild). Nothing else runs
    /// on the session
    /// meanwhile. The driver's obligations:
    ///
    /// - **All or nothing** where `plan.transactional`: one transaction, rolled back at the
    ///   first statement the server refuses.
    /// - **A refused statement is an outcome, not an error**: `Ok` with `applied: false`,
    ///   `failed_index`, the server's error and `committed` = the statements that stayed
    ///   applied. Never `Err(Query)` once a statement was sent: the interface would read it
    ///   as a commit that changed nothing.
    /// - **`Err` only for what stops the commit or leaves its outcome open**: `Cancelled`
    ///   (through `canceller()`) when everything was rolled back or nothing had started;
    ///   `ConnectionLost` or `Connection` when the statements may or may not have been
    ///   applied (the manager reports that as unknown, never as a failure); a refusal of the
    ///   checks below (`Invalid`), before any statement.
    /// - **A late cancel never hides a change**: once something has been committed (the
    ///   `COMMIT` went through, or a non-transactional statement completed), the result is
    ///   the applied outcome, never `Cancelled`.
    /// - **The session must still be the one the plan was written for.** `ctx` is there for
    ///   that: where the SQL text depends on session state, read that state again under the
    ///   lock that runs the statements and refuse (`Invalid`, nothing sent) when it differs
    ///   from `ctx` or is unknown. MySQL / MariaDB (`ddl::mysql::MyContext`): the sql_mode
    ///   (`NO_BACKSLASH_ESCAPES` decides how the literals of the `ALTER` were escaped: a
    ///   mismatch lets a literal end early inside the one statement, which no
    ///   single-statement guard can see), never a fallback for unknown modes, MariaDB's
    ///   `MSSQL` mode refused, and the `ALTER` passed through the driver's own statement
    ///   guard (`refusal()`: client character set, dollar quotes, more than one statement)
    ///   before it is sent.
    /// - **The table may have changed since `ddl_context`**: a driver that can lock the
    ///   table inside its transaction (PostgreSQL) reads the structure again there and
    ///   refuses (`Invalid` [`ddl::STRUCTURE_CHANGED`], rolled back, nothing applied) when it
    ///   is no longer `ctx`, which closes the window between the read and the statements.
    ///   An equal context gives an equal plan (`ddl::plan` is a pure function of the context
    ///   and the changes), so this is the check of the plan too.
    ///
    /// `Invalid` ([`ddl::not_available`]) where the driver does not edit structure (the
    /// default).
    ///
    /// [`Self::apply_ddl_cancellable`] with a cancel nobody requests (tests and callers that
    /// stop a commit through `canceller()` only): drivers implement that one, not this.
    async fn apply_ddl(
        &self,
        ctx: &ddl::DdlContext,
        plan: &ddl::DdlPlan,
    ) -> AppResult<ddl::StructureOutcome> {
        self.apply_ddl_cancellable(ctx, plan, &StatementCancel::default())
            .await
    }
    /// [`Self::apply_ddl`], stopped by `cancel` too: a cancel request reaches the statement
    /// running on the server (`canceller()`), but one that lands between two statements does
    /// nothing there (PostgreSQL ignores a cancel for an idle backend, SQLite an interrupt
    /// when no statement runs, a `KILL QUERY` meets nothing), so the next one, perhaps the
    /// long rewrite, would still run. The driver checks [`StatementCancel::is_requested`]
    /// before each statement of the plan (and each step of its frame before `COMMIT`) and,
    /// when it is, sends nothing more but its rollback: `Cancelled` where everything was
    /// rolled back, the not-applied outcome with `committed` where statements already took
    /// effect (MySQL / MariaDB). The caller requests it before it sends the cancel. A
    /// statement stopped by the commit's own time bound (PostgreSQL `statement_timeout`,
    /// [`ddl::ddl_statement_timeout_ms`]) while no cancel was requested or sent is a
    /// refusal (`Query`), not `Cancelled`.
    async fn apply_ddl_cancellable(
        &self,
        _ctx: &ddl::DdlContext,
        _plan: &ddl::DdlPlan,
        _cancel: &StatementCancel,
    ) -> AppResult<ddl::StructureOutcome> {
        Err(ddl::not_available())
    }
}

/// A live document session (collections of documents instead of SQL tables). Reads only:
/// the trait has no method that writes. Every read is cancellable (`canceller()`, or
/// `reads_canceller` for one collection) and bounded by its driver in time and in size.
/// `Invalid` where a driver has no such read.
#[async_trait]
pub trait DocumentSession: SessionBase {
    /// One page of the documents `q` selects in `obj`: `limit` documents from `offset`,
    /// inside the query's own skip and limit. `known_columns`: the columns the table view
    /// already shows, kept first (see [`DocumentPage::columns`]).
    async fn find_page(
        &self,
        _obj: &ObjectRef,
        _q: &DocumentQuery,
        _offset: u64,
        _limit: u32,
        _known_columns: &[String],
    ) -> AppResult<DocumentPage> {
        Err(not_supported())
    }
    /// How many documents `q` selects. Without a filter: the engine's estimate. With one:
    /// counted up to `exact_threshold + 1`, beyond it `Estimate(exact_threshold)`.
    async fn count(
        &self,
        _obj: &ObjectRef,
        _q: &DocumentQuery,
        _exact_threshold: u64,
    ) -> AppResult<RowCount> {
        Err(not_supported())
    }
    /// Top-level field names of a sample of `obj` (its first documents), `_id` first.
    async fn sample_fields(&self, _obj: &ObjectRef) -> AppResult<Vec<String>> {
        Err(not_supported())
    }
    /// The whole document of `obj` whose `_id` is `id_canonical` (canonical Extended
    /// JSON, as [`DocumentPage::ids`] gives it), written in `f`. `NotFound` when gone.
    async fn get_document(
        &self,
        _obj: &ObjectRef,
        _id_canonical: &str,
        _f: DocFormat,
    ) -> AppResult<String> {
        Err(not_supported())
    }
    /// The structure of the collection or view `obj`: its indexes with their size and
    /// usage, its validation rules, its options or view definition, its statistics. Reads
    /// only. A part the server refuses to the account, or does not have, is left out and
    /// listed in [`CollectionInfo::unavailable`]; `NotFound` when `obj` does not exist.
    /// One of the reads above: `reads_canceller(obj)` stops it.
    async fn collection_info(&self, _obj: &ObjectRef) -> AppResult<CollectionInfo> {
        Err(not_supported())
    }
    /// The statistics of the database `db`; `None` when the server refuses them to the
    /// account. Stopped by `reads_canceller` of `{schema: db, name: ""}` (no collection
    /// has an empty name).
    async fn database_stats(&self, _db: &str) -> AppResult<Option<DbStats>> {
        Err(not_supported())
    }
    /// How the server runs the page `find_page(obj, q, offset, limit)` reads: the same
    /// `find` (filter, sort, projection, collation, hint, skip and limit of that page),
    /// explained, never anything else. Its execution statistics run the query, within its
    /// `maxTimeMS`. One of the reads above: `reads_canceller(obj)` stops it.
    async fn explain(
        &self,
        _obj: &ObjectRef,
        _q: &DocumentQuery,
        _offset: u64,
        _limit: u32,
    ) -> AppResult<ExplainResult> {
        Err(not_supported())
    }
    /// Writes the documents `q` selects in `obj` (all of them, or one page of the table
    /// view) in `format`, read through one cursor and sent as chunks on `out` (a bounded
    /// channel: a slow reader slows the read down); `written` counts the documents written.
    /// `Ok` only once the whole text was sent. Dropping the future stops the read and closes
    /// the server's cursor; so does `out` closing (`Cancelled`). Not one of the reads of
    /// `reads_canceller`: a file export is a transfer job with its own cancel.
    async fn export(
        &self,
        _obj: &ObjectRef,
        _q: &DocumentQuery,
        _scope: ExportScope,
        _format: &DocExportFormat,
        _out: ChunkSender,
        _written: Arc<std::sync::atomic::AtomicU64>,
    ) -> AppResult<ExportSummary> {
        Err(not_supported())
    }
    /// Cancels the reads above in flight on `obj`, and nothing else where the driver can
    /// tell them apart (by default: everything in flight on the session).
    fn reads_canceller(&self, _obj: &ObjectRef) -> Arc<dyn Canceller> {
        self.canceller()
    }
}

/// A session of any family, as `connect` opens it.
#[derive(Clone)]
pub enum AnySession {
    Sql(Arc<dyn Session>),
    Documents(Arc<dyn DocumentSession>),
    KeyValue(Arc<dyn KeyValueSession>),
}

fn not_supported() -> AppError {
    AppError::new(ErrorKind::Invalid, "not supported by this connection")
}

impl AnySession {
    /// What every session does (list, count, cancel, close).
    pub fn base(&self) -> &dyn SessionBase {
        match self {
            AnySession::Sql(s) => s.as_ref(),
            AnySession::Documents(s) => s.as_ref(),
            AnySession::KeyValue(s) => s.as_ref(),
        }
    }

    /// The SQL session; `Invalid` for any other family.
    pub fn sql(&self) -> AppResult<&Arc<dyn Session>> {
        match self {
            AnySession::Sql(s) => Ok(s),
            _ => Err(not_supported()),
        }
    }

    /// The document session; `Invalid` for any other family.
    pub fn documents(&self) -> AppResult<&Arc<dyn DocumentSession>> {
        match self {
            AnySession::Documents(s) => Ok(s),
            _ => Err(not_supported()),
        }
    }

    /// The key-value session; `Invalid` for any other family.
    pub fn key_value(&self) -> AppResult<&Arc<dyn KeyValueSession>> {
        match self {
            AnySession::KeyValue(s) => Ok(s),
            _ => Err(not_supported()),
        }
    }
}

/// What the interface may offer on a connection, by driver kind. `Default`: nothing.
#[derive(Serialize, Clone, Copy, PartialEq, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    /// Keys and a command console instead of tables and SQL (Redis).
    pub key_value: bool,
    pub sql_editor: bool,
    pub grid_editing: bool,
    pub routines: bool,
    pub ddl: bool,
    pub foreign_keys: bool,
    pub documents: bool,
    /// The workspace can move its connection to another database (PostgreSQL).
    pub database_switch: bool,
    /// The bytes the workspace moves over the network are counted (`workspace_throughput`):
    /// PostgreSQL, MySQL, MariaDB and Redis, direct or through SSH.
    pub throughput: bool,
    /// Tables can be altered from the Structure and Index views, truncated and dropped
    /// (`driver::ddl`): `structure_editing_ready` of the driver.
    pub structure_editing: bool,
    /// Metrics boards (`boards.rs`): off on every engine until the feature ships. The
    /// backend does not read it; it refuses boards by dialect.
    pub boards: bool,
    /// ER diagrams of a schema (`Session::schema_graph`): the SQL drivers.
    pub diagrams: bool,
    /// Users and privileges can be read (`driver::accounts`). Off everywhere until the
    /// Users and Privileges dialog is complete (user management étape 1, last task).
    pub users: bool,
    /// The Process List (`processes::*`). Off everywhere until the dialog ships; the
    /// backend does not read it (it refuses by dialect).
    pub processes: bool,
    /// Back Up Database… (`backup/`). Off everywhere until Task 12 of the backup plan
    /// (`2026-12-08-tablemax-backup-restore-01.md`) turns it on for PostgreSQL, MySQL,
    /// MariaDB and SQLite; the backend does not read it (it refuses a document session).
    pub backup: bool,
}

/// Structure editing is offered once the task that ships it for a driver turns its arm on
/// (plan `2026-12-08-tablemax-structure-editing-01.md`: Task 8 PostgreSQL, Task 9 MySQL and
/// MariaDB, Task 10 SQLite); never on MongoDB. One arm per line, kept apart by the comment
/// lines, so those tasks merge without conflicts. Mirror: `STRUCTURE_EDITING` in
/// `src/stores/workspaces.ts`.
pub fn structure_editing_ready(kind: DriverKind) -> bool {
    match kind {
        // Task 8
        DriverKind::Postgres => false,
        // Task 9
        DriverKind::MySql => false,
        DriverKind::MariaDb => false,
        // Task 10
        DriverKind::Sqlite => false,
        // MongoDB (read-only documents) and any driver added later: off until its own task.
        _ => false,
    }
}

pub fn capabilities(kind: DriverKind) -> Capabilities {
    let sql = Capabilities {
        key_value: false,
        sql_editor: true,
        grid_editing: true,
        routines: true,
        ddl: true,
        foreign_keys: true,
        documents: false,
        database_switch: false,
        throughput: true,
        structure_editing: structure_editing_ready(kind),
        boards: false,
        diagrams: true,
        users: false,
        processes: false,
        backup: false,
    };
    match kind {
        DriverKind::Postgres => Capabilities {
            database_switch: true,
            ..sql
        },
        DriverKind::MySql | DriverKind::MariaDb => sql,
        // A file: no network.
        DriverKind::Sqlite => Capabilities {
            throughput: false,
            ..sql
        },
        // What PostgreSQL offers, named one by one: a capability another plan adds stays
        // off on SQL Server until that plan's own SQL Server task turns it on here.
        // Row editing: `sqlserver/apply.rs` (Task 13 of the SQL Server plan).
        DriverKind::SqlServer => Capabilities {
            sql_editor: true,
            grid_editing: true,
            routines: true,
            ddl: true,
            foreign_keys: true,
            database_switch: true,
            throughput: true,
            ..Capabilities::default()
        },
        // The SQL editor, DDL text and the byte counter: read only in the grid, no
        // routines, no foreign keys, no database switch. Named one by one over "nothing":
        // a capability another plan adds (diagrams, boards, users…) stays off on
        // ClickHouse until a ClickHouse task turns it on here.
        DriverKind::ClickHouse => Capabilities {
            sql_editor: true,
            ddl: true,
            throughput: true,
            ..Capabilities::default()
        },
        DriverKind::MongoDb => Capabilities {
            key_value: false,
            sql_editor: false,
            grid_editing: false,
            routines: false,
            ddl: false,
            foreign_keys: false,
            documents: true,
            database_switch: false,
            // Not counted: the driver opens its own connections (several hosts, SRV).
            throughput: false,
            structure_editing: false,
            boards: false,
            diagrams: false,
            users: false,
            processes: false,
            backup: false,
        },
        DriverKind::Redis => Capabilities {
            key_value: true,
            sql_editor: false,
            grid_editing: false,
            routines: false,
            ddl: false,
            foreign_keys: false,
            documents: false,
            database_switch: false,
            throughput: true,
            structure_editing: false,
            boards: false,
            diagrams: false,
            users: false,
            processes: false,
            backup: false,
        },
    }
}

/// [`connect_with`] under the experimental flags of the environment.
pub async fn connect(params: &ConnectParams) -> AppResult<AnySession> {
    connect_with(params, crate::flags::app_flags()).await
}

/// Opens a session of the driver `params` names. An experimental driver is refused
/// (`Invalid`) unless `flags` switches it on.
pub async fn connect_with(
    params: &ConnectParams,
    flags: crate::flags::AppFlags,
) -> AppResult<AnySession> {
    let session = match params.kind {
        // In every build since #76: no flag.
        DriverKind::MongoDb => return mongo::connect_mongo(params).await,
        DriverKind::Redis => {
            crate::flags::ensure_redis_enabled(flags.redis)?;
            return self::redis::connect_redis(params).await;
        }
        DriverKind::Sqlite => match &params.sqlite_path {
            Some(path) => sqlite::connect_sqlite(path).await,
            None => Err(AppError::new(ErrorKind::Invalid, "sqlite_path is required")),
        },
        DriverKind::Postgres => postgres::connect_postgres(params).await,
        DriverKind::MySql | DriverKind::MariaDb => mysql::connect_mysql(params).await,
        DriverKind::SqlServer => {
            crate::flags::ensure_sqlserver_enabled(flags.sqlserver)?;
            // Boxed: the TDS login future is large, and inline it would grow every future
            // that awaits a connect (the manager's tests overflowed their stack).
            Box::pin(sqlserver::connect_sqlserver(params)).await
        }
        DriverKind::ClickHouse => {
            crate::flags::ensure_clickhouse_enabled(flags.clickhouse)?;
            clickhouse::connect_clickhouse(params).await
        }
    }?;
    Ok(AnySession::Sql(session))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_params_debug_redacts_password() {
        let params = ConnectParams {
            kind: DriverKind::Postgres,
            host: "h".into(),
            port: 5432,
            user: "u".into(),
            password: Some("s3cret-value".into()),
            database: None,
            sqlite_path: None,
            ssl: SslConfig::default(),
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        let out = format!("{:?}", params);
        assert!(!out.contains("s3cret-value"));
        assert!(out.contains("<redacted>"));
    }

    #[test]
    fn driver_kind_wire_name() {
        let json = |kind: DriverKind| serde_json::to_value(kind).unwrap();
        assert_eq!(json(DriverKind::SqlServer), serde_json::json!("sqlServer"));
        let kind: DriverKind = serde_json::from_value(serde_json::json!("sqlServer")).unwrap();
        assert_eq!(kind, DriverKind::SqlServer);
        assert_eq!(kind.dialect(), Some(Dialect::SqlServer));
        assert_eq!(
            serde_json::to_value(Dialect::SqlServer).unwrap(),
            serde_json::json!("sqlServer")
        );
        // Not another spelling, and the names stored in `app.db` did not move.
        for other in ["sqlserver", "SqlServer", "mssql"] {
            assert!(serde_json::from_value::<DriverKind>(serde_json::json!(other)).is_err());
        }
        for (kind, name) in [
            (DriverKind::Postgres, "postgres"),
            (DriverKind::MySql, "mySql"),
            (DriverKind::MariaDb, "mariaDb"),
            (DriverKind::Sqlite, "sqlite"),
            (DriverKind::MongoDb, "mongoDb"),
            (DriverKind::Redis, "redis"),
        ] {
            assert_eq!(json(kind), serde_json::json!(name));
        }
    }

    /// SQL Server connects only with its experimental flag; with it, the driver dials
    /// (nothing listens on port 1: a Connection error, never a panic, never the password).
    #[tokio::test]
    async fn sqlserver_connect_needs_the_flag_then_dials() {
        let params = ConnectParams {
            kind: DriverKind::SqlServer,
            host: "127.0.0.1".into(),
            port: 1,
            user: "sa".into(),
            password: Some("s3cret-value".into()),
            database: None,
            sqlite_path: None,
            ssl: SslConfig::default(),
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        let off = crate::flags::AppFlags::default();
        let err = connect_with(&params, off)
            .await
            .err()
            .expect("the flag is off");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("SQL Server support is experimental"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("s3cret-value"));
        // The other flags do not open it.
        let others = crate::flags::AppFlags {
            redis: true,
            clickhouse: true,
            ..off
        };
        let err = connect_with(&params, others)
            .await
            .err()
            .expect("the sqlserver flag is off");
        assert!(
            err.message.contains("SQL Server support is experimental"),
            "{}",
            err.message
        );
        // Flag on: the driver dials.
        let on = crate::flags::AppFlags {
            sqlserver: true,
            ..off
        };
        let err = connect_with(&params, on)
            .await
            .err()
            .expect("nothing listens on port 1");
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert!(!err.message.contains("s3cret-value"));
    }

    #[test]
    fn driver_kind_clickhouse_wire() {
        let json = |kind: DriverKind| serde_json::to_value(kind).unwrap();
        assert_eq!(json(DriverKind::ClickHouse), serde_json::json!("clickHouse"));
        let kind: DriverKind = serde_json::from_value(serde_json::json!("clickHouse")).unwrap();
        assert_eq!(kind, DriverKind::ClickHouse);
        // Not another spelling, and the names stored in `app.db` did not move.
        for other in ["clickhouse", "ClickHouse", "click_house"] {
            assert!(serde_json::from_value::<DriverKind>(serde_json::json!(other)).is_err());
        }
        for (kind, name) in [
            (DriverKind::Postgres, "postgres"),
            (DriverKind::MySql, "mySql"),
            (DriverKind::MariaDb, "mariaDb"),
            (DriverKind::Sqlite, "sqlite"),
            (DriverKind::SqlServer, "sqlServer"),
            (DriverKind::MongoDb, "mongoDb"),
            (DriverKind::Redis, "redis"),
        ] {
            assert_eq!(json(kind), serde_json::json!(name));
        }
        // Its own SQL dialect: nothing reads a ClickHouse statement with another engine's
        // rules (safe mode classifies every one as a write until its lexer exists).
        assert_eq!(kind.dialect(), Some(Dialect::ClickHouse));
        assert_eq!(
            serde_json::to_value(Dialect::ClickHouse).unwrap(),
            serde_json::json!("clickHouse")
        );
    }

    fn clickhouse_params() -> ConnectParams {
        ConnectParams {
            kind: DriverKind::ClickHouse,
            host: "127.0.0.1".into(),
            port: 1,
            user: "default".into(),
            password: Some("s3cret-value".into()),
            database: None,
            sqlite_path: None,
            ssl: SslConfig::default(),
            tunnel: None,
            mongo: None,
            traffic: None,
        }
    }

    /// With the `clickhouse` flag off, `connect_with` refuses before the driver sees the
    /// parameters, whatever the other flags say. The flags are given, not read from the
    /// environment (CI runs with the flag on). `Invalid`, no panic, nothing dialed
    /// (nothing listens on port 1: trying would be a `Connection` error), no secret in
    /// the message.
    #[tokio::test]
    async fn connect_clickhouse_refused_when_flag_off() {
        let params = clickhouse_params();
        let off = crate::flags::AppFlags::default();
        let others = crate::flags::AppFlags {
            sqlserver: true,
            redis: true,
            ..off
        };
        for flags in [off, others] {
            let err = connect_with(&params, flags)
                .await
                .err()
                .expect("the clickhouse flag is off");
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert_eq!(
                err.message,
                "ClickHouse support is experimental and switched off; \
                 set TABLEMAX_EXPERIMENTAL=clickhouse to use it"
            );
            assert!(!err.message.contains("s3cret-value"));
        }
    }

    /// With the flag on, connecting reaches the driver, which dials: nothing listens on
    /// port 1, so a `Connection` error, no panic, no secret in the message.
    #[tokio::test]
    async fn connect_clickhouse_dials_with_the_flag() {
        crate::driver::tls::install_crypto_provider();
        let params = clickhouse_params();
        let on = crate::flags::AppFlags {
            clickhouse: true,
            ..Default::default()
        };
        let err = connect_with(&params, on)
            .await
            .err()
            .expect("nothing listens on port 1");
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert!(!err.message.contains("s3cret-value"));
    }

    /// Every driver kind, by an exhaustive match: a new `DriverKind` does not compile here
    /// until it is listed, then `capabilities_match_the_shared_fixture` asks for its row.
    fn all_kinds() -> Vec<DriverKind> {
        let all = [
            DriverKind::Postgres,
            DriverKind::MySql,
            DriverKind::MariaDb,
            DriverKind::Sqlite,
            DriverKind::SqlServer,
            DriverKind::ClickHouse,
            DriverKind::MongoDb,
            DriverKind::Redis,
        ];
        for kind in all {
            match kind {
                DriverKind::Postgres
                | DriverKind::MySql
                | DriverKind::MariaDb
                | DriverKind::Sqlite
                | DriverKind::SqlServer
                | DriverKind::ClickHouse
                | DriverKind::MongoDb
                | DriverKind::Redis => {}
            }
        }
        all.to_vec()
    }

    /// `src/lib/capabilities.json`: `capabilities(kind)` on the wire for every kind. The
    /// frontend test `src/stores/capabilities.fixture.test.ts` checks its mirror
    /// (`sqlCapabilities`, `documentCapabilities`, `keyValueCapabilities`) against the
    /// same file, so a capability added on one side only fails a test until the other
    /// follows. After a change on purpose, rewrite the file with
    /// `TABLEMAX_UPDATE_CAPABILITIES_FIXTURE=1 cargo test --lib capabilities_match_the_shared_fixture`.
    #[test]
    fn capabilities_match_the_shared_fixture() {
        let mut ours = serde_json::Map::new();
        for kind in all_kinds() {
            let name = serde_json::to_value(kind).unwrap();
            ours.insert(
                name.as_str().unwrap().to_string(),
                serde_json::to_value(capabilities(kind)).unwrap(),
            );
        }
        let ours = serde_json::Value::Object(ours);
        if std::env::var_os("TABLEMAX_UPDATE_CAPABILITIES_FIXTURE").is_some() {
            let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/lib/capabilities.json");
            std::fs::write(path, serde_json::to_string_pretty(&ours).unwrap() + "\n").unwrap();
        }
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../src/lib/capabilities.json")).unwrap();
        assert_eq!(
            ours, fixture,
            "driver::capabilities differs from src/lib/capabilities.json: regenerate it with \
             TABLEMAX_UPDATE_CAPABILITIES_FIXTURE=1 and make the frontend mirror in src/stores/workspaces.ts follow"
        );
        // Every wire key is a boolean, and `Default` offers nothing.
        for caps in ours.as_object().unwrap().values() {
            assert!(caps.as_object().unwrap().values().all(serde_json::Value::is_boolean));
        }
        let nothing = serde_json::to_value(Capabilities::default()).unwrap();
        assert!(nothing.as_object().unwrap().values().all(|v| *v == serde_json::Value::Bool(false)));
    }

    #[test]
    fn capabilities_per_kind() {
        // The flags that are on, named for the engines that are an allowlist over nothing:
        // a capability another plan adds stays off there without a line here. (The full
        // rows are in `src/lib/capabilities.json`, see the test above.)
        let on = |kind: DriverKind| -> Vec<String> {
            let wire = serde_json::to_value(capabilities(kind)).unwrap();
            let mut on: Vec<String> = wire
                .as_object()
                .unwrap()
                .iter()
                .filter(|(_, v)| **v == serde_json::Value::Bool(true))
                .map(|(k, _)| k.clone())
                .collect();
            on.sort_unstable();
            on
        };
        // SQL Server offers what PostgreSQL does and nothing else (rows editable: Task 13).
        assert_eq!(
            on(DriverKind::SqlServer),
            ["databaseSwitch", "ddl", "foreignKeys", "gridEditing", "routines", "sqlEditor", "throughput"]
        );
        // ClickHouse: the SQL editor, DDL text and the byte counter.
        assert_eq!(on(DriverKind::ClickHouse), ["ddl", "sqlEditor", "throughput"]);
        // MongoDB: documents only. Redis: keys and a console; its own stream is counted (#112).
        assert_eq!(on(DriverKind::MongoDb), ["documents"]);
        assert_eq!(on(DriverKind::Redis), ["keyValue", "throughput"]);
        // A file has no network traffic to count (#112); PostgreSQL alone switches database.
        assert!(!capabilities(DriverKind::Sqlite).throughput);
        assert!(capabilities(DriverKind::Postgres).database_switch);
        for kind in [DriverKind::MySql, DriverKind::MariaDb] {
            assert!(!capabilities(kind).database_switch, "{kind:?}");
        }
        for kind in all_kinds() {
            assert_eq!(
                capabilities(kind).structure_editing,
                structure_editing_ready(kind),
                "{kind:?}"
            );
        }
        // Backup: off for every engine until Task 12 of the backup plan turns it on for
        // PostgreSQL, MySQL, MariaDB and SQLite.
        for kind in all_kinds() {
            assert!(!capabilities(kind).backup, "{kind:?}");
        }
        assert!(!structure_editing_ready(DriverKind::SqlServer));
        assert!(!structure_editing_ready(DriverKind::ClickHouse));
        assert!(!structure_editing_ready(DriverKind::MongoDb));
        assert!(!structure_editing_ready(DriverKind::Redis));
        assert_eq!(DriverKind::Redis.dialect(), None);
        assert_eq!(
            serde_json::to_value(DriverKind::Redis).unwrap(),
            serde_json::json!("redis")
        );
        let wire = serde_json::to_value(capabilities(DriverKind::Redis)).unwrap();
        assert_eq!(wire["keyValue"], true);
        assert_eq!(wire["sqlEditor"], false);
    }

    /// Structure editing stays off until the task that ships a driver turns it on.
    /// Each of Tasks 8 to 10 removes only its own assertion line(s), never the comment
    /// lines, so their branches merge without conflicts.
    #[test]
    fn structure_editing_not_ready_yet() {
        // Task 8
        assert!(!structure_editing_ready(DriverKind::Postgres));
        // Task 9
        assert!(!structure_editing_ready(DriverKind::MySql));
        assert!(!structure_editing_ready(DriverKind::MariaDb));
        // Task 10
        assert!(!structure_editing_ready(DriverKind::Sqlite));
        // End of the per-driver lines.
    }

    /// A document session with no data: enough to exercise `AnySession` before the
    /// first document driver exists.
    struct StubDocuments;

    struct NoCancel;

    #[async_trait]
    impl Canceller for NoCancel {
        async fn cancel(&self) -> AppResult<()> {
            Ok(())
        }
    }

    #[async_trait]
    impl SessionBase for StubDocuments {
        fn server_version(&self) -> String {
            "stub 1".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
        async fn list_objects(&self, _schema: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _obj: &ObjectRef, _exact: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NoCancel)
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _schema: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    impl DocumentSession for StubDocuments {}

    /// A SQL session that keeps every default method (`stream_rows`).
    #[async_trait]
    impl Session for StubDocuments {
        fn dialect(&self) -> Dialect {
            Dialect::Sqlite
        }
        async fn query(&self, _stmt: &Statement) -> AppResult<ResultSet> {
            Err(not_supported())
        }
        async fn query_full(&self, _stmt: &Statement) -> AppResult<ResultSet> {
            Err(not_supported())
        }
        async fn apply(&self, _stmts: &[Statement], _one: &[bool]) -> AppResult<ApplyOutcome> {
            Err(not_supported())
        }
        async fn table_info(&self, _obj: &ObjectRef) -> AppResult<TableInfo> {
            Err(not_supported())
        }
        async fn table_ddl(&self, _obj: &ObjectRef) -> AppResult<String> {
            Err(not_supported())
        }
        async fn execute(&self, _sql: &str) -> AppResult<StatementOutcome> {
            Err(not_supported())
        }
        async fn list_routines(&self, _schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            Err(not_supported())
        }
    }

    /// A statement with one set or none looks on the wire as it always did, and an outcome
    /// without the fields (older frontends, saved snapshots) still reads (#36).
    #[test]
    fn extra_result_sets_are_additive_on_the_wire() {
        let set = ResultSet {
            columns: vec![ColumnMeta {
                name: "a".into(),
                type_name: "int".into(),
            }],
            rows: vec![vec![CellValue::Int(1)]],
            truncated: false,
        };
        let one = StatementOutcome {
            result: Some(set.clone()),
            elapsed_ms: 3,
            ..Default::default()
        };
        let json = serde_json::to_value(&one).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"result": {"columns": [{"name": "a", "typeName": "int"}],
                "rows": [[{"t": "int", "v": 1}]], "truncated": false},
                "rowsAffected": null, "elapsedMs": 3})
        );
        assert_eq!(serde_json::from_value::<StatementOutcome>(json).unwrap(), one);
        let several = StatementOutcome {
            more: vec![set],
            sets_dropped: 4,
            ..one
        };
        let json = serde_json::to_value(&several).unwrap();
        assert_eq!(json["more"][0]["rows"][0][0]["v"], 1);
        assert_eq!(json["setsDropped"], 4);
        assert_eq!(
            serde_json::from_value::<StatementOutcome>(json).unwrap(),
            several
        );
    }

    #[tokio::test]
    async fn stream_rows_is_not_supported_by_default() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(STREAM_QUEUE);
        let stmt = Statement {
            sql: "SELECT 1".into(),
            params: vec![],
        };
        let err = StubDocuments.stream_rows(&stmt, tx.into()).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("not supported by this connection"),
            "{}",
            err.message
        );
        assert!(rx.recv().await.is_none(), "nothing sent");
    }

    #[tokio::test]
    async fn insert_batches_is_not_supported_by_default() {
        let (tx, rx) = tokio::sync::mpsc::channel(bulk::BULK_QUEUE);
        let target = BulkTarget {
            object: ObjectRef {
                schema: None,
                name: "t".into(),
            },
            columns: vec![bulk::BulkColumn {
                name: "id".into(),
                base_type: "integer".into(),
                binary: false,
            }],
        };
        let err = StubDocuments
            .insert_batches(&[], &target, rx, &|| false, &|_| {})
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("not supported by this connection"),
            "{}",
            err.message
        );
        assert!(tx.is_closed(), "the rows are not read");
    }

    #[tokio::test]
    async fn row_buffer_sends_full_batches_then_the_rest() {
        let row = |i: i64| vec![CellValue::Int(i)];
        let mut buf = RowBuffer::default();
        let mut sent = Vec::new();
        for i in 0..(2 * STREAM_BATCH_ROWS as i64 + 3) {
            if let Some(batch) = buf.push(row(i)) {
                sent.push(batch);
            }
        }
        assert_eq!(sent.len(), 2, "two full batches");
        for (b, batch) in sent.iter().enumerate() {
            let RowBatch::Rows(rows) = batch else {
                panic!("rows expected");
            };
            assert_eq!(rows.len(), STREAM_BATCH_ROWS);
            assert_eq!(rows[0], row((b * STREAM_BATCH_ROWS) as i64));
        }
        assert_eq!(buf.count(), 2 * STREAM_BATCH_ROWS as u64 + 3);

        let (tx, mut rx) = tokio::sync::mpsc::channel(STREAM_QUEUE);
        assert_eq!(
            buf.finish(&tx.clone().into()).await.unwrap(),
            2 * STREAM_BATCH_ROWS as u64 + 3
        );
        let last = rx.recv().await.unwrap();
        assert_eq!(
            last,
            RowBatch::Rows((2 * STREAM_BATCH_ROWS as i64..).take(3).map(row).collect())
        );
        // Nothing left: no empty batch.
        assert_eq!(RowBuffer::default().finish(&tx.clone().into()).await.unwrap(), 0);
        drop(tx);
        assert!(rx.recv().await.is_none());

        // A reader that is gone ends the stream as Cancelled.
        let mut buf = RowBuffer::default();
        buf.push(row(1));
        let (tx, rx) = tokio::sync::mpsc::channel(STREAM_QUEUE);
        drop(rx);
        assert_eq!(
            buf.finish(&tx.into()).await.unwrap_err().kind,
            ErrorKind::Cancelled
        );
    }

    /// Wide rows close a batch on bytes, long before `STREAM_BATCH_ROWS`; a row larger
    /// than the limit is a batch alone.
    #[test]
    fn row_buffer_closes_batches_on_bytes() {
        let wide = |n: usize| vec![CellValue::Int(1), CellValue::Text("x".repeat(n))];
        let one = stream_budget::row_bytes(&wide(1000));
        let mut buf = RowBuffer::with_max_bytes(3 * one);
        assert!(buf.push(wide(1000)).is_none());
        assert!(buf.push(wide(1000)).is_none());
        let Some(RowBatch::Rows(rows)) = buf.push(wide(1000)) else {
            panic!("the third row fills the bytes");
        };
        assert_eq!(rows.len(), 3);
        let Some(RowBatch::Rows(rows)) = buf.push(wide(100_000)) else {
            panic!("an oversized row closes its batch at once");
        };
        assert_eq!(rows.len(), 1);
        assert!(buf.rest().is_none());
        assert_eq!(buf.count(), 4);
        // The production limit: a batch of 10 MB values holds one row.
        let mut buf = RowBuffer::default();
        assert!(buf.push(wide(10 << 20)).is_some());
    }

    /// A key-value session that implements nothing: the trait's default bodies.
    struct StubKeys;

    #[async_trait]
    impl SessionBase for StubKeys {
        fn server_version(&self) -> String {
            "keys 1".into()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            Ok(vec!["db0".into()])
        }
        async fn list_objects(&self, _schema: Option<&str>) -> AppResult<Vec<DbObject>> {
            Ok(vec![])
        }
        async fn count_rows(&self, _obj: &ObjectRef, _exact: u64) -> AppResult<RowCount> {
            Ok(RowCount::Exact(0))
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(NoCancel)
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _schema: Option<&str>) -> AppResult<Catalog> {
            Ok(Catalog {
                schema: None,
                tables: vec![],
            })
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            Ok(vec![])
        }
    }

    impl KeyValueSession for StubKeys {}

    #[tokio::test]
    async fn any_session_family_errors() {
        let docs = AnySession::Documents(Arc::new(StubDocuments));
        let err = docs.sql().err().expect("documents are not SQL");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("not supported by this connection"),
            "{}",
            err.message
        );
        assert!(docs.documents().is_ok());
        assert_eq!(docs.base().server_version(), "stub 1");
        assert!(!docs.base().is_lost());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        std::fs::File::create(&path).unwrap();
        let sql = sqlite::connect_sqlite(&path).await.unwrap();
        let sql = AnySession::Sql(sql);
        let err = sql.documents().err().expect("SQL has no documents");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("not supported by this connection"),
            "{}",
            err.message
        );
        assert_eq!(sql.sql().unwrap().dialect(), Dialect::Sqlite);
        let schemas = sql.base().list_schemas().await.unwrap();
        assert!(schemas.contains(&"main".to_string()), "{schemas:?}");
        let err = sql.key_value().err().expect("SQL has no keys");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(docs.key_value().is_err());
        sql.base().close().await.unwrap();

        let keys = AnySession::KeyValue(Arc::new(StubKeys));
        for err in [
            keys.sql().err().expect("keys are not SQL"),
            keys.documents().err().expect("keys are not documents"),
        ] {
            assert_eq!(err.kind, ErrorKind::Invalid);
            assert!(
                err.message.contains("not supported by this connection"),
                "{}",
                err.message
            );
        }
        assert_eq!(keys.base().server_version(), "keys 1");
        assert_eq!(keys.base().list_schemas().await.unwrap(), ["db0"]);
        // Until the driver implements them, the methods refuse (Invalid), never panic.
        let kv = keys.key_value().unwrap();
        let err = kv.keyspace().await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(err.message.contains("not available yet"), "{}", err.message);
        assert_eq!(
            kv.delete_key(0, b"k").await.unwrap_err().kind,
            ErrorKind::Invalid
        );
        assert_eq!(kv.current_db(), 0);
    }

    #[tokio::test]
    async fn redis_connect_needs_the_flag() {
        let params = ConnectParams {
            kind: DriverKind::Redis,
            host: "127.0.0.1".into(),
            port: 1,
            user: "".into(),
            password: None,
            database: None,
            sqlite_path: None,
            ssl: SslConfig {
                mode: tls::SslMode::Disable,
                ..Default::default()
            },
            tunnel: None,
            mongo: None,
            traffic: None,
        };
        // Flag off: refused before anything is dialed.
        let off = crate::flags::AppFlags::default();
        let err = connect_with(&params, off)
            .await
            .err()
            .expect("the flag is off");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(
            err.message.contains("Redis support is experimental"),
            "{}",
            err.message
        );
        // Flag on: the driver dials (nothing listens on port 1).
        let on = crate::flags::AppFlags { redis: true, ..off };
        let err = connect_with(&params, on)
            .await
            .err()
            .expect("nothing listens there");
        assert_eq!(err.kind, ErrorKind::Connection, "{}", err.message);
        assert!(err.message.contains("127.0.0.1:1"), "{}", err.message);
    }
}
