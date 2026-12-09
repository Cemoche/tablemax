//! PostgreSQL ALTER generation (spec §4). The plan holds only DDL: `apply_ddl`
//! (`driver/postgres.rs`) runs it in one transaction, after `LOCK TABLE … IN ACCESS
//! EXCLUSIVE MODE` under `lock_timeout` ([`super::ddl_lock_timeout_secs`]), and nothing in
//! it refuses a transaction block (no `CONCURRENTLY`). Statements come in a fixed order,
//! whatever the order of the changes:
//!
//! 1. dropped indexes: `DROP INDEX "s"."i"`, or `ALTER TABLE … DROP CONSTRAINT "i"` for the
//!    index of a constraint (`PgContext::constraint_indexes`);
//! 2. dropped columns, in one `ALTER TABLE`, without `CASCADE` (a dependent view makes the
//!    commit fail with the server's message);
//! 3. one `ALTER TABLE … RENAME COLUMN` per renamed column (PostgreSQL combines a rename
//!    with no other action);
//! 4. one `ALTER TABLE` holding, under the new names and in table order, the type changes
//!    (never with `USING`, spec D7: the server's assignment cast refuses a value that does
//!    not fit instead of truncating it), nullability and default changes, then the added
//!    columns in the order they were added. A type change alone is `TYPE` alone: the server
//!    converts the current default with the same assignment cast as the values (and says so
//!    when it cannot). A type change that also sets or drops the default is `DROP DEFAULT`,
//!    `TYPE`, then the new default, as in the PostgreSQL documentation, so the old default
//!    is never cast. The current default is never written back: its text (`pg_get_expr`)
//!    depends on the settings of the session that read it;
//! 5. `COMMENT ON COLUMN` (`IS NULL` clears);
//! 6. `CREATE [UNIQUE] INDEX`, in the order they were added;
//! 7. the table rename, last.
//!
//! The changes arrive validated (`ddl::validate`, Task 2): the generator does not check them
//! again and never leaves one out, so a change that no longer applies fails on the server.
//! Identifiers go through `sql::quote_ident`, comments through `sql::quote_literal`; types
//! and defaults are the typed fragments, written byte for byte as `ddl::fragment` checked
//! them (never trimmed or rewritten: the check holds for that exact text only). Nothing
//! read from the server is written into a statement except identifiers, quoted.

use super::{AlterOp, ColumnDefault, ColumnPatch, DdlNote, DdlPlan, NewColumn, NewIndex};
use crate::driver::meta::{IndexInfo, TableInfo};
use crate::driver::sql::{qualified, quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectRef};
use crate::error::AppResult;

const PG: Dialect = Dialect::Postgres;

/// What the PostgreSQL generator needs beyond `TableInfo`, read by `Session::ddl_context`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgContext {
    /// Indexes owned by a primary key, unique or exclusion constraint of the table
    /// (`pg_constraint.conindid` with `contype` `p`, `u` or `x`): `DROP INDEX` refuses them,
    /// so dropping one is `ALTER TABLE … DROP CONSTRAINT`.
    pub constraint_indexes: Vec<String>,
    /// CHECK constraints of the table (`contype = 'c'`) with the columns each one uses
    /// (`conkey`): `DROP COLUMN` drops every one that uses the column, without `CASCADE`.
    pub checks: Vec<PgCheck>,
    /// Sequences owned by a column of the table through a serial default (`pg_depend`
    /// `deptype = 'a'`; an identity's sequence, `'i'`, follows its column's type).
    pub owned_sequences: Vec<PgOwnedSequence>,
}

/// A CHECK constraint of the table.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgCheck {
    pub name: String,
    /// The columns its expression uses, in `conkey` order.
    pub columns: Vec<String>,
}

/// A sequence a column owns (`serial`, `OWNED BY`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PgOwnedSequence {
    pub column: String,
    /// The sequence's name (in its own schema, which is the table's for a serial).
    pub sequence: String,
    /// Its data type (`pg_sequence.seqtypid`): `integer` for `serial`.
    pub type_name: String,
}

/// The statements that apply `ops` (validated) to `info`, in the order of the module
/// documentation; one transaction, no rebuild. Notes what PostgreSQL changes without a
/// word: the indexes (`IndexesAffected`), foreign keys and CHECK constraints
/// (`ConstraintsAffected`) it drops along with a dropped column, and the sequence a serial
/// column keeps at its old type when the column's type changes (`SequenceTypeKept`).
pub fn plan(info: &TableInfo, ctx: &PgContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    let mut dropped_indexes: Vec<&str> = Vec::new();
    let mut dropped_columns: Vec<&str> = Vec::new();
    let mut altered: Vec<(&str, &ColumnPatch)> = Vec::new();
    let mut added_columns: Vec<&NewColumn> = Vec::new();
    let mut added_indexes: Vec<&NewIndex> = Vec::new();
    let mut table_names: Vec<&str> = Vec::new();
    for op in ops {
        match op {
            AlterOp::DropIndex { name } => dropped_indexes.push(name.as_str()),
            AlterOp::DropColumn { name } => dropped_columns.push(name.as_str()),
            AlterOp::AlterColumn { name, patch } => altered.push((name.as_str(), patch)),
            AlterOp::AddColumn { column } => added_columns.push(column),
            AlterOp::AddIndex { index } => added_indexes.push(index),
            AlterOp::RenameTable { name } => table_names.push(name.as_str()),
        }
    }
    // Table order; the sorts are stable, so a name the table does not have (a change that
    // no longer applies) keeps its place after the others.
    let column_at = |name: &str| {
        info.columns
            .iter()
            .position(|c| c.name == name)
            .unwrap_or(usize::MAX)
    };
    let index_at = |name: &str| {
        info.indexes
            .iter()
            .position(|i| i.name == name)
            .unwrap_or(usize::MAX)
    };
    dropped_indexes.sort_by_key(|name| index_at(name));
    dropped_columns.sort_by_key(|name| column_at(name));
    altered.sort_by_key(|(name, _)| column_at(name));

    let table = qualified(PG, &info.object);
    let mut statements = Vec::new();

    for name in &dropped_indexes {
        statements.push(if ctx.constraint_indexes.iter().any(|c| c == name) {
            format!(
                "ALTER TABLE {table} DROP CONSTRAINT {}",
                quote_ident(PG, name)
            )
        } else {
            let index = ObjectRef {
                schema: info.object.schema.clone(),
                name: name.to_string(),
            };
            format!("DROP INDEX {}", qualified(PG, &index))
        });
    }

    if !dropped_columns.is_empty() {
        let clauses: Vec<String> = dropped_columns
            .iter()
            .map(|name| format!("DROP COLUMN {}", quote_ident(PG, name)))
            .collect();
        statements.push(alter_table(&table, &clauses));
    }

    for (name, patch) in &altered {
        if let Some(new_name) = &patch.name {
            statements.push(format!(
                "ALTER TABLE {table} RENAME COLUMN {} TO {}",
                quote_ident(PG, name),
                quote_ident(PG, new_name)
            ));
        }
    }

    let mut clauses = Vec::new();
    for (name, patch) in &altered {
        let column = quote_ident(PG, final_name(name, patch));
        column_clauses(&column, patch, &mut clauses);
    }
    clauses.extend(
        added_columns
            .iter()
            .map(|column| format!("ADD COLUMN {}", column_definition(column))),
    );
    if !clauses.is_empty() {
        statements.push(alter_table(&table, &clauses));
    }

    for (name, patch) in &altered {
        if let Some(comment) = &patch.comment {
            statements.push(comment_on(&table, final_name(name, patch), comment));
        }
    }
    for column in &added_columns {
        if let Some(comment) = column.comment.as_deref().filter(|c| !c.is_empty()) {
            statements.push(comment_on(&table, &column.name, comment));
        }
    }

    for index in &added_indexes {
        let columns: Vec<String> = index.columns.iter().map(|c| quote_ident(PG, c)).collect();
        statements.push(format!(
            "CREATE {}INDEX {} ON {table} ({})",
            if index.unique { "UNIQUE " } else { "" },
            quote_ident(PG, &index.name),
            columns.join(", ")
        ));
    }

    let mut current = info.object.clone();
    for name in table_names {
        statements.push(format!(
            "ALTER TABLE {} RENAME TO {}",
            qualified(PG, &current),
            quote_ident(PG, name)
        ));
        current.name = name.to_string();
    }

    let affected: Vec<String> = info
        .indexes
        .iter()
        .filter(|index| !dropped_indexes.contains(&index.name.as_str()))
        .filter(|index| {
            dropped_columns
                .iter()
                .any(|column| index_uses_column(index, column))
        })
        .map(|index| index.name.clone())
        .collect();
    let mut notes = Vec::new();
    if !affected.is_empty() {
        notes.push(DdlNote::IndexesAffected { names: affected });
    }
    let drops_one_of = |columns: &[String]| {
        dropped_columns
            .iter()
            .any(|dropped| columns.iter().any(|c| c == dropped))
    };
    let constraints: Vec<String> = info
        .foreign_keys
        .iter()
        .filter(|fk| drops_one_of(&fk.columns))
        .map(|fk| fk.name.clone())
        .chain(
            ctx.checks
                .iter()
                .filter(|check| drops_one_of(&check.columns))
                .map(|check| check.name.clone()),
        )
        .collect();
    if !constraints.is_empty() {
        notes.push(DdlNote::ConstraintsAffected { names: constraints });
    }
    for (name, patch) in &altered {
        if patch.type_name.is_none() {
            continue;
        }
        for owned in ctx.owned_sequences.iter().filter(|s| s.column == *name) {
            notes.push(DdlNote::SequenceTypeKept {
                column: final_name(name, patch).to_string(),
                sequence: owned.sequence.clone(),
                type_name: owned.type_name.clone(),
            });
        }
    }

    Ok(DdlPlan {
        statements,
        transactional: true,
        notes,
        rebuild: false,
    })
}

/// The column's name once the renames have run.
fn final_name<'a>(name: &'a str, patch: &'a ColumnPatch) -> &'a str {
    patch.name.as_deref().unwrap_or(name)
}

/// One `ALTER TABLE` carrying several actions, one per line.
fn alter_table(table: &str, clauses: &[String]) -> String {
    format!("ALTER TABLE {table} {}", clauses.join(",\n  "))
}

/// The actions of step 4 for one existing column (`column`: its quoted final name).
fn column_clauses(column: &str, patch: &ColumnPatch, out: &mut Vec<String>) {
    let mut default = patch.default.as_ref();
    if let Some(type_name) = &patch.type_name {
        let retype = format!("ALTER COLUMN {column} TYPE {type_name}");
        match default.take() {
            // The server converts the current default along with the values.
            None => out.push(retype),
            // The old default goes first (DROP DEFAULT runs in the server's first pass
            // anyway), so it is never cast; harmless on a column without one.
            Some(new) => {
                out.push(format!("ALTER COLUMN {column} DROP DEFAULT"));
                out.push(retype);
                if *new != ColumnDefault::None {
                    out.push(default_clause(column, new));
                }
            }
        }
    }
    if let Some(nullable) = patch.nullable {
        let verb = if nullable { "DROP" } else { "SET" };
        out.push(format!("ALTER COLUMN {column} {verb} NOT NULL"));
    }
    if let Some(new) = default {
        out.push(default_clause(column, new));
    }
}

fn default_clause(column: &str, default: &ColumnDefault) -> String {
    match default {
        ColumnDefault::None => format!("ALTER COLUMN {column} DROP DEFAULT"),
        ColumnDefault::Null => format!("ALTER COLUMN {column} SET DEFAULT NULL"),
        ColumnDefault::Expression(expr) => format!("ALTER COLUMN {column} SET DEFAULT {expr}"),
    }
}

/// `"name" type [NOT NULL] [DEFAULT …]` of an added column.
fn column_definition(column: &NewColumn) -> String {
    let mut sql = format!("{} {}", quote_ident(PG, &column.name), column.type_name);
    if !column.nullable {
        sql.push_str(" NOT NULL");
    }
    match &column.default {
        ColumnDefault::None => {}
        ColumnDefault::Null => sql.push_str(" DEFAULT NULL"),
        ColumnDefault::Expression(expr) => {
            sql.push_str(" DEFAULT ");
            sql.push_str(expr);
        }
    }
    sql
}

/// `COMMENT ON COLUMN`; an empty comment clears it (`IS NULL`).
fn comment_on(table: &str, column: &str, comment: &str) -> String {
    let text = if comment.is_empty() {
        "NULL".to_string()
    } else {
        // PostgreSQL ignores the backslash flag: `E'…'` when the text has a `\`.
        quote_literal(PG, comment, false)
    };
    format!(
        "COMMENT ON COLUMN {table}.{} IS {text}",
        quote_ident(PG, column)
    )
}

/// `DROP COLUMN` drops, without `CASCADE` and without a word, every index that uses the
/// column: as a key column, or in an expression, `INCLUDE` or the `WHERE` predicate of its
/// definition (`pg_get_indexdef`).
fn index_uses_column(index: &IndexInfo, column: &str) -> bool {
    index.columns.iter().any(|c| c == column)
        || index
            .definition
            .as_deref()
            .is_some_and(|definition| definition_names_column(definition, column))
}

/// Whether the part of an index definition after `USING <method>` names `column`, read as
/// `pg_get_indexdef` prints it: constants skipped, quoted identifiers unquoted, a bare
/// identifier always in lower case (its keywords are in upper case). Not a column: a
/// function name (before `(`), a part of a qualified name, a type (after `::`, and the
/// next words of a type such as `character varying` or `time with time zone`), a
/// collation, or an operator class (an identifier right after a column or `)`).
fn definition_names_column(definition: &str, column: &str) -> bool {
    let tokens = tokens(definition);
    let Some(using) = tokens
        .iter()
        .position(|t| matches!(t, Token::Word(w, false) if w == "USING"))
    else {
        return false;
    };
    let body = tokens.get(using + 2..).unwrap_or_default();
    body.iter().enumerate().any(|(i, token)| {
        let Token::Word(word, quoted) = token else {
            return false;
        };
        let names = word == column && is_identifier(word, *quoted);
        let before = i.checked_sub(1).and_then(|p| body.get(p));
        let after = body.get(i + 1);
        names
            && !matches!(before, Some(Token::Cast | Token::Punct('.' | ')')))
            && !matches!(before, Some(Token::Word(w, false)) if w == "COLLATE")
            && !matches!(before, Some(Token::Word(w, quoted)) if is_identifier(w, *quoted))
            && !matches!(after, Some(Token::Punct('(' | '.')))
    })
}

/// A word `pg_get_indexdef` prints as an identifier (or a type or function name), not as a
/// keyword: quoted, or bare and in lower case.
fn is_identifier(word: &str, quoted: bool) -> bool {
    quoted || !word.chars().any(char::is_uppercase)
}

/// A token of a definition printed by PostgreSQL.
#[derive(Debug, PartialEq)]
enum Token {
    /// An identifier or a keyword; `true` when it was quoted (its `""` undone).
    Word(String, bool),
    /// `::`
    Cast,
    /// A string or a number.
    Constant,
    Punct(char),
}

fn tokens(sql: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '\'' | '"' => {
                let mut text = String::new();
                while let Some(d) = chars.next() {
                    if d == c {
                        if chars.peek() != Some(&c) {
                            break;
                        }
                        chars.next();
                    }
                    text.push(d);
                }
                out.push(if c == '"' {
                    Token::Word(text, true)
                } else {
                    Token::Constant
                });
            }
            ':' if chars.peek() == Some(&':') => {
                chars.next();
                out.push(Token::Cast);
            }
            c if c.is_alphabetic() || c == '_' => {
                let mut word = String::from(c);
                while let Some(&d) = chars.peek() {
                    if !(d.is_alphanumeric() || d == '_' || d == '$') {
                        break;
                    }
                    word.push(d);
                    chars.next();
                }
                out.push(Token::Word(word, false));
            }
            c if c.is_ascii_digit() => {
                while chars
                    .peek()
                    .is_some_and(|d| d.is_alphanumeric() || *d == '.' || *d == '_')
                {
                    chars.next();
                }
                out.push(Token::Constant);
            }
            c => out.push(Token::Punct(c)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ObjectKind;
    use crate::driver::ddl::fragment;
    use crate::driver::meta::ColumnInfo;

    fn column(name: &str, type_name: &str, nullable: bool, default: Option<&str>) -> ColumnInfo {
        ColumnInfo {
            name: name.into(),
            type_name: type_name.into(),
            base_type: type_name.into(),
            nullable,
            default: default.map(Into::into),
            auto_increment: false,
            generated: false,
            binary: false,
            comment: None,
        }
    }

    fn index(name: &str, columns: &[&str], unique: bool, definition: &str) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            primary: false,
            definition: Some(definition.into()),
        }
    }

    /// `public.t`: a serial key, a varchar and a numeric with defaults, two nullable texts;
    /// the primary key and `t_email_key` are constraint indexes.
    fn table() -> TableInfo {
        let mut id = column(
            "id",
            "integer",
            false,
            Some("nextval('t_id_seq'::regclass)"),
        );
        id.auto_increment = true;
        let mut note = column("note", "text", true, None);
        note.comment = Some("old".into());
        let mut pkey = index(
            "t_pkey",
            &["id"],
            true,
            "CREATE UNIQUE INDEX t_pkey ON public.t USING btree (id)",
        );
        pkey.primary = true;
        TableInfo {
            object: ObjectRef {
                schema: Some("public".into()),
                name: "t".into(),
            },
            kind: ObjectKind::Table,
            columns: vec![
                id,
                column(
                    "name",
                    "character varying(10)",
                    false,
                    Some("'x'::character varying"),
                ),
                column("email", "text", true, None),
                column("price", "numeric(12,2)", true, Some("0")),
                note,
            ],
            primary_key: vec!["id".into()],
            indexes: vec![
                pkey,
                index(
                    "t_email_key",
                    &["email"],
                    true,
                    "CREATE UNIQUE INDEX t_email_key ON public.t USING btree (email)",
                ),
                index(
                    "t_name_idx",
                    &["name"],
                    false,
                    "CREATE INDEX t_name_idx ON public.t USING btree (name)",
                ),
            ],
            foreign_keys: vec![],
            row_key: Some(vec!["id".into()]),
            has_rowid: false,
            order_key: Vec::new(),
        }
    }

    fn ctx() -> PgContext {
        PgContext {
            constraint_indexes: vec!["t_pkey".into(), "t_email_key".into()],
            ..PgContext::default()
        }
    }

    fn statements_for(info: &TableInfo, ops: &[AlterOp]) -> Vec<String> {
        plan(info, &ctx(), ops).expect("plan").statements
    }

    fn statements(ops: &[AlterOp]) -> Vec<String> {
        statements_for(&table(), ops)
    }

    fn add(name: &str, type_name: &str, nullable: bool, default: ColumnDefault) -> AlterOp {
        AlterOp::AddColumn {
            column: NewColumn {
                name: name.into(),
                type_name: type_name.into(),
                nullable,
                default,
                comment: None,
            },
        }
    }

    fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
        AlterOp::AlterColumn {
            name: name.into(),
            patch,
        }
    }

    fn expr(e: &str) -> Option<ColumnDefault> {
        Some(ColumnDefault::Expression(e.into()))
    }

    fn add_index(name: &str, columns: &[&str], unique: bool) -> AlterOp {
        AlterOp::AddIndex {
            index: NewIndex {
                name: name.into(),
                columns: columns.iter().map(|c| c.to_string()).collect(),
                unique,
            },
        }
    }

    #[test]
    fn one_transaction_without_rebuild() {
        let plan = plan(
            &table(),
            &ctx(),
            &[
                AlterOp::DropIndex {
                    name: "t_name_idx".into(),
                },
                add_index("t_price_idx", &["price"], false),
            ],
        )
        .expect("plan");
        assert!(plan.transactional);
        assert!(!plan.rebuild);
        assert!(plan.notes.is_empty());
        // Nothing that refuses to run inside a transaction block.
        assert!(plan.statements.iter().all(|s| !s.contains("CONCURRENTLY")));
    }

    #[test]
    fn add_column_with_type_null_default_and_comment() {
        let ops = [
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "qty".into(),
                    type_name: "integer".into(),
                    nullable: false,
                    default: ColumnDefault::Expression("0".into()),
                    comment: Some("units".into()),
                },
            },
            add("memo", "text", true, ColumnDefault::None),
            AlterOp::AddColumn {
                column: NewColumn {
                    name: "flag".into(),
                    type_name: "boolean".into(),
                    nullable: true,
                    default: ColumnDefault::Null,
                    // Empty: no comment.
                    comment: Some(String::new()),
                },
            },
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"qty\" integer NOT NULL DEFAULT 0,\n  \
                 ADD COLUMN \"memo\" text,\n  \
                 ADD COLUMN \"flag\" boolean DEFAULT NULL",
                "COMMENT ON COLUMN \"public\".\"t\".\"qty\" IS 'units'",
            ]
        );

        // Added columns keep the order they were added in.
        let ops = [
            add("b", "text", true, ColumnDefault::None),
            AlterOp::DropColumn {
                name: "note".into(),
            },
            add("a", "text", true, ColumnDefault::None),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" DROP COLUMN \"note\"",
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"b\" text,\n  ADD COLUMN \"a\" text",
            ]
        );
    }

    #[test]
    fn renames_come_first_and_later_actions_use_the_new_name() {
        let ops = [
            alter(
                "email",
                ColumnPatch {
                    name: Some("mail".into()),
                    nullable: Some(false),
                    comment: Some("contact".into()),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "name",
                ColumnPatch {
                    name: Some("label".into()),
                    type_name: Some("text".into()),
                    ..ColumnPatch::default()
                },
            ),
            add_index("t_mail_idx", &["mail", "label"], false),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"name\" TO \"label\"",
                "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"email\" TO \"mail\"",
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"label\" TYPE text,\n  \
                 ALTER COLUMN \"mail\" SET NOT NULL",
                "COMMENT ON COLUMN \"public\".\"t\".\"mail\" IS 'contact'",
                "CREATE INDEX \"t_mail_idx\" ON \"public\".\"t\" (\"mail\", \"label\")",
            ]
        );

        // A rename alone is one statement.
        let ops = [alter(
            "note",
            ColumnPatch {
                name: Some("remark".into()),
                ..ColumnPatch::default()
            },
        )];
        assert_eq!(
            statements(&ops),
            ["ALTER TABLE \"public\".\"t\" RENAME COLUMN \"note\" TO \"remark\""]
        );
    }

    #[test]
    fn type_change_has_no_using_and_wraps_the_default() {
        let retype = |name: &str, type_name: &str, default: Option<ColumnDefault>| {
            alter(
                name,
                ColumnPatch {
                    type_name: Some(type_name.into()),
                    default,
                    ..ColumnPatch::default()
                },
            )
        };
        // A type change alone is TYPE alone, with or without a current default: the server
        // converts that default with the same assignment cast as the values.
        let ops = [
            retype("price", "numeric(14, 4)", None),
            retype("email", "varchar(320)", None),
            retype("id", "bigint", None),
        ];
        let alone = statements(&ops);
        assert_eq!(
            alone,
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"id\" TYPE bigint,\n  \
                 ALTER COLUMN \"email\" TYPE varchar(320),\n  \
                 ALTER COLUMN \"price\" TYPE numeric(14, 4)"
            ]
        );

        // With a default change: the old default is dropped first (never cast), then the
        // new one is set, or none (dropped once), or NULL; also on a column without one.
        let ops = [
            retype("price", "integer", Some(ColumnDefault::None)),
            retype("name", "text", Some(ColumnDefault::Null)),
            retype("email", "varchar(320)", expr("'none'")),
            retype("id", "bigint", expr("0")),
        ];
        let wrapped = statements(&ops);
        assert_eq!(
            wrapped,
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"id\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"id\" TYPE bigint,\n  \
                 ALTER COLUMN \"id\" SET DEFAULT 0,\n  \
                 ALTER COLUMN \"name\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"name\" TYPE text,\n  \
                 ALTER COLUMN \"name\" SET DEFAULT NULL,\n  \
                 ALTER COLUMN \"email\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"email\" TYPE varchar(320),\n  \
                 ALTER COLUMN \"email\" SET DEFAULT 'none',\n  \
                 ALTER COLUMN \"price\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"price\" TYPE integer"
            ]
        );

        for sql in alone.iter().chain(&wrapped) {
            // Never a USING (spec D7): the server's assignment cast refuses what would not fit.
            assert!(!sql.contains("USING"), "{sql}");
            // The current defaults (`pg_get_expr` text, which depends on the session that
            // read it) are never written back.
            assert!(!sql.contains("nextval("), "{sql}");
            assert!(!sql.contains("'x'::character varying"), "{sql}");
        }
    }

    #[test]
    fn typed_fragments_are_written_byte_for_byte() {
        // What `ddl::fragment` checked is what runs: no trimming, no rewriting.
        let type_name = "numeric( 12 ,  2 )";
        let default = "'  \u{e9}\u{a0}  '::text";
        let narrow = "character  varying(20)";
        for fragment in [type_name, default, narrow] {
            assert!(fragment::check_type(PG, fragment).is_ok(), "{fragment}");
            assert!(fragment::check_default(PG, fragment).is_ok(), "{fragment}");
        }
        let ops = [
            alter(
                "price",
                ColumnPatch {
                    type_name: Some(type_name.into()),
                    default: expr(default),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    type_name: Some(narrow.into()),
                    ..ColumnPatch::default()
                },
            ),
            add(
                "x",
                type_name,
                false,
                ColumnDefault::Expression(default.into()),
            ),
        ];
        let sql = statements(&ops);
        assert_eq!(
            sql,
            [format!(
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"price\" DROP DEFAULT,\n  \
                 ALTER COLUMN \"price\" TYPE {type_name},\n  \
                 ALTER COLUMN \"price\" SET DEFAULT {default},\n  \
                 ALTER COLUMN \"note\" TYPE {narrow},\n  \
                 ADD COLUMN \"x\" {type_name} NOT NULL DEFAULT {default}"
            )]
        );
        // Each fragment appears as the exact bytes it was given.
        assert_eq!(sql[0].matches(type_name).count(), 2);
        assert_eq!(sql[0].matches(default).count(), 2);
    }

    #[test]
    fn nullability_and_default_in_one_alter_table() {
        let ops = [
            alter(
                "email",
                ColumnPatch {
                    nullable: Some(false),
                    default: expr("''"),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    default: Some(ColumnDefault::Null),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "name",
                ColumnPatch {
                    nullable: Some(true),
                    default: Some(ColumnDefault::None),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "price",
                ColumnPatch {
                    type_name: Some("numeric(14, 4)".into()),
                    nullable: Some(false),
                    ..ColumnPatch::default()
                },
            ),
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"name\" DROP NOT NULL,\n  \
              ALTER COLUMN \"name\" DROP DEFAULT,\n  \
              ALTER COLUMN \"email\" SET NOT NULL,\n  \
              ALTER COLUMN \"email\" SET DEFAULT '',\n  \
              ALTER COLUMN \"price\" TYPE numeric(14, 4),\n  \
              ALTER COLUMN \"price\" SET NOT NULL,\n  \
              ALTER COLUMN \"note\" SET DEFAULT NULL"
            ]
        );
    }

    #[test]
    fn drops_in_one_alter_without_cascade() {
        let ops = [
            AlterOp::DropColumn {
                name: "note".into(),
            },
            AlterOp::DropColumn {
                name: "price".into(),
            },
        ];
        let sql = statements(&ops);
        assert_eq!(
            sql,
            ["ALTER TABLE \"public\".\"t\" DROP COLUMN \"price\",\n  DROP COLUMN \"note\""]
        );
        assert!(!sql[0].contains("CASCADE"));
    }

    #[test]
    fn comment_set_and_cleared() {
        let comment = |name: &str, text: &str| {
            alter(
                name,
                ColumnPatch {
                    comment: Some(text.into()),
                    ..ColumnPatch::default()
                },
            )
        };
        let ops = [comment("note", ""), comment("email", "primary contact")];
        assert_eq!(
            statements(&ops),
            [
                "COMMENT ON COLUMN \"public\".\"t\".\"email\" IS 'primary contact'",
                "COMMENT ON COLUMN \"public\".\"t\".\"note\" IS NULL",
            ]
        );
    }

    #[test]
    fn index_create_and_drop_schema_qualified() {
        let mut info = table();
        info.object.schema = Some("sales".into());
        let ops = [
            add_index("t_email_name_key", &["email", "name"], true),
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            add_index("t_price_idx", &["price"], false),
        ];
        assert_eq!(
            statements_for(&info, &ops),
            [
                "DROP INDEX \"sales\".\"t_name_idx\"",
                "CREATE UNIQUE INDEX \"t_email_name_key\" ON \"sales\".\"t\" (\"email\", \"name\")",
                "CREATE INDEX \"t_price_idx\" ON \"sales\".\"t\" (\"price\")",
            ]
        );
    }

    #[test]
    fn constraint_index_dropped_as_constraint() {
        let ops = [
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            AlterOp::DropIndex {
                name: "t_email_key".into(),
            },
        ];
        assert_eq!(
            statements(&ops),
            [
                "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\"",
                "DROP INDEX \"public\".\"t_name_idx\"",
            ]
        );
    }

    #[test]
    fn table_rename_comes_last() {
        let ops = [
            AlterOp::RenameTable {
                name: "items".into(),
            },
            add("x", "integer", true, ColumnDefault::None),
            alter(
                "email",
                ColumnPatch {
                    comment: Some("e".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropIndex {
                name: "t_name_idx".into(),
            },
            add_index("t_x_idx", &["x"], false),
        ];
        assert_eq!(
            statements(&ops),
            [
                "DROP INDEX \"public\".\"t_name_idx\"",
                "ALTER TABLE \"public\".\"t\" ADD COLUMN \"x\" integer",
                "COMMENT ON COLUMN \"public\".\"t\".\"email\" IS 'e'",
                "CREATE INDEX \"t_x_idx\" ON \"public\".\"t\" (\"x\")",
                "ALTER TABLE \"public\".\"t\" RENAME TO \"items\"",
            ]
        );
    }

    #[test]
    fn order_does_not_depend_on_op_order() {
        let ops = vec![
            AlterOp::RenameTable {
                name: "items".into(),
            },
            add_index("t_label_idx", &["label"], false),
            alter(
                "price",
                ColumnPatch {
                    comment: Some("p".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropColumn {
                name: "note".into(),
            },
            add("qty", "integer", true, ColumnDefault::None),
            alter(
                "name",
                ColumnPatch {
                    name: Some("label".into()),
                    nullable: Some(true),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "email",
                ColumnPatch {
                    type_name: Some("varchar(320)".into()),
                    ..ColumnPatch::default()
                },
            ),
            AlterOp::DropIndex {
                name: "t_email_key".into(),
            },
        ];
        let expected = [
            "ALTER TABLE \"public\".\"t\" DROP CONSTRAINT \"t_email_key\"",
            "ALTER TABLE \"public\".\"t\" DROP COLUMN \"note\"",
            "ALTER TABLE \"public\".\"t\" RENAME COLUMN \"name\" TO \"label\"",
            "ALTER TABLE \"public\".\"t\" ALTER COLUMN \"label\" DROP NOT NULL,\n  \
             ALTER COLUMN \"email\" TYPE varchar(320),\n  \
             ADD COLUMN \"qty\" integer",
            "COMMENT ON COLUMN \"public\".\"t\".\"price\" IS 'p'",
            "CREATE INDEX \"t_label_idx\" ON \"public\".\"t\" (\"label\")",
            "ALTER TABLE \"public\".\"t\" RENAME TO \"items\"",
        ];
        let reference = plan(&table(), &ctx(), &ops).expect("plan");
        assert_eq!(reference.statements, expected);

        let mut reversed = ops.clone();
        reversed.reverse();
        let mut rotated = ops.clone();
        rotated.rotate_left(3);
        for permutation in [reversed, rotated] {
            assert_eq!(
                plan(&table(), &ctx(), &permutation).expect("plan"),
                reference
            );
        }
    }

    #[test]
    fn identifiers_and_literals_are_quoted() {
        let mut info = table();
        info.object = ObjectRef {
            schema: Some("my\"schema".into()),
            name: "we\"ird".into(),
        };
        info.columns.push(column("we\"ird", "text", true, None));
        info.indexes.push(index(
            "old\"idx",
            &["we\"ird"],
            false,
            "CREATE INDEX \"old\"\"idx\" ON \"my\"\"schema\".\"we\"\"ird\" USING btree (\"we\"\"ird\")",
        ));
        let ops = [
            alter(
                "we\"ird",
                ColumnPatch {
                    name: Some("new\"name".into()),
                    comment: Some("it's \\ ok".into()),
                    ..ColumnPatch::default()
                },
            ),
            alter(
                "note",
                ColumnPatch {
                    comment: Some("it's".into()),
                    ..ColumnPatch::default()
                },
            ),
            add_index("i\"x", &["new\"name"], false),
            AlterOp::DropIndex {
                name: "old\"idx".into(),
            },
            AlterOp::RenameTable {
                name: "t\"2".into(),
            },
        ];
        assert_eq!(
            statements_for(&info, &ops),
            [
                "DROP INDEX \"my\"\"schema\".\"old\"\"idx\"",
                "ALTER TABLE \"my\"\"schema\".\"we\"\"ird\" RENAME COLUMN \"we\"\"ird\" TO \"new\"\"name\"",
                "COMMENT ON COLUMN \"my\"\"schema\".\"we\"\"ird\".\"note\" IS 'it''s'",
                "COMMENT ON COLUMN \"my\"\"schema\".\"we\"\"ird\".\"new\"\"name\" IS E'it''s \\\\ ok'",
                "CREATE INDEX \"i\"\"x\" ON \"my\"\"schema\".\"we\"\"ird\" (\"new\"\"name\")",
                "ALTER TABLE \"my\"\"schema\".\"we\"\"ird\" RENAME TO \"t\"\"2\"",
            ]
        );
    }

    #[test]
    fn dropped_column_indexes_are_noted() {
        let mut info = table();
        info.columns.push(column("Mixed", "text", true, None));
        info.indexes.extend([
            index(
                "t_fn_idx",
                &["public.email(name)"],
                false,
                "CREATE INDEX t_fn_idx ON public.t USING btree (public.email(name))",
            ),
            index(
                "t_lower_email_idx",
                &["lower(email)"],
                false,
                "CREATE INDEX t_lower_email_idx ON public.t USING btree (lower(email))",
            ),
            index(
                "t_mixed_idx",
                &["Mixed"],
                false,
                "CREATE INDEX t_mixed_idx ON public.t USING btree (\"Mixed\" DESC NULLS LAST)",
            ),
            index(
                "t_name_email_idx",
                &["name", "email"],
                false,
                "CREATE INDEX t_name_email_idx ON public.t USING btree (name, email)",
            ),
            index(
                "t_price_cast_idx",
                &["((price)::email)"],
                false,
                "CREATE INDEX t_price_cast_idx ON public.t USING btree (((price)::email))",
            ),
            index(
                "t_price_incl_idx",
                &["price"],
                false,
                "CREATE INDEX t_price_incl_idx ON public.t USING btree (price) INCLUDE (email)",
            ),
            index(
                "t_note_partial_idx",
                &["price"],
                false,
                "CREATE INDEX t_note_partial_idx ON public.t USING btree (price) \
                 WHERE (note <> 'email'::text)",
            ),
            index(
                "t_price_partial_idx",
                &["price"],
                false,
                "CREATE INDEX t_price_partial_idx ON public.t USING btree (price) \
                 WHERE (email IS NOT NULL)",
            ),
            index(
                "t_types_idx",
                &[
                    "((name)::character varying)",
                    "((name)::timestamp with time zone)",
                ],
                false,
                "CREATE INDEX t_types_idx ON public.t USING btree \
                 (((name)::character varying), ((name)::timestamp with time zone))",
            ),
            index(
                "t_ops_idx",
                &["name", "lower((name)::text)"],
                false,
                "CREATE INDEX t_ops_idx ON public.t USING btree \
                 (name varchar_pattern_ops, lower((name)::text) text_pattern_ops DESC)",
            ),
        ]);
        for name in [
            "spare",
            "varying",
            "time",
            "zone",
            "varchar_pattern_ops",
            "text_pattern_ops",
        ] {
            info.columns.push(column(name, "text", true, None));
        }
        let notes = |ops: &[AlterOp]| plan(&info, &ctx(), ops).expect("plan").notes;
        let drop_email = AlterOp::DropColumn {
            name: "email".into(),
        };

        // Key, expression, INCLUDE and predicate uses; not a function, a type or a string
        // of the same name.
        assert_eq!(
            notes(std::slice::from_ref(&drop_email)),
            [DdlNote::IndexesAffected {
                names: vec![
                    "t_email_key".into(),
                    "t_lower_email_idx".into(),
                    "t_name_email_idx".into(),
                    "t_price_incl_idx".into(),
                    "t_price_partial_idx".into(),
                ],
            }]
        );
        // An index dropped by the commit itself is not noted again.
        assert_eq!(
            notes(&[
                drop_email.clone(),
                AlterOp::DropIndex {
                    name: "t_email_key".into(),
                },
                AlterOp::DropIndex {
                    name: "t_name_email_idx".into(),
                },
            ]),
            [DdlNote::IndexesAffected {
                names: vec![
                    "t_lower_email_idx".into(),
                    "t_price_incl_idx".into(),
                    "t_price_partial_idx".into(),
                ],
            }]
        );
        // A quoted column name, among keywords of the definition.
        assert_eq!(
            notes(&[AlterOp::DropColumn {
                name: "Mixed".into(),
            }]),
            [DdlNote::IndexesAffected {
                names: vec!["t_mixed_idx".into()],
            }]
        );
        // A predicate use alone.
        assert_eq!(
            notes(&[AlterOp::DropColumn {
                name: "note".into(),
            }]),
            [DdlNote::IndexesAffected {
                names: vec!["t_note_partial_idx".into()],
            }]
        );
        // No index uses the column, or no column dropped: no note. The words of a type
        // after `::` and the operator classes are not columns.
        for name in [
            "spare",
            "varying",
            "time",
            "zone",
            "varchar_pattern_ops",
            "text_pattern_ops",
        ] {
            assert!(
                notes(&[AlterOp::DropColumn { name: name.into() }]).is_empty(),
                "{name}"
            );
        }
        assert!(
            notes(&[alter(
                "email",
                ColumnPatch {
                    name: Some("mail".into()),
                    ..ColumnPatch::default()
                },
            )])
            .is_empty()
        );
    }

    /// `DROP COLUMN` (without `CASCADE`) drops the table's foreign keys and CHECK
    /// constraints that use the column: noted, after the indexes, foreign keys first.
    #[test]
    fn dropped_column_constraints_are_noted() {
        use crate::driver::meta::ForeignKeyInfo;
        let mut info = table();
        info.columns.push(column("owner_id", "integer", true, None));
        info.foreign_keys = vec![
            ForeignKeyInfo {
                name: "t_owner_fkey".into(),
                columns: vec!["owner_id".into()],
                ref_schema: Some("public".into()),
                ref_table: "owners".into(),
                ref_columns: vec!["id".into()],
                on_update: "NO ACTION".into(),
                on_delete: "NO ACTION".into(),
            },
            ForeignKeyInfo {
                name: "t_pair_fkey".into(),
                columns: vec!["name".into(), "email".into()],
                ref_schema: Some("public".into()),
                ref_table: "pairs".into(),
                ref_columns: vec!["a".into(), "b".into()],
                on_update: "NO ACTION".into(),
                on_delete: "CASCADE".into(),
            },
        ];
        let ctx = PgContext {
            checks: vec![
                PgCheck {
                    name: "t_price_check".into(),
                    columns: vec!["price".into()],
                },
                PgCheck {
                    name: "t_price_owner_check".into(),
                    columns: vec!["price".into(), "owner_id".into()],
                },
            ],
            ..ctx()
        };
        let notes = |ops: &[AlterOp]| plan(&info, &ctx, ops).expect("plan").notes;
        let drop = |name: &str| AlterOp::DropColumn { name: name.into() };
        assert_eq!(
            notes(&[drop("owner_id")]),
            [DdlNote::ConstraintsAffected {
                names: vec!["t_owner_fkey".into(), "t_price_owner_check".into()],
            }]
        );
        // One column of a two-column key drops the whole key.
        assert_eq!(
            notes(&[drop("email")]),
            [
                DdlNote::IndexesAffected {
                    names: vec!["t_email_key".into()],
                },
                DdlNote::ConstraintsAffected {
                    names: vec!["t_pair_fkey".into()],
                },
            ]
        );
        // Two dropped columns: each constraint once.
        assert_eq!(
            notes(&[drop("price"), drop("owner_id")]),
            [DdlNote::ConstraintsAffected {
                names: vec![
                    "t_owner_fkey".into(),
                    "t_price_check".into(),
                    "t_price_owner_check".into(),
                ],
            }]
        );
        // Renamed or retyped, a column keeps its constraints.
        let retype = alter(
            "owner_id",
            ColumnPatch {
                name: Some("holder_id".into()),
                type_name: Some("bigint".into()),
                ..ColumnPatch::default()
            },
        );
        assert!(notes(&[retype]).is_empty());
    }

    /// A serial column's sequence keeps its type when the column's changes (an identity's
    /// follows it, and owns no `deptype = 'a'` sequence): noted under the final name.
    #[test]
    fn serial_type_change_notes_the_sequence_type() {
        let ctx = PgContext {
            owned_sequences: vec![PgOwnedSequence {
                column: "id".into(),
                sequence: "t_id_seq".into(),
                type_name: "integer".into(),
            }],
            ..ctx()
        };
        let notes = |ops: &[AlterOp]| plan(&table(), &ctx, ops).expect("plan").notes;
        let retype = |name: Option<&str>| {
            alter(
                "id",
                ColumnPatch {
                    name: name.map(Into::into),
                    type_name: Some("bigint".into()),
                    ..ColumnPatch::default()
                },
            )
        };
        let kept = |column: &str| DdlNote::SequenceTypeKept {
            column: column.into(),
            sequence: "t_id_seq".into(),
            type_name: "integer".into(),
        };
        assert_eq!(notes(&[retype(None)]), [kept("id")]);
        assert_eq!(notes(&[retype(Some("key"))]), [kept("key")]);
        // No type change, or another column: nothing to say.
        let comment = alter(
            "id",
            ColumnPatch {
                comment: Some("key".into()),
                ..ColumnPatch::default()
            },
        );
        assert!(notes(&[comment]).is_empty());
        let other = alter(
            "price",
            ColumnPatch {
                type_name: Some("numeric(14,2)".into()),
                ..ColumnPatch::default()
            },
        );
        assert!(notes(&[other]).is_empty());
    }
}
