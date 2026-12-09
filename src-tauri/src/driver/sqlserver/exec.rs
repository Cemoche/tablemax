//! Running SQL: the SQL tab's batches (`execute`) and the grid's parameterized statements
//! (`query`). Not built yet: plan Task 10 builds this file (values in `value.rs`, cancel
//! by attention in `conn.rs`). Until then every function answers `Invalid` with its fixed
//! text, and nothing is sent to the server.

use super::SqlServerSession;
use crate::driver::cancel::{self, StatementCancel};
use crate::driver::query::Statement;
use crate::driver::{ExecFailure, ResultSet, StatementOutcome};
use crate::error::{AppError, AppResult, ErrorKind};

pub(crate) const EXECUTE_NOT_BUILT: &str = "SQL Server: running SQL is not built yet";
pub(crate) const QUERY_NOT_BUILT: &str = "SQL Server: grid statements are not built yet";

/// Runs a batch of the SQL tab (Task 10).
pub(crate) async fn execute(_s: &SqlServerSession, _sql: &str) -> AppResult<StatementOutcome> {
    Err(AppError::new(ErrorKind::Invalid, EXECUTE_NOT_BUILT))
}

/// [`execute`] with the result sets sent before an error (Task 10).
pub(crate) async fn execute_with_received(
    s: &SqlServerSession,
    sql: &str,
) -> Result<StatementOutcome, ExecFailure> {
    execute(s, sql).await.map_err(ExecFailure::from)
}

/// Runs a grid statement; `full`: text values whole (Task 10).
pub(crate) async fn query(
    _s: &SqlServerSession,
    _stmt: &Statement,
    _full: bool,
) -> AppResult<ResultSet> {
    Err(AppError::new(ErrorKind::Invalid, QUERY_NOT_BUILT))
}

/// [`query`] that `cancel` stops (Task 10). For now: a cancel requested before is
/// `Cancelled`, as the trait's default.
pub(crate) async fn query_cancellable(
    s: &SqlServerSession,
    stmt: &Statement,
    cancel: &StatementCancel,
) -> AppResult<ResultSet> {
    if cancel.is_requested() {
        return Err(cancel::cancelled());
    }
    query(s, stmt, false).await
}
