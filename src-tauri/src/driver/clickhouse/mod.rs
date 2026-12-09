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

/// The refusal of every ClickHouse connection while the driver has no session (until
/// Task 7 of the plan). The session manager gives it before it reads the keyring or opens
/// an SSH tunnel, so nothing is contacted for a connection that cannot open.
pub fn not_complete() -> AppError {
    AppError::new(
        ErrorKind::Invalid,
        "the ClickHouse driver is not complete yet",
    )
}

/// Opens a ClickHouse session. Not complete yet: always [`not_complete`]; nothing is
/// dialed and the parameters (the password among them) are not read.
pub async fn connect_clickhouse(_p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Err(not_complete())
}
