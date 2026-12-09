//! `CREATE TABLE` rebuilt from the catalog, and stored view definitions. Not built yet:
//! plan Task 12 builds this file. Until then [`table_ddl`] answers `Invalid` with its
//! fixed text, and nothing is sent to the server.

use super::SqlServerSession;
use crate::driver::ObjectRef;
use crate::error::{AppError, AppResult, ErrorKind};

pub(crate) const DDL_NOT_BUILT: &str = "SQL Server: table and view DDL is not built yet";

/// The `CREATE` statement(s) of a table or view (Task 12).
pub(crate) async fn table_ddl(_s: &SqlServerSession, _obj: &ObjectRef) -> AppResult<String> {
    Err(AppError::new(ErrorKind::Invalid, DDL_NOT_BUILT))
}
