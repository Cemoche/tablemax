//! The grid's row changes in one transaction (plan Global Constraints, "Écriture"). Not
//! built yet: plan Task 13 builds this file. Until then [`apply`] answers `Invalid` with
//! its fixed text, and nothing is sent to the server.

use super::SqlServerSession;
use crate::driver::dml::ApplyOutcome;
use crate::driver::query::Statement;
use crate::error::{AppError, AppResult, ErrorKind};

pub(crate) const APPLY_NOT_BUILT: &str = "SQL Server: saving row changes is not built yet";

/// Runs `stmts` in one transaction (Task 13).
pub(crate) async fn apply(
    _s: &SqlServerSession,
    _stmts: &[Statement],
    _expect_one: &[bool],
) -> AppResult<ApplyOutcome> {
    Err(AppError::new(ErrorKind::Invalid, APPLY_NOT_BUILT))
}
