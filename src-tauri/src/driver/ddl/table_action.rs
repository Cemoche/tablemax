//! Truncate and drop a whole table (spec §4, "Vider et supprimer"), per engine. The
//! statements arrive with Task 11 of the plan.

use super::{DdlContext, DdlPlan, TableAction, not_available};
use crate::error::AppResult;

/// The statements of `action` on the table of `ctx`; not available until Task 11.
pub fn plan_table_action(_ctx: &DdlContext, _action: &TableAction) -> AppResult<DdlPlan> {
    Err(not_available())
}
