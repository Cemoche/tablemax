//! Truncate and drop a whole table (spec §4, "Vider et supprimer"), per engine: the most
//! destructive statements the app sends, so they are written here only, from the table's
//! name as the database reported it (`DdlContext`) and the chosen options, never from text a
//! page supplies.
//!
//! | | Truncate | Drop |
//! |---|---|---|
//! | PostgreSQL | `TRUNCATE TABLE "s"."t" [RESTART IDENTITY] [CASCADE]` | `DROP TABLE "s"."t" [CASCADE]` |
//! | MySQL / MariaDB | ``TRUNCATE TABLE `db`.`t` `` | ``DROP TABLE `db`.`t` `` |
//! | SQLite | `DELETE FROM "s"."t"` (+ `DELETE FROM "s"."sqlite_sequence" WHERE "name" = 't'`, "Reset AUTOINCREMENT") | `DROP TABLE "s"."t"` |
//!
//! What each engine does, from its documentation:
//! - **PostgreSQL** (`TRUNCATE`, `DROP TABLE`): both are transactional (rolled back with
//!   the transaction `apply_ddl` opens). Without `CASCADE`, a table referenced by a foreign
//!   key of another table is refused by the server (truncate and drop), and so is a drop of
//!   a table a view uses: the server's message is reported as it is. `CASCADE` and `RESTART
//!   IDENTITY` are never added implicitly: they are the user's options, written in the SQL
//!   shown, and `CASCADE` carries [`DdlNote::Cascade`]. `TRUNCATE` does not fire `ON DELETE`
//!   triggers ([`DdlNote::DeleteTriggersSkipped`]). No `IF EXISTS`: a table gone since the
//!   preview fails, it is not skipped silently.
//! - **MySQL / MariaDB**: `TRUNCATE TABLE` and `DROP TABLE` commit implicitly and cannot be
//!   rolled back (`transactional: false`; `apply_ddl` refuses a session with an open
//!   transaction, which they would commit). `TRUNCATE` is refused by the server when a
//!   foreign key of another table references the table, resets `AUTO_INCREMENT`
//!   ([`DdlNote::AutoIncrementReset`]) and fires no `DELETE` trigger. Neither statement
//!   has an option here: `CASCADE` (accepted and ignored by `DROP TABLE`) and a restart
//!   option are refused.
//! - **SQLite**: no `TRUNCATE`: `DELETE FROM`, which fires the table's `DELETE` triggers
//!   ([`DdlNote::DeleteTriggersFire`]; SQLite's `lang_delete`, "The Truncate Optimization":
//!   rows are erased without being visited only when the table has no triggers).
//!   The `AUTOINCREMENT` counter is kept in `sqlite_sequence`, which a `DELETE FROM` leaves
//!   alone: "Reset AUTOINCREMENT" (`restart_identity`) deletes the table's row there, and
//!   is offered only when that row exists (`SqliteContext::autoincrement_seq`). `DROP TABLE`
//!   removes that row itself. With foreign keys enforced, the deleted rows apply the
//!   `ON DELETE` actions of the keys that reference the table (also for `DROP TABLE`, which
//!   deletes the rows first): [`DdlNote::ReferencedBy`] names those tables. Views that
//!   name a dropped table are kept by SQLite and fail afterwards: [`DdlNote::ViewsBroken`].
//!
//! Refused here (`Invalid`, nothing planned): a view or any object that is not a table
//! (the kind comes from `ddl_context`, read from the database at each preview and commit,
//! never from the page), a name with a NUL, a table without its schema / database where
//! the engine has them, a system schema (PostgreSQL `pg_catalog`, `information_schema`,
//! `pg_toast*`; MySQL `mysql`, `information_schema`, `performance_schema`, `sys`), SQLite's
//! own `sqlite_*` tables, virtual and shadow tables, and an option the engine does not have.
//!
//! The drivers' `apply_ddl` accept a table action's plan only when it is exactly the plan
//! [`plan_table_action`] writes for the context they are given ([`action_of_plan`]): the
//! allow-list of these statements is the generator itself, tied to the table.

use super::sqlite_create::mentions_identifier;
use super::{DdlContext, DdlNote, DdlPlan, DialectContext, TableAction, shown};
use crate::driver::sql::{qualified, quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectKind, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};

fn invalid(message: String) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// PostgreSQL schemas whose tables belong to the server.
fn pg_system_schema(schema: &str) -> bool {
    schema == "pg_catalog" || schema == "information_schema" || schema.starts_with("pg_toast")
}

/// MySQL / MariaDB databases whose tables belong to the server.
fn mysql_system_schema(schema: &str) -> bool {
    ["mysql", "information_schema", "performance_schema", "sys"]
        .iter()
        .any(|s| schema.eq_ignore_ascii_case(s))
}

/// The statements of `action` on the table of `ctx` (see the module documentation). The
/// same function serves the preview and the commit.
pub fn plan_table_action(ctx: &DdlContext, action: &TableAction) -> AppResult<DdlPlan> {
    let info = &ctx.info;
    let name = &info.object.name;
    let n = shown(name);
    if info.kind != ObjectKind::Table {
        let what = if info.kind == ObjectKind::View {
            "a view"
        } else {
            "not a table"
        };
        return Err(invalid(format!("{n} is {what}: only a table is truncated or dropped")));
    }
    if name.is_empty() || name.contains('\0') {
        return Err(invalid("this table name cannot be written in SQL".into()));
    }
    match &ctx.dialect {
        DialectContext::Postgres(_) => postgres(&info.object, &n, action),
        DialectContext::MySql(_) => mysql(&info.object, &n, action),
        DialectContext::Sqlite(lite) => sqlite(ctx, lite, &n, action),
    }
}

/// The schema of `obj`, required (PostgreSQL, MySQL / MariaDB), with no NUL.
fn schema_of<'a>(obj: &'a ObjectRef, n: &str) -> AppResult<&'a str> {
    match obj.schema.as_deref() {
        Some(s) if !s.is_empty() && !s.contains('\0') => Ok(s),
        _ => Err(invalid(format!("the schema of {n} is unknown: reload the table"))),
    }
}

fn postgres(obj: &ObjectRef, n: &str, action: &TableAction) -> AppResult<DdlPlan> {
    let schema = schema_of(obj, n)?;
    if pg_system_schema(schema) {
        return Err(invalid(format!(
            "{n} is a system table: it cannot be truncated or dropped"
        )));
    }
    let table = qualified(Dialect::Postgres, obj);
    let mut notes = Vec::new();
    let sql = match *action {
        TableAction::Truncate {
            cascade,
            restart_identity,
        } => {
            let mut sql = format!("TRUNCATE TABLE {table}");
            if restart_identity {
                sql.push_str(" RESTART IDENTITY");
            }
            if cascade {
                sql.push_str(" CASCADE");
                notes.push(DdlNote::Cascade);
            }
            notes.push(DdlNote::DeleteTriggersSkipped);
            sql
        }
        TableAction::Drop { cascade } => {
            if cascade {
                notes.push(DdlNote::Cascade);
                format!("DROP TABLE {table} CASCADE")
            } else {
                format!("DROP TABLE {table}")
            }
        }
    };
    Ok(DdlPlan {
        statements: vec![sql],
        transactional: true,
        notes,
        rebuild: false,
    })
}

fn mysql(obj: &ObjectRef, n: &str, action: &TableAction) -> AppResult<DdlPlan> {
    let schema = schema_of(obj, n)?;
    if mysql_system_schema(schema) {
        return Err(invalid(format!(
            "{n} is a system table: it cannot be truncated or dropped"
        )));
    }
    let table = qualified(Dialect::MySql, obj);
    let (sql, notes) = match *action {
        TableAction::Truncate {
            cascade,
            restart_identity,
        } => {
            if cascade {
                return Err(invalid(
                    "MySQL and MariaDB have no CASCADE for TRUNCATE: truncate the referencing \
                     tables first"
                        .into(),
                ));
            }
            if restart_identity {
                return Err(invalid(
                    "MySQL and MariaDB always reset AUTO_INCREMENT on TRUNCATE: there is no \
                     option for it"
                        .into(),
                ));
            }
            (
                format!("TRUNCATE TABLE {table}"),
                vec![DdlNote::AutoIncrementReset, DdlNote::DeleteTriggersSkipped],
            )
        }
        TableAction::Drop { cascade } => {
            if cascade {
                return Err(invalid(
                    "MySQL and MariaDB have no CASCADE for DROP TABLE (the word is ignored)".into(),
                ));
            }
            (format!("DROP TABLE {table}"), vec![])
        }
    };
    Ok(DdlPlan {
        statements: vec![sql],
        transactional: false,
        notes,
        rebuild: false,
    })
}

/// SQLite keeps names starting with `sqlite_` for itself.
fn sqlite_reserved(name: &str) -> bool {
    name.len() >= 7 && name.as_bytes()[..7].eq_ignore_ascii_case(b"sqlite_")
}

fn sqlite(
    ctx: &DdlContext,
    lite: &super::sqlite::SqliteContext,
    n: &str,
    action: &TableAction,
) -> AppResult<DdlPlan> {
    let name = ctx.info.object.name.as_str();
    if lite.virtual_table || lite.table_type.eq_ignore_ascii_case("virtual") {
        return Err(invalid(format!(
            "{n} is a virtual table: it is not truncated or dropped here"
        )));
    }
    if lite.table_type.eq_ignore_ascii_case("shadow") {
        return Err(invalid(format!(
            "{n} holds the data of a virtual table: it cannot be truncated or dropped"
        )));
    }
    if lite.table_type != "table" {
        return Err(invalid(format!("the type of {n} is unknown: reload the table")));
    }
    if sqlite_reserved(name) {
        return Err(invalid(format!(
            "{n} is an internal table of SQLite: it cannot be truncated or dropped"
        )));
    }
    let schema = lite.schema.as_str();
    let schema_agrees = ctx
        .info
        .object
        .schema
        .as_deref()
        .is_none_or(|s| s.eq_ignore_ascii_case(schema));
    if schema.is_empty() || schema.contains('\0') || !schema_agrees {
        return Err(invalid(format!("the schema of {n} is unknown: reload the table")));
    }
    let obj = ObjectRef {
        schema: Some(schema.to_string()),
        name: name.to_string(),
    };
    let table = qualified(Dialect::Sqlite, &obj);
    let mut referencing: Vec<String> = Vec::new();
    for r in &lite.referenced_by {
        if !referencing.iter().any(|t| t.eq_ignore_ascii_case(&r.table)) {
            referencing.push(r.table.clone());
        }
    }
    let mut notes = Vec::new();
    if !referencing.is_empty() {
        notes.push(DdlNote::ReferencedBy {
            tables: referencing,
        });
    }
    let statements = match *action {
        TableAction::Truncate {
            cascade,
            restart_identity,
        } => {
            if cascade {
                return Err(invalid(
                    "SQLite has no CASCADE: the foreign keys' own ON DELETE actions apply".into(),
                ));
            }
            // `DELETE FROM` fires the DELETE triggers, `TRUNCATE` elsewhere does not.
            notes.push(DdlNote::DeleteTriggersFire);
            let mut statements = vec![format!("DELETE FROM {table}")];
            if restart_identity {
                if lite.autoincrement_seq.is_none() {
                    return Err(invalid(format!(
                        "{n} has no AUTOINCREMENT counter to reset"
                    )));
                }
                statements.push(format!(
                    "DELETE FROM {}.{} WHERE {} = {}",
                    quote_ident(Dialect::Sqlite, schema),
                    quote_ident(Dialect::Sqlite, "sqlite_sequence"),
                    quote_ident(Dialect::Sqlite, "name"),
                    quote_literal(Dialect::Sqlite, name, false)
                ));
            }
            statements
        }
        TableAction::Drop { cascade } => {
            if cascade {
                return Err(invalid(
                    "SQLite has no CASCADE for DROP TABLE".into(),
                ));
            }
            let views: Vec<String> = lite
                .dependents
                .iter()
                .filter(|d| d.kind == super::sqlite::DependentKind::View)
                .filter(|d| d.sql.as_deref().is_none_or(|sql| mentions_identifier(sql, name)))
                .map(|d| d.name.clone())
                .collect();
            if !views.is_empty() {
                notes.push(DdlNote::ViewsBroken { names: views });
            }
            vec![format!("DROP TABLE {table}")]
        }
    };
    Ok(DdlPlan {
        statements,
        transactional: true,
        notes,
        rebuild: false,
    })
}

/// Every action a page can ask for.
const ACTIONS: [TableAction; 6] = [
    TableAction::Truncate {
        cascade: false,
        restart_identity: false,
    },
    TableAction::Truncate {
        cascade: false,
        restart_identity: true,
    },
    TableAction::Truncate {
        cascade: true,
        restart_identity: false,
    },
    TableAction::Truncate {
        cascade: true,
        restart_identity: true,
    },
    TableAction::Drop { cascade: false },
    TableAction::Drop { cascade: true },
];

/// The table action whose plan on `ctx` is exactly `plan` (statements, notes, transaction,
/// byte for byte), or `None`: the allow-list a driver's `apply_ddl` checks a table action
/// against before it sends anything. A plan made for another table, another engine or with
/// an option the preview did not show is none of them.
pub fn action_of_plan(ctx: &DdlContext, plan: &DdlPlan) -> Option<TableAction> {
    ACTIONS
        .into_iter()
        .find(|a| plan_table_action(ctx, a).is_ok_and(|p| p == *plan))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ddl::mysql::MyContext;
    use crate::driver::ddl::postgres::PgContext;
    use crate::driver::ddl::sqlite::{
        DependentKind, SqliteContext, SqliteDependent, SqliteReference,
    };
    use crate::driver::meta::TableInfo;
    use crate::safety::{self, StatementClass};

    const TRUNCATE: TableAction = TableAction::Truncate {
        cascade: false,
        restart_identity: false,
    };
    const DROP: TableAction = TableAction::Drop { cascade: false };

    fn truncate(cascade: bool, restart_identity: bool) -> TableAction {
        TableAction::Truncate {
            cascade,
            restart_identity,
        }
    }

    fn info(schema: Option<&str>, name: &str, kind: ObjectKind) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: schema.map(str::to_string),
                name: name.into(),
            },
            kind,
            columns: vec![],
            primary_key: vec![],
            indexes: vec![],
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn pg(schema: &str, name: &str) -> DdlContext {
        DdlContext {
            info: info(Some(schema), name, ObjectKind::Table),
            dialect: DialectContext::Postgres(PgContext::default()),
        }
    }

    fn my(schema: &str, name: &str) -> DdlContext {
        DdlContext {
            info: info(Some(schema), name, ObjectKind::Table),
            dialect: DialectContext::MySql(MyContext::default()),
        }
    }

    fn lite_ctx(schema: &str) -> SqliteContext {
        SqliteContext {
            schema: schema.into(),
            table_type: "table".into(),
            ..SqliteContext::default()
        }
    }

    fn lite(schema: &str, name: &str, f: impl FnOnce(&mut SqliteContext)) -> DdlContext {
        let mut l = lite_ctx(schema);
        f(&mut l);
        DdlContext {
            info: info(Some(schema), name, ObjectKind::Table),
            dialect: DialectContext::Sqlite(l),
        }
    }

    fn statements(ctx: &DdlContext, action: &TableAction) -> Vec<String> {
        plan_table_action(ctx, action).unwrap().statements
    }

    fn refused(ctx: &DdlContext, action: &TableAction) -> String {
        let e = plan_table_action(ctx, action).expect_err("refused");
        assert_eq!(e.kind, ErrorKind::Invalid, "{action:?}");
        e.message
    }

    #[test]
    fn statements_per_dialect_and_option() {
        let p = pg("public", "items");
        assert_eq!(statements(&p, &TRUNCATE), [r#"TRUNCATE TABLE "public"."items""#]);
        assert_eq!(
            statements(&p, &truncate(false, true)),
            [r#"TRUNCATE TABLE "public"."items" RESTART IDENTITY"#]
        );
        assert_eq!(
            statements(&p, &truncate(true, false)),
            [r#"TRUNCATE TABLE "public"."items" CASCADE"#]
        );
        assert_eq!(
            statements(&p, &truncate(true, true)),
            [r#"TRUNCATE TABLE "public"."items" RESTART IDENTITY CASCADE"#]
        );
        assert_eq!(statements(&p, &DROP), [r#"DROP TABLE "public"."items""#]);
        assert_eq!(
            statements(&p, &TableAction::Drop { cascade: true }),
            [r#"DROP TABLE "public"."items" CASCADE"#]
        );
        let plan = plan_table_action(&p, &TRUNCATE).unwrap();
        assert!(plan.transactional && !plan.rebuild);
        assert_eq!(plan.notes, [DdlNote::DeleteTriggersSkipped]);
        assert_eq!(
            plan_table_action(&p, &truncate(true, true)).unwrap().notes,
            [DdlNote::Cascade, DdlNote::DeleteTriggersSkipped]
        );
        assert!(plan_table_action(&p, &DROP).unwrap().notes.is_empty());
        assert_eq!(
            plan_table_action(&p, &TableAction::Drop { cascade: true })
                .unwrap()
                .notes,
            [DdlNote::Cascade]
        );

        let m = my("shop", "items");
        assert_eq!(statements(&m, &TRUNCATE), ["TRUNCATE TABLE `shop`.`items`"]);
        assert_eq!(statements(&m, &DROP), ["DROP TABLE `shop`.`items`"]);
        let plan = plan_table_action(&m, &TRUNCATE).unwrap();
        assert!(!plan.transactional && !plan.rebuild);
        assert_eq!(
            plan.notes,
            [DdlNote::AutoIncrementReset, DdlNote::DeleteTriggersSkipped]
        );
        let plan = plan_table_action(&m, &DROP).unwrap();
        assert!(!plan.transactional && plan.notes.is_empty());

        let l = lite("main", "items", |_| {});
        assert_eq!(statements(&l, &TRUNCATE), [r#"DELETE FROM "main"."items""#]);
        assert_eq!(statements(&l, &DROP), [r#"DROP TABLE "main"."items""#]);
        let plan = plan_table_action(&l, &TRUNCATE).unwrap();
        assert!(plan.transactional && !plan.rebuild);
        assert_eq!(plan.notes, [DdlNote::DeleteTriggersFire]);
        // An attached database: its own schema, its own sqlite_sequence.
        let l = lite("aux", "items", |l| l.autoincrement_seq = Some(7));
        assert_eq!(
            statements(&l, &truncate(false, true)),
            [
                r#"DELETE FROM "aux"."items""#,
                r#"DELETE FROM "aux"."sqlite_sequence" WHERE "name" = 'items'"#
            ]
        );
    }

    #[test]
    fn unsupported_options_are_refused() {
        let m = my("shop", "items");
        for action in [
            truncate(true, false),
            truncate(false, true),
            TableAction::Drop { cascade: true },
        ] {
            let message = refused(&m, &action);
            assert!(message.contains("MySQL and MariaDB"), "{message}");
        }
        let l = lite("main", "items", |l| l.autoincrement_seq = Some(1));
        for action in [truncate(true, false), TableAction::Drop { cascade: true }] {
            let message = refused(&l, &action);
            assert!(message.contains("SQLite has no CASCADE"), "{message}");
        }
    }

    /// `DELETE FROM` fires DELETE triggers, `TRUNCATE` elsewhere does not: said for every
    /// SQLite truncate (the context does not read the triggers' events), never for a drop.
    #[test]
    fn sqlite_truncate_says_delete_triggers_fire() {
        let ctx = lite("main", "items", |_| {});
        assert_eq!(
            plan_table_action(&ctx, &TRUNCATE).unwrap().notes,
            [DdlNote::DeleteTriggersFire]
        );
        assert!(plan_table_action(&ctx, &DROP).unwrap().notes.is_empty());
    }

    #[test]
    fn sqlite_reset_autoincrement_only_with_a_sequence() {
        let without = lite("main", "items", |_| {});
        assert_eq!(
            refused(&without, &truncate(false, true)),
            r#""items" has no AUTOINCREMENT counter to reset"#
        );
        let with = lite("main", "items", |l| l.autoincrement_seq = Some(0));
        assert_eq!(statements(&with, &truncate(false, true)).len(), 2);
        // Without the option the counter is left alone.
        assert_eq!(statements(&with, &TRUNCATE).len(), 1);
    }

    /// Views and other kinds are refused whatever the page called them: the kind is the
    /// one `ddl_context` read from the database.
    #[test]
    fn views_and_other_objects_are_refused() {
        {
            let kind = ObjectKind::View;
            let ctxs = [
                DdlContext {
                    info: info(Some("public"), "v", kind),
                    dialect: DialectContext::Postgres(PgContext::default()),
                },
                DdlContext {
                    info: info(Some("shop"), "v", kind),
                    dialect: DialectContext::MySql(MyContext::default()),
                },
                DdlContext {
                    info: info(Some("main"), "v", kind),
                    dialect: DialectContext::Sqlite(lite_ctx("main")),
                },
            ];
            for ctx in &ctxs {
                for action in [TRUNCATE, DROP] {
                    let message = refused(ctx, &action);
                    assert!(message.starts_with("\"v\" is "), "{message}");
                }
            }
        }
    }

    #[test]
    fn system_tables_are_refused() {
        for schema in ["pg_catalog", "information_schema", "pg_toast", "pg_toast_temp_1"] {
            for action in [TRUNCATE, DROP] {
                let message = refused(&pg(schema, "t"), &action);
                assert!(message.contains("system table"), "{schema}: {message}");
            }
        }
        for schema in ["mysql", "INFORMATION_SCHEMA", "performance_schema", "sys"] {
            for action in [TRUNCATE, DROP] {
                let message = refused(&my(schema, "t"), &action);
                assert!(message.contains("system table"), "{schema}: {message}");
            }
        }
        for name in ["sqlite_sequence", "SQLITE_stat1", "sqlite_schema"] {
            for action in [TRUNCATE, DROP] {
                let message = refused(&lite("main", name, |_| {}), &action);
                assert!(message.contains("internal table of SQLite"), "{message}");
            }
        }
        for (ty, virt) in [("virtual", false), ("table", true), ("shadow", false), ("", false)] {
            let ctx = lite("main", "t", |l| {
                l.table_type = ty.into();
                l.virtual_table = virt;
            });
            for action in [TRUNCATE, DROP] {
                refused(&ctx, &action);
            }
        }
        // A table without its schema, or of another schema than the context's.
        let mut ctx = pg("public", "t");
        ctx.info.object.schema = None;
        assert!(refused(&ctx, &DROP).contains("schema"));
        let mut ctx = my("shop", "t");
        ctx.info.object.schema = Some(String::new());
        assert!(refused(&ctx, &DROP).contains("schema"));
        let mut ctx = lite("main", "t", |_| {});
        ctx.info.object.schema = Some("aux".into());
        assert!(refused(&ctx, &DROP).contains("schema"));
    }

    /// Quotes, backticks, dots, spaces, semicolons, a newline and non-ASCII: each name is
    /// one quoted identifier, in the schema too, and the SQLite literal one string.
    #[test]
    fn odd_names_are_quoted_identifiers() {
        let name = "we\"ird`. na;me\nété";
        let schema = "s\"`.; x";
        assert_eq!(
            statements(&pg(schema, name), &truncate(true, true)),
            ["TRUNCATE TABLE \"s\"\"`.; x\".\"we\"\"ird`. na;me\nété\" RESTART IDENTITY CASCADE"]
        );
        assert_eq!(
            statements(&my(schema, name), &DROP),
            ["DROP TABLE `s\"``.; x`.`we\"ird``. na;me\nété`"]
        );
        let name = "it's \"x\"; DROP TABLE y; --";
        let ctx = lite("main", name, |l| l.autoincrement_seq = Some(3));
        assert_eq!(
            statements(&ctx, &truncate(false, true)),
            [
                "DELETE FROM \"main\".\"it's \"\"x\"\"; DROP TABLE y; --\"",
                "DELETE FROM \"main\".\"sqlite_sequence\" WHERE \"name\" = 'it''s \"x\"; DROP TABLE y; --'"
            ]
        );
        // A NUL cannot be written in a name.
        for ctx in [pg("public", "a\0b"), my("shop", "a\0b"), lite("main", "a\0b", |_| {})] {
            refused(&ctx, &DROP);
        }
        refused(&pg("a\0", "t"), &DROP);
    }

    /// Safe mode classifies every generated statement as a write, with the classifier the
    /// SQL editor uses.
    #[test]
    fn every_statement_is_a_write_for_safe_mode() {
        let ctxs = [
            (Dialect::Postgres, pg("public", "we\"ird; t")),
            (Dialect::MySql, my("shop", "we`ird; t")),
            (
                Dialect::Sqlite,
                lite("main", "we\"ird; t", |l| l.autoincrement_seq = Some(1)),
            ),
        ];
        for (d, ctx) in &ctxs {
            for action in ACTIONS {
                let Ok(plan) = plan_table_action(ctx, &action) else {
                    continue;
                };
                for sql in &plan.statements {
                    assert_eq!(safety::classify(*d, sql), StatementClass::Write, "{sql}");
                }
            }
        }
    }

    #[test]
    fn sqlite_notes_name_referencing_tables_and_broken_views() {
        let ctx = lite("main", "Parent", |l| {
            l.referenced_by = vec![
                SqliteReference {
                    table: "child".into(),
                    columns: vec![],
                },
                SqliteReference {
                    table: "CHILD".into(),
                    columns: vec!["id".into()],
                },
                SqliteReference {
                    table: "other".into(),
                    columns: vec![],
                },
            ];
            l.dependents = vec![
                SqliteDependent {
                    kind: DependentKind::View,
                    name: "uses_it".into(),
                    sql: Some("CREATE VIEW uses_it AS SELECT * FROM parent".into()),
                },
                SqliteDependent {
                    kind: DependentKind::View,
                    name: "unrelated".into(),
                    sql: Some("CREATE VIEW unrelated AS SELECT 1 -- parent".into()),
                },
                SqliteDependent {
                    kind: DependentKind::Trigger,
                    name: "trg".into(),
                    sql: Some("CREATE TRIGGER trg AFTER DELETE ON parent BEGIN SELECT 1; END".into()),
                },
            ];
        });
        let referenced = DdlNote::ReferencedBy {
            tables: vec!["child".into(), "other".into()],
        };
        assert_eq!(
            plan_table_action(&ctx, &TRUNCATE).unwrap().notes,
            [referenced.clone(), DdlNote::DeleteTriggersFire]
        );
        assert_eq!(
            plan_table_action(&ctx, &DROP).unwrap().notes,
            [
                referenced,
                DdlNote::ViewsBroken {
                    names: vec!["uses_it".into()]
                }
            ]
        );
    }

    /// The allow-list of `apply_ddl`: exactly a plan of this table, nothing else.
    #[test]
    fn only_a_plan_of_this_table_is_a_table_action() {
        let ctxs = [
            pg("public", "items"),
            my("shop", "items"),
            lite("main", "items", |l| l.autoincrement_seq = Some(2)),
        ];
        for ctx in &ctxs {
            for action in ACTIONS {
                let Ok(plan) = plan_table_action(ctx, &action) else {
                    continue;
                };
                assert_eq!(action_of_plan(ctx, &plan), Some(action), "{plan:?}");
                // Another table, or another schema, is not this one's action.
                let mut other = ctx.clone();
                other.info.object.name = "other".into();
                assert_eq!(action_of_plan(&other, &plan), None);
                // A statement changed or added, a note dropped: none.
                let mut changed = plan.clone();
                changed.statements[0].push_str(" CASCADE");
                assert_eq!(action_of_plan(ctx, &changed), None);
                let mut added = plan.clone();
                added.statements.push("DROP TABLE \"x\"".into());
                assert_eq!(action_of_plan(ctx, &added), None);
                if !plan.notes.is_empty() {
                    let mut silent = plan.clone();
                    silent.notes.clear();
                    assert_eq!(action_of_plan(ctx, &silent), None);
                }
            }
        }
        // A view is never one, whatever the statements.
        let mut view = pg("public", "items");
        let plan = plan_table_action(&view, &DROP).unwrap();
        view.info.kind = ObjectKind::View;
        assert_eq!(action_of_plan(&view, &plan), None);
    }
}
