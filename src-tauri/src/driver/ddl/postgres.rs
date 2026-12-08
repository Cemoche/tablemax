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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ObjectKind, ObjectRef};
    use crate::error::ErrorKind;

    /// Task 3 replaces this test with the generator's.
    #[test]
    fn not_available_yet() {
        let info = TableInfo {
            object: ObjectRef {
                schema: Some("public".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![],
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
        };
        let ops = [AlterOp::DropColumn { name: "a".into() }];
        let err = plan(&info, &PgContext::default(), &ops).expect_err("no generator yet");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, not_available().message);
    }
}
