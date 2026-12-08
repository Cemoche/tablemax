//! SQL Server driver (experimental: `TABLEMAX_EXPERIMENTAL=sqlserver`).
//!
//! Provisional entry point. The driver kind, its capabilities, its flag and its
//! configuration checks exist; the driver itself does not yet. Until Task 8 of
//! `docs/superpowers/plans/2026-12-08-tablemax-sqlserver-01.md` replaces
//! [`connect_sqlserver`], it refuses without dialing anything.

use std::sync::Arc;

use super::{ConnectParams, Session};
use crate::error::{AppError, AppResult, ErrorKind};

/// Opens a SQL Server session. Not built yet: always `Invalid`; nothing is dialed and the
/// parameters (the password among them) are not read.
pub async fn connect_sqlserver(_params: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Err(AppError::new(
        ErrorKind::Invalid,
        "the SQL Server driver is not built yet",
    ))
}
