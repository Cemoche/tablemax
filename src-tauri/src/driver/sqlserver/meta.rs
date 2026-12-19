//! Table metadata, the completion catalog, routines and row counts. Not built yet: plan
//! Task 11 builds this file. Until then every function answers `Invalid` with its fixed
//! text, and nothing is sent to the server.

use super::SqlServerSession;
use crate::driver::catalog::{Catalog, DbRoutine};
use crate::driver::meta::TableInfo;
use crate::driver::{ObjectRef, RowCount};
use crate::error::{AppError, AppResult, ErrorKind};

pub(crate) const TABLE_INFO_NOT_BUILT: &str = "SQL Server: table structure is not built yet";
pub(crate) const CATALOG_NOT_BUILT: &str =
    "SQL Server: the completion catalog is not built yet";
pub(crate) const ROUTINES_NOT_BUILT: &str =
    "SQL Server: procedures and functions are not built yet";
pub(crate) const COUNT_NOT_BUILT: &str = "SQL Server: row counts are not built yet";

fn not_built(text: &str) -> AppError {
    AppError::new(ErrorKind::Invalid, text)
}

/// Columns, keys, indexes and foreign keys of a table or view (Task 11).
pub(crate) async fn table_info(_s: &SqlServerSession, _obj: &ObjectRef) -> AppResult<TableInfo> {
    Err(not_built(TABLE_INFO_NOT_BUILT))
}

/// Tables, views and columns of `schema` in one read (Task 11).
pub(crate) async fn catalog(_s: &SqlServerSession, _schema: Option<&str>) -> AppResult<Catalog> {
    Err(not_built(CATALOG_NOT_BUILT))
}

/// Procedures and functions of `schema` (Task 11).
pub(crate) async fn list_routines(
    _s: &SqlServerSession,
    _schema: Option<&str>,
) -> AppResult<Vec<DbRoutine>> {
    Err(not_built(ROUTINES_NOT_BUILT))
}

/// Rows of a table or view, estimated above `exact_threshold` (Task 11).
pub(crate) async fn count_rows(
    _s: &SqlServerSession,
    _obj: &ObjectRef,
    _exact_threshold: u64,
) -> AppResult<RowCount> {
    Err(not_built(COUNT_NOT_BUILT))
}
