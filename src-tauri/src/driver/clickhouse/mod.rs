//! ClickHouse driver (experimental, `TABLEMAX_EXPERIMENTAL=clickhouse`): the server's HTTP
//! interface, read only in the grid, writes through the SQL editor. Plan
//! `docs/superpowers/plans/2026-12-08-tablemax-clickhouse-01.md`; each module below is
//! filled by its own task of that plan.

pub mod http;
pub mod meta;
pub mod session;
pub mod tsv;
pub mod types;

use std::sync::Arc;

use crate::driver::{ConnectParams, Session};
use crate::error::{AppError, AppResult, ErrorKind};

/// Opens a ClickHouse session. Until the session exists (Task 7 of the plan) it refuses
/// with an explanation and dials nothing.
pub async fn connect_clickhouse(_p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Err(AppError::new(
        ErrorKind::Invalid,
        "the ClickHouse driver is not complete yet",
    ))
}
