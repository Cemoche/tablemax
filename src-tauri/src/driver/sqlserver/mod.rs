//! SQL Server driver on `tiberius-ng` (imported as `tiberius`; experimental:
//! `TABLEMAX_EXPERIMENTAL=sqlserver`). Plan `2026-12-08-tablemax-sqlserver-01.md`.
//!
//! - `connect.rs`: the session's stream from the connection's route (no listener, #151),
//!   TLS modes, the CA file read and counted before dialing, the 15 s bound, the version
//!   gate and the session options.
//! - `guard.rs`: the stream under tiberius, bounding what a server not trusted yet may
//!   send (not TDS, no encryption, too much data before the login is done).
//! - `conn.rs`: the one connection of a session and every call on it (`with_client`,
//!   `rows`), lost on a broken link or an abandoned call; the canceller (Task 10).
//! - `errors.rs`: tiberius errors as `AppError`s, never with the password.
//! - `browse.rs`: databases, schemas, tables and views, each read bounded in time.
//! - Built by later tasks, `Invalid` "… not built yet" until then: `exec.rs` and
//!   `value.rs` (Task 10), `ddl.rs` (Task 12), `apply.rs` (Task 13).
//! - `meta.rs`: table metadata and identity (#791), the completion catalog, routines and
//!   row counts, from the `sys.` catalog views (Task 11).
//!
//! [`SqlServerSession`] implements `SessionBase` and `Session` by delegating each method to
//! its file, so the tasks that build them do not touch this one.

mod apply;
pub mod browse;
pub mod conn;
pub mod connect;
mod ddl;
pub mod errors;
mod exec;
#[cfg(test)]
mod fake;
mod guard;
mod meta;
mod value;

use std::sync::Arc;

use async_trait::async_trait;

use super::cancel::StatementCancel;
use super::catalog::{Catalog, DbRoutine};
use super::dml::ApplyOutcome;
use super::meta::TableInfo;
use super::query::Statement;
use super::{
    Canceller, ConnectParams, DbObject, Dialect, ExecFailure, ObjectRef, ResultSet, RowCount,
    Session, SessionBase, StatementOutcome,
};
use crate::error::AppResult;
pub use connect::{ServerInfo, connect};

/// A live SQL Server session: one TDS connection (`conn.rs`) and what the server is.
pub struct SqlServerSession {
    conn: conn::Conn,
    server: ServerInfo,
    /// What the login negotiated (#612), see [`connect::negotiated_tls`].
    tls: super::tls::TlsState,
    /// `Session::server_identity` (#790), read at connect ([`connect::server_identity`]).
    server_identity: Option<String>,
}

/// No secret is kept after the login; the connection's state only.
impl std::fmt::Debug for SqlServerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlServerSession")
            .field("server", &self.server)
            .field("lost", &self.conn_is_lost())
            .finish_non_exhaustive()
    }
}

impl SqlServerSession {
    pub(crate) fn new(
        client: conn::TdsClient,
        server: ServerInfo,
        tls: super::tls::TlsState,
    ) -> SqlServerSession {
        SqlServerSession {
            conn: conn::Conn::new(client),
            server,
            tls,
            server_identity: None,
        }
    }

    /// The session with the server identity read at connect.
    pub(crate) fn with_server_identity(mut self, identity: Option<String>) -> SqlServerSession {
        self.server_identity = identity;
        self
    }

    /// What the session is connected to (version, edition).
    pub fn server(&self) -> &ServerInfo {
        &self.server
    }
}

/// Opens a SQL Server session (see `connect.rs`).
pub async fn connect_sqlserver(params: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Ok(connect::connect(params).await?)
}

#[async_trait]
impl SessionBase for SqlServerSession {
    fn server_version(&self) -> String {
        self.server.label()
    }

    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        browse::list_schemas(self).await
    }

    async fn list_objects(&self, schema: Option<&str>) -> AppResult<Vec<DbObject>> {
        browse::list_objects(self, schema).await
    }

    async fn count_rows(&self, obj: &ObjectRef, exact_threshold: u64) -> AppResult<RowCount> {
        meta::count_rows(self, obj, exact_threshold).await
    }

    fn canceller(&self) -> Arc<dyn Canceller> {
        conn::canceller(self)
    }

    async fn close(&self) -> AppResult<()> {
        self.close_conn().await
    }

    fn is_lost(&self) -> bool {
        self.conn_is_lost()
    }

    fn tls_state(&self) -> super::tls::TlsState {
        self.tls
    }

    async fn catalog(&self, schema: Option<&str>) -> AppResult<Catalog> {
        meta::catalog(self, schema).await
    }

    async fn list_databases(&self) -> AppResult<Vec<String>> {
        browse::list_databases(self).await
    }
}

#[async_trait]
impl Session for SqlServerSession {
    fn dialect(&self) -> Dialect {
        Dialect::SqlServer
    }

    async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
        exec::query(self, stmt, false).await
    }

    async fn query_full(&self, stmt: &Statement) -> AppResult<ResultSet> {
        exec::query(self, stmt, true).await
    }

    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        exec::query_cancellable(self, stmt, cancel).await
    }

    async fn apply(&self, stmts: &[Statement], expect_one: &[bool]) -> AppResult<ApplyOutcome> {
        apply::apply(self, stmts, expect_one).await
    }

    async fn table_info(&self, obj: &ObjectRef) -> AppResult<TableInfo> {
        meta::table_info(self, obj).await
    }

    fn server_identity(&self) -> Option<&str> {
        self.server_identity.as_deref()
    }

    async fn table_identity(&self, obj: &ObjectRef) -> AppResult<Option<String>> {
        meta::table_identity(self, obj).await
    }

    async fn table_ddl(&self, obj: &ObjectRef) -> AppResult<String> {
        ddl::table_ddl(self, obj).await
    }

    async fn execute(&self, sql: &str) -> AppResult<StatementOutcome> {
        exec::execute(self, sql).await
    }

    async fn execute_with_received(&self, sql: &str) -> Result<StatementOutcome, ExecFailure> {
        exec::execute_with_received(self, sql).await
    }

    async fn list_routines(&self, schema: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        meta::list_routines(self, schema).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::query::SqlParam;
    use crate::error::ErrorKind;

    /// Every method a later task builds answers `Invalid` with its own text, without
    /// sending anything: the fake server would have to answer otherwise, and the session
    /// is still usable after them.
    #[tokio::test]
    async fn methods_not_built_yet_are_explained() {
        let (session, server) = fake::session().await;
        let script = fake::Script::run(server, vec![fake::done_answer()]);
        let obj = ObjectRef {
            schema: Some("dbo".into()),
            name: "t".into(),
        };
        let stmt = Statement {
            sql: "SELECT 1".into(),
            params: vec![SqlParam::Text("x".into())],
        };
        let s: &dyn Session = &session;
        let not_built = |r: AppResult<()>, text: &str| {
            let e = r.unwrap_err();
            assert_eq!(e.kind, ErrorKind::Invalid);
            assert_eq!(e.message, text);
            assert!(e.message.ends_with("not built yet"));
        };
        not_built(s.execute("SELECT 1").await.map(drop), exec::EXECUTE_NOT_BUILT);
        let failed = s.execute_with_received("SELECT 1").await.unwrap_err();
        assert!(failed.received.is_none());
        not_built(Err(failed.error), exec::EXECUTE_NOT_BUILT);
        not_built(s.query(&stmt).await.map(drop), exec::QUERY_NOT_BUILT);
        not_built(s.query_full(&stmt).await.map(drop), exec::QUERY_NOT_BUILT);
        let cancel = StatementCancel::default();
        not_built(
            s.query_cancellable(&stmt, &cancel).await.map(drop),
            exec::QUERY_NOT_BUILT,
        );
        cancel.request();
        assert_eq!(
            s.query_cancellable(&stmt, &cancel).await.unwrap_err().kind,
            ErrorKind::Cancelled
        );
        not_built(s.apply(std::slice::from_ref(&stmt), &[true]).await.map(drop), apply::APPLY_NOT_BUILT);
        not_built(s.table_ddl(&obj).await.map(drop), ddl::DDL_NOT_BUILT);
        // Not offered for SQL Server: the trait's own refusals.
        assert_eq!(s.schema_graph(None).await.unwrap_err().kind, ErrorKind::Invalid);
        assert_eq!(s.ddl_context(&obj).await.unwrap_err().kind, ErrorKind::Invalid);
        assert!(!s.backslash_escapes().await);
        // Nothing was sent: the one canned answer is for this call.
        assert!(session.rows("SELECT 1", &[]).await.unwrap().rows.is_empty());
        assert_eq!(script.finish().await.len(), 1);
        assert!(!s.is_lost());
    }

    #[tokio::test]
    async fn session_identity_and_debug() {
        let (session, _server) = fake::session().await;
        assert_eq!(session.dialect(), Dialect::SqlServer);
        assert_eq!(session.server_version(), "16.0.1000.6");
        assert_eq!(session.server().major, 16);
        let debug = format!("{session:?}");
        assert!(!debug.contains(fake::PASSWORD), "{debug}");
        assert!(debug.contains("lost: false"), "{debug}");
        session.canceller().cancel().await.unwrap();
        session.close().await.unwrap();
        assert!(session.is_lost());
    }
}
