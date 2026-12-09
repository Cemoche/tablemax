//! SQLite ALTER generation (spec §4): a direct `ALTER TABLE` when SQLite has one for every
//! change, else a table rebuild in one transaction (new table, copy of the rows, swap,
//! dependents recreated). The generator arrives with Task 6 of the plan.

use super::{AlterOp, DdlPlan, not_available};
use crate::driver::meta::TableInfo;
use crate::error::AppResult;

/// What the SQLite generator needs beyond `TableInfo`, read by `Session::ddl_context` from
/// `"<schema>".sqlite_schema`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SqliteContext {
    /// The schema of the table (`main`, `temp` or an attached database): every statement
    /// and index name is qualified by it.
    pub schema: String,
    /// The table's `CREATE TABLE` text (`sqlite_schema.sql`): what a rebuild rewrites
    /// (`sqlite_create`), copying everything it does not change.
    pub create_sql: String,
    /// Indexes and triggers of the table, and views naming it: dropped and recreated
    /// around a rebuild.
    pub dependents: Vec<SqliteDependent>,
    /// The table's `sqlite_sequence.seq` (an `AUTOINCREMENT` table), restored after a
    /// rebuild so that ids are never reused; `None` without one.
    pub autoincrement_seq: Option<i64>,
    /// Every name of the schema (tables, indexes, triggers, views): the rebuild's
    /// temporary table takes a free one.
    pub names: Vec<String>,
    /// A virtual table (`CREATE VIRTUAL TABLE`): its structure cannot be edited.
    pub virtual_table: bool,
}

/// What a [`SqliteDependent`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependentKind {
    Index,
    Trigger,
    View,
}

/// An object that a table rebuild must drop and recreate, or keep in mind.
#[derive(Debug, Clone, PartialEq)]
pub struct SqliteDependent {
    pub kind: DependentKind,
    pub name: String,
    /// Its `sqlite_schema.sql`; `None` for an automatic index (`sqlite_autoindex_…`, from a
    /// `UNIQUE` or `PRIMARY KEY` constraint), which the `CREATE TABLE` recreates itself.
    pub sql: Option<String>,
}

/// The statements that apply `ops` to `info`; not available until Task 6.
pub fn plan(_info: &TableInfo, _ctx: &SqliteContext, _ops: &[AlterOp]) -> AppResult<DdlPlan> {
    Err(not_available())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{ObjectKind, ObjectRef};
    use crate::error::ErrorKind;

    /// Task 6 replaces this test with the generator's.
    #[test]
    fn not_available_yet() {
        let info = TableInfo {
            object: ObjectRef {
                schema: Some("main".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![],
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: None,
            has_rowid: true,
            order_key: Vec::new(),
        };
        let ops = [AlterOp::DropColumn { name: "a".into() }];
        let err = plan(&info, &SqliteContext::default(), &ops).expect_err("no generator yet");
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, not_available().message);
    }
}
