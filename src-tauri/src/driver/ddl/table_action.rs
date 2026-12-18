//! Truncate and drop a whole table (spec §4, "Vider et supprimer"), per engine. The
//! statements arrive with Task 11 of the plan.

use super::{DdlContext, DdlPlan, TableAction, not_available};
use crate::error::AppResult;

/// The statements of `action` on the table of `ctx`; not available until Task 11.
pub fn plan_table_action(_ctx: &DdlContext, _action: &TableAction) -> AppResult<DdlPlan> {
    Err(not_available())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ddl::DialectContext;
    use crate::driver::ddl::mysql::MyContext;
    use crate::driver::ddl::postgres::PgContext;
    use crate::driver::ddl::sqlite::SqliteContext;
    use crate::driver::meta::TableInfo;
    use crate::driver::{ObjectKind, ObjectRef};
    use crate::error::ErrorKind;

    /// Task 11 replaces this test with the statements per engine.
    #[test]
    fn not_available_yet() {
        let dialects = [
            DialectContext::Postgres(PgContext::default()),
            DialectContext::MySql(MyContext::default()),
            DialectContext::Sqlite(SqliteContext::default()),
        ];
        for dialect in dialects {
            let info = TableInfo {
                object: ObjectRef {
                    schema: Some("s".into()),
                    name: "t".into(),
                },
                kind: ObjectKind::Table,
                columns: vec![],
                primary_key: vec![],
                indexes: vec![],
                foreign_keys: vec![],
                row_key: None,
                has_rowid: false,
                identity: None,
                order_key: Vec::new(),
            };
            let ctx = DdlContext { info, dialect };
            for action in [
                TableAction::Truncate {
                    cascade: false,
                    restart_identity: false,
                },
                TableAction::Drop { cascade: false },
            ] {
                let err = plan_table_action(&ctx, &action).expect_err("no table actions yet");
                assert_eq!(err.kind, ErrorKind::Invalid, "{action:?}");
                assert_eq!(err.message, not_available().message);
            }
        }
    }
}
