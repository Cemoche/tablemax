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
use crate::error::AppResult;

/// Opens a ClickHouse session (`session::ClickHouseSession::connect`).
pub async fn connect_clickhouse(p: &ConnectParams) -> AppResult<Arc<dyn Session>> {
    Ok(Arc::new(session::ClickHouseSession::connect(p).await?))
}
