//! Structure editing: the changes the interface sends (`AlterOp`, `TableAction`), the
//! structure each engine's generator reads (`DdlContext`), and the plan it produces
//! (`DdlPlan`), shown by `StructurePreview` and reported by `StructureOutcome`.
//!
//! The SQL is written only here, from those structured changes: identifiers through
//! `sql::quote_ident`, texts through `sql::quote_literal`, typed types and defaults checked
//! as single expressions. The preview and the commit call the same [`plan`] on the
//! structure read from the database at that moment (`Session::ddl_context`, never a
//! cache), so the SQL shown is the SQL run, and a preview never runs anything.
//! Plan: `docs/superpowers/plans/2026-12-08-tablemax-structure-editing-01.md`; SQL per
//! engine: spec `2026-12-08-tablemax-structure-editing-design.md` §4.

pub mod mysql;
pub mod postgres;
pub mod sqlite;
pub mod sqlite_create;
pub mod table_action;

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::meta::TableInfo;
use crate::error::{AppError, AppResult, ErrorKind};

/// How long a structure commit waits for the table's lock (PostgreSQL `lock_timeout`,
/// MySQL / MariaDB `lock_wait_timeout`), shorter than the grid's commits: an exclusive lock
/// waiting in the queue blocks every other client of the table (spec D10).
pub const DDL_LOCK_TIMEOUT_SECS: u64 = 5;

static LOCK_TIMEOUT_SECS: AtomicU64 = AtomicU64::new(DDL_LOCK_TIMEOUT_SECS);

/// The lock wait bound of a structure commit, in seconds ([`DDL_LOCK_TIMEOUT_SECS`]).
pub fn ddl_lock_timeout_secs() -> u64 {
    LOCK_TIMEOUT_SECS.load(Ordering::Relaxed)
}

/// Tests only: shortens the process-wide lock wait bound.
#[doc(hidden)]
pub fn set_ddl_lock_timeout_secs(secs: u64) {
    LOCK_TIMEOUT_SECS.store(secs.max(1), Ordering::Relaxed);
}

/// The default of a column, as the interface edits it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "camelCase")]
pub enum ColumnDefault {
    /// No default.
    None,
    /// `DEFAULT NULL`.
    Null,
    /// A SQL expression as typed (`0`, `'it''s'`, `now()`): one expression, checked before
    /// it is written into a statement.
    Expression(String),
}

/// A column to add.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewColumn {
    pub name: String,
    /// The SQL type as typed (`numeric(12, 2)`): one expression, checked like a default.
    pub type_name: String,
    pub nullable: bool,
    pub default: ColumnDefault,
    /// `None` or `""`: no comment.
    #[serde(default)]
    pub comment: Option<String>,
}

/// What changes on an existing column; `None` leaves that attribute as it is.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColumnPatch {
    /// The new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ColumnDefault>,
    /// `Some("")` clears the comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

/// An index to create on columns of the table (by their names after the commit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewIndex {
    pub name: String,
    pub columns: Vec<String>,
    pub unique: bool,
}

/// One structure change of a table. A commit sends them all; the generator orders the
/// statements itself (spec §4), whatever the order of the list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AlterOp {
    AddColumn {
        column: NewColumn,
    },
    /// `name`: the column's current name.
    AlterColumn {
        name: String,
        patch: ColumnPatch,
    },
    DropColumn {
        name: String,
    },
    AddIndex {
        index: NewIndex,
    },
    DropIndex {
        name: String,
    },
    /// `name`: the new name, in the same schema / database.
    RenameTable {
        name: String,
    },
}

/// Empty or remove a whole table, from the sidebar (always confirmed in its dialog).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TableAction {
    Truncate {
        /// Also empty the tables that reference it (PostgreSQL `CASCADE`).
        #[serde(default)]
        cascade: bool,
        /// Restart its identity / auto-increment counters.
        #[serde(default)]
        restart_identity: bool,
    },
    Drop {
        /// Also drop what depends on it (PostgreSQL `CASCADE`).
        #[serde(default)]
        cascade: bool,
    },
}

/// What the preview of a commit warns about.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DdlNote {
    /// SQLite: the table is rebuilt (new table, copy of the rows, swap).
    TableRebuild,
    /// The statements do not run in one transaction (MySQL / MariaDB).
    NonTransactional,
    /// MySQL / MariaDB without a strict sql_mode: a type or nullability change may
    /// truncate or replace values silently.
    NotStrictSqlMode,
    /// Indexes the commit drops along with a dropped column.
    IndexesAffected { names: Vec<String> },
}

/// The SQL of a commit, as the interface shows it before running it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StructurePreview {
    pub statements: Vec<String>,
    /// All statements run in one transaction (all or nothing).
    pub transactional: bool,
    pub notes: Vec<DdlNote>,
}

/// The result of a structure commit. Not applied: `error` says why and `failed_index` is
/// the statement of the plan that failed (`None` when the commit itself failed);
/// `committed` counts the statements that stayed applied (0 when all or nothing).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StructureOutcome {
    pub applied: bool,
    pub failed_index: Option<usize>,
    pub error: Option<AppError>,
    pub committed: usize,
}

/// The statements of a commit, as one engine's generator writes them.
#[derive(Debug, Clone, PartialEq)]
pub struct DdlPlan {
    pub statements: Vec<String>,
    /// All statements run in one transaction (PostgreSQL, SQLite); MySQL / MariaDB plans
    /// hold one statement and are not transactional.
    pub transactional: bool,
    pub notes: Vec<DdlNote>,
    /// SQLite: the plan rebuilds the table, so `apply_ddl` turns `foreign_keys` off around
    /// it and checks the foreign keys before COMMIT.
    pub rebuild: bool,
}

impl DdlPlan {
    /// What the interface shows: the statements, whether they are all or nothing, the notes.
    pub fn preview(&self) -> StructurePreview {
        StructurePreview {
            statements: self.statements.clone(),
            transactional: self.transactional,
            notes: self.notes.clone(),
        }
    }
}

/// The structure a plan is written from, read from the database for each preview and each
/// commit (`Session::ddl_context`, never the manager's `table_info` cache).
#[derive(Debug, Clone, PartialEq)]
pub struct DdlContext {
    /// The table (or view, refused) as it is now.
    pub info: TableInfo,
    /// What the engine's generator needs beyond `info`.
    pub dialect: DialectContext,
}

/// The engine-specific part of a [`DdlContext`].
#[derive(Debug, Clone, PartialEq)]
pub enum DialectContext {
    Postgres(postgres::PgContext),
    /// MySQL and MariaDB.
    MySql(mysql::MyContext),
    Sqlite(sqlite::SqliteContext),
}

/// The statements that apply `ops` to the table of `ctx`, from the engine's generator.
/// The same function serves the preview and the commit.
pub fn plan(ctx: &DdlContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    match &ctx.dialect {
        DialectContext::Postgres(pg) => postgres::plan(&ctx.info, pg, ops),
        DialectContext::MySql(my) => mysql::plan(&ctx.info, my, ops),
        DialectContext::Sqlite(lite) => sqlite::plan(&ctx.info, lite, ops),
    }
}

/// The refusal of a connection (or engine) that cannot edit structure yet.
pub fn not_available() -> AppError {
    AppError::new(
        ErrorKind::Invalid,
        "structure editing is not available for this connection",
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::driver::{ObjectKind, ObjectRef};

    #[test]
    fn alter_ops_wire_shape() {
        // Same JSON as the fixtures of src/lib/types.shape.test.ts.
        let wire = json!([
            {"kind": "addColumn", "column": {"name": "a", "typeName": "numeric(12, 2)",
                "nullable": false, "default": {"t": "expression", "v": "0"}, "comment": "it's"}},
            {"kind": "addColumn", "column": {"name": "b", "typeName": "text",
                "nullable": true, "default": {"t": "none"}, "comment": null}},
            {"kind": "alterColumn", "name": "c", "patch": {"typeName": "bigint", "default": {"t": "null"}}},
            {"kind": "alterColumn", "name": "d", "patch": {"name": "e", "nullable": true, "comment": ""}},
            {"kind": "dropColumn", "name": "f"},
            {"kind": "addIndex", "index": {"name": "i", "columns": ["a", "b"], "unique": true}},
            {"kind": "dropIndex", "name": "j"},
            {"kind": "renameTable", "name": "t2"}
        ]);
        let ops = vec![
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "a".into(),
                    type_name: "numeric(12, 2)".into(),
                    nullable: false,
                    default: ColumnDefault::Expression("0".into()),
                    comment: Some("it's".into()),
                },
            },
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "b".into(),
                    type_name: "text".into(),
                    nullable: true,
                    default: ColumnDefault::None,
                    comment: None,
                },
            },
            AlterOp::AlterColumn {
                name: "c".into(),
                patch: ColumnPatch {
                    type_name: Some("bigint".into()),
                    default: Some(ColumnDefault::Null),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::AlterColumn {
                name: "d".into(),
                patch: ColumnPatch {
                    name: Some("e".into()),
                    nullable: Some(true),
                    comment: Some(String::new()),
                    ..ColumnPatch::default()
                },
            },
            AlterOp::DropColumn { name: "f".into() },
            AlterOp::AddIndex {
                index: NewIndex {
                    name: "i".into(),
                    columns: vec!["a".into(), "b".into()],
                    unique: true,
                },
            },
            AlterOp::DropIndex { name: "j".into() },
            AlterOp::RenameTable { name: "t2".into() },
        ];
        assert_eq!(
            serde_json::from_value::<Vec<AlterOp>>(wire.clone()).unwrap(),
            ops
        );
        assert_eq!(serde_json::to_value(&ops).unwrap(), wire);

        // A new column may leave its comment out; a patch carries only what changes.
        let col: NewColumn = serde_json::from_value(json!(
            {"name": "x", "typeName": "int", "nullable": true, "default": {"t": "none"}}
        ))
        .unwrap();
        assert_eq!(col.comment, None);
        let patch: ColumnPatch = serde_json::from_value(json!({"nullable": false})).unwrap();
        assert_eq!(
            patch,
            ColumnPatch {
                nullable: Some(false),
                ..ColumnPatch::default()
            }
        );
        assert_eq!(patch.name, None);
        assert_eq!(patch.type_name, None);
        assert_eq!(patch.default, None);
        assert_eq!(patch.comment, None);
        assert_eq!(
            serde_json::to_value(ColumnPatch::default()).unwrap(),
            json!({})
        );

        // Table actions: options left out are off.
        let actions: Vec<TableAction> = serde_json::from_value(json!([
            {"kind": "truncate"},
            {"kind": "truncate", "cascade": true, "restartIdentity": true},
            {"kind": "drop"},
            {"kind": "drop", "cascade": true}
        ]))
        .unwrap();
        assert_eq!(
            actions,
            vec![
                TableAction::Truncate {
                    cascade: false,
                    restart_identity: false
                },
                TableAction::Truncate {
                    cascade: true,
                    restart_identity: true
                },
                TableAction::Drop { cascade: false },
                TableAction::Drop { cascade: true },
            ]
        );
        assert_eq!(
            serde_json::to_value(&actions[0]).unwrap(),
            json!({"kind": "truncate", "cascade": false, "restartIdentity": false})
        );

        // What the backend sends back.
        let notes = vec![
            DdlNote::TableRebuild,
            DdlNote::NonTransactional,
            DdlNote::NotStrictSqlMode,
            DdlNote::IndexesAffected {
                names: vec!["i".into()],
            },
        ];
        let plan = DdlPlan {
            statements: vec!["ALTER TABLE \"t\" DROP COLUMN \"f\"".into()],
            transactional: true,
            notes,
            rebuild: true,
        };
        assert_eq!(
            serde_json::to_value(plan.preview()).unwrap(),
            json!({
                "statements": ["ALTER TABLE \"t\" DROP COLUMN \"f\""],
                "transactional": true,
                "notes": [
                    {"kind": "tableRebuild"},
                    {"kind": "nonTransactional"},
                    {"kind": "notStrictSqlMode"},
                    {"kind": "indexesAffected", "names": ["i"]}
                ]
            })
        );
        let failed = StructureOutcome {
            applied: false,
            failed_index: Some(1),
            error: Some(AppError::new(ErrorKind::Query, "boom")),
            committed: 0,
        };
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            json!({"applied": false, "failedIndex": 1,
                "error": {"kind": "query", "message": "boom"}, "committed": 0})
        );
        let done = StructureOutcome {
            applied: true,
            failed_index: None,
            error: None,
            committed: 0,
        };
        assert_eq!(
            serde_json::to_value(&done).unwrap(),
            json!({"applied": true, "failedIndex": null, "error": null, "committed": 0})
        );
    }

    fn table() -> TableInfo {
        TableInfo {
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
        }
    }

    #[test]
    fn plan_is_not_available_yet() {
        let dialects = [
            DialectContext::Postgres(postgres::PgContext::default()),
            DialectContext::MySql(mysql::MyContext::default()),
            DialectContext::Sqlite(sqlite::SqliteContext::default()),
        ];
        let ops = [AlterOp::DropColumn { name: "a".into() }];
        for dialect in dialects {
            let ctx = DdlContext {
                info: table(),
                dialect,
            };
            let err = plan(&ctx, &ops).expect_err("no generator yet");
            assert_eq!(err.kind, ErrorKind::Invalid, "{:?}", ctx.dialect);
            assert_eq!(
                err.message,
                "structure editing is not available for this connection"
            );
            let err = table_action::plan_table_action(&ctx, &TableAction::Drop { cascade: false })
                .expect_err("no table actions yet");
            assert_eq!(err.kind, ErrorKind::Invalid);
        }
        assert_eq!(not_available().kind, ErrorKind::Invalid);
    }
}
