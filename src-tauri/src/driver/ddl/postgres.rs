//! PostgreSQL ALTER generation (spec §4): one transaction, statements in a fixed order
//! whatever the order of the changes. The generator arrives with Task 3 of the plan.

use super::{AlterOp, DdlPlan, not_available};
use crate::driver::meta::TableInfo;
use crate::error::AppResult;

/// What the PostgreSQL generator needs beyond `TableInfo`, read by `Session::ddl_context`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgContext {
    /// Indexes owned by a primary key, unique or exclusion constraint of the table
    /// (`pg_constraint.conindid` with `contype` `p`, `u` or `x`): `DROP INDEX` refuses them,
    /// so dropping one is `ALTER TABLE … DROP CONSTRAINT`.
    pub constraint_indexes: Vec<String>,
}

/// The statements that apply `ops` to `info`; not available until Task 3.
pub fn plan(_info: &TableInfo, _ctx: &PgContext, _ops: &[AlterOp]) -> AppResult<DdlPlan> {
    Err(not_available())
}
