//! MySQL / MariaDB ALTER generation (spec §4). DDL is not transactional there (each
//! statement commits on its own), so a commit is exactly one `ALTER TABLE` carrying every
//! clause: a single statement fails or succeeds as a whole. `MODIFY` / `CHANGE` replace the
//! whole column definition, so they restate it from `information_schema.COLUMNS` read at
//! commit time ([`MyColumnDef`]): an attribute left out would be lost, so a column with an
//! attribute the generator cannot restate is refused instead.
//!
//! Text written into the statement: identifiers through `sql::quote_ident`, comments and
//! literal defaults through `sql::quote_literal` with the session's mode, and the typed type
//! and default (validated by `ddl::fragment` as one expression) spliced **verbatim**: never
//! trimmed or rewritten between validation and SQL, since `int --\u{A0}` (two minus signs
//! for MySQL) would become a `-- ` comment once trimmed. [`plan`] checks the result with
//! the driver's own statement splitter (`has_multiple_statements`) as a last guard.
//!
//! Atomicity: InnoDB applies an `ALTER TABLE` atomically from MySQL 8.0 / MariaDB 10.6, and
//! a failing `ALTER` leaves the table as it was on older servers too (the copy is dropped).
//! Non-transactional engines (MyISAM, Aria) give no crash guarantee: a server crash in the
//! middle of the copy can leave a partial result, as with any other client.

use super::{
    AlterOp, ColumnDefault, ColumnPatch, DdlNote, DdlPlan, LockWaits, NewColumn, NewIndex,
    RewriteReason, shown,
};
use crate::driver::meta::TableInfo;
use crate::driver::mysql::{Modes, has_multiple_statements};
use crate::driver::sql::{qualified, quote_ident, quote_literal};
use crate::driver::{Dialect, ObjectRef};
use crate::error::{AppError, AppResult, ErrorKind};

/// What the MySQL / MariaDB generator needs beyond `TableInfo`, read by
/// `Session::ddl_context`. `Default` is a stock server (backslash escapes and strict mode
/// on), for tests: `ddl_context` never falls back to it (see `backslash_escapes`).
#[derive(Debug, Clone, PartialEq)]
pub struct MyContext {
    /// The server is MariaDB (from `server_version()`): JSON columns are `longtext` with a
    /// check, and `RENAME COLUMN` exists from 10.5.2.
    pub mariadb: bool,
    /// `(major, minor, patch)` of `server_version()` (`8.4.3`, `11.4.4-MariaDB-…`): a rename
    /// alone is `RENAME COLUMN` from MySQL 8.0.0 / MariaDB 10.5.2, else `CHANGE COLUMN`.
    pub version: (u32, u32, u32),
    /// The sql_mode of the connection that runs the `ALTER` lacks `NO_BACKSLASH_ESCAPES`:
    /// `\` is an escape in string literals, so `sql::quote_literal` doubles it. A wrong value
    /// either changes a restated default (`\` doubled where it is plain) or lets `x\'` close
    /// a literal early (an injection), so `ddl_context` / `apply_ddl` (Task 9) MUST:
    /// - read the sql_mode under the same connection lock that runs the `ALTER`, or read it
    ///   again there and refuse when it differs from the one the plan was written for;
    /// - refuse when the modes are unknown (`modes_unknown` in `driver/mysql.rs`): never
    ///   fall back to `true` or `false`;
    /// - refuse MariaDB's `MSSQL` sql_mode, where `[…]` quotes an identifier: a type `int[`
    ///   and a comment `']; DROP …'` would read as one identifier, then a second statement;
    /// - pass the `ALTER` through the driver's `refusal()` guard (non-UTF-8 client character
    ///   set → ASCII only, dollar quotes, more than one statement) before sending it.
    pub backslash_escapes: bool,
    /// The session's sql_mode has `STRICT_TRANS_TABLES` or `STRICT_ALL_TABLES`; without it a
    /// type or nullability change may truncate values silently (note `NotStrictSqlMode`).
    pub strict: bool,
    /// The session's whole `sql_mode` and `character_set_client` when the context was read,
    /// which `backslash_escapes` and `strict` come from. Not read by the generator:
    /// `apply_ddl` reads both again under the lock that runs the `ALTER` and refuses when
    /// either differs. Other flags change what the statement means too (`ANSI_QUOTES` makes
    /// a typed `"x"` a column name, `PIPES_AS_CONCAT`, MariaDB's `EMPTY_STRING_IS_NULL`…),
    /// so the whole text is compared, not the two flags.
    pub sql_mode: String,
    /// See `sql_mode`; all three are UTF-8 (`utf8mb4`, `utf8mb3`, `utf8`) or the context is
    /// refused: the catalog text read for the plan would be converted otherwise.
    pub client_charset: String,
    /// `character_set_connection`, see `client_charset`.
    pub connection_charset: String,
    /// `character_set_results` (`None`: NULL, no conversion), see `client_charset`.
    pub results_charset: Option<String>,
    /// One definition per column of the table, in table order: what a `MODIFY` / `CHANGE`
    /// must restate so that nothing is lost.
    pub columns: Vec<MyColumnDef>,
}

impl Default for MyContext {
    /// A stock server: backslash escapes on, strict mode on, version unknown.
    fn default() -> Self {
        Self {
            mariadb: false,
            version: (0, 0, 0),
            backslash_escapes: true,
            strict: true,
            sql_mode: "STRICT_TRANS_TABLES".into(),
            client_charset: "utf8mb4".into(),
            connection_charset: "utf8mb4".into(),
            results_charset: Some("utf8mb4".into()),
            columns: Vec::new(),
        }
    }
}

/// One column as `information_schema.COLUMNS` describes it, read at commit time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MyColumnDef {
    /// `COLUMN_NAME`.
    pub name: String,
    /// `COLUMN_TYPE` as is: length, `unsigned`, `zerofill`, enum values (`int(10) unsigned`),
    /// MariaDB's `/*M!100301 COMPRESSED*/` when the server writes it there.
    pub column_type: String,
    /// `IS_NULLABLE = 'YES'`.
    pub nullable: bool,
    /// The default from `COLUMN_DEFAULT`; `None` without a default, and for the implicit
    /// `DEFAULT NULL` of a nullable column (a `MODIFY` that says nothing restates it).
    ///
    /// A literal (`default_is_expression == false`) is the value itself, unquoted and
    /// unescaped (`a\b` for the string a\b), and is **always** quoted, with
    /// `sql::quote_literal(Dialect::MySql, raw, ctx.backslash_escapes)`: the session's real
    /// mode. Never the catalog's pre-escaped text: `ColumnInfo.default` (`normalize_default`
    /// always doubles `\`) or MariaDB's quoted `COLUMN_DEFAULT` (`'a\\b'`), which
    /// [`unquote_mariadb_default`] reads; else `\` would be doubled under
    /// `NO_BACKSLASH_ESCAPES` and the default would change. Proved by
    /// `literals_follow_backslash_escapes` here and Task 9's `backslashes_under_both_sql_modes`.
    ///
    /// An expression (`default_is_expression`) is SQL the server parses again, restated
    /// verbatim: `uuid()`, `CURRENT_TIMESTAMP(3)`, MariaDB's `current_timestamp()`, `NULL`
    /// for MariaDB's explicit `DEFAULT NULL`, and every form a server reports without quotes:
    /// MySQL's BIT default `b'101'`, MariaDB's numbers (`0`, `-1.5`), a hex `0x…` if a server
    /// reports one. A literal never goes there: MariaDB's `'0x41'` default on a VARBINARY is
    /// the 4-character text, and restated bare it would become the single byte `A`.
    ///
    /// Per server (`driver/mysql/structure.rs`, `catalog_default`): MariaDB `COLUMN_DEFAULT`
    /// SQL NULL → `None`; `NULL` → `None` (MariaDB writes it for every nullable column
    /// without a default; restated, a change to NOT NULL would fail); a quoted literal →
    /// [`unquote_mariadb_default`] (literal); anything else → expression. MySQL SQL NULL →
    /// `None`; `EXTRA` with `DEFAULT_GENERATED` → expression (MySQL escapes it: `\\` and
    /// `\'` read back to `\` and `'`, any other escape refuses the `MODIFY`); a BIT column's
    /// `b'…'` → expression; a BINARY / VARBINARY column's `0x…` (how MySQL 8 reports their
    /// defaults) → expression; anything else → literal, raw (a number is then restated
    /// `'0'`, the form of MySQL's own `SHOW CREATE TABLE`).
    pub default: Option<String>,
    /// `default` is an expression (see `default`): restated `DEFAULT (expr)`, except the
    /// `CURRENT_TIMESTAMP` family, `NULL`, numbers, `b'…'` and `0x…`, restated bare.
    pub default_is_expression: bool,
    /// The `ON UPDATE` expression of `EXTRA` (`CURRENT_TIMESTAMP(3)`): restated as is when it
    /// is of the `CURRENT_TIMESTAMP` family, else the `MODIFY` is refused.
    pub on_update: Option<String>,
    /// `EXTRA` has `auto_increment`.
    pub auto_increment: bool,
    /// `EXTRA` has `INVISIBLE`.
    pub invisible: bool,
    /// `CHARACTER_SET_NAME` (text columns): restated while the type stays textual. The
    /// driver keeps it only when `SHOW CREATE TABLE` prints it: MySQL 8 records a character
    /// set given explicitly, so restating the table's default would print it from then on.
    pub charset: Option<String>,
    /// `COLLATION_NAME` (text columns): restated while the type stays textual; kept by the
    /// driver only when `SHOW CREATE TABLE` prints it, like `charset`.
    pub collation: Option<String>,
    /// `COLUMN_COMMENT` (`""`: none), raw: quoted with the session's mode like a literal.
    pub comment: String,
    /// A generated column (`VIRTUAL` / `STORED GENERATED`, `GENERATION_EXPRESSION`): its
    /// definition cannot be restated yet, so `MODIFY` is refused (rename and drop allowed).
    pub generated: bool,
    /// The spatial reference of a geometry column: MySQL ≥ 8.0's `SRS_ID`, MariaDB's
    /// `REF_SYSTEM_ID` (`information_schema.GEOMETRY_COLUMNS.SRID`, or the column's
    /// `SHOW CREATE TABLE` line). `MODIFY` refused, like `generated`.
    pub srid: Option<u32>,
    /// MariaDB JSON column: a `longtext` with a **column-level** `CHECK (json_valid(col))`
    /// (`information_schema.CHECK_CONSTRAINTS`, `LEVEL = 'Column'`, the column's name as
    /// constraint name); the check is restated by a `MODIFY`. A table-level check on the
    /// same expression does not count (a `MODIFY` keeps it): leave this `false` then.
    pub json_check: bool,
    /// An attribute that a `MODIFY` / `CHANGE` would drop because the generator cannot
    /// restate it yet, named for the refusal (`"a CHECK constraint"`): a MariaDB column-level
    /// `CHECK` other than the JSON one (`a int CHECK (a > 0)`), `COLUMN_FORMAT`, `STORAGE`,
    /// a `COMPRESSED` that `COLUMN_TYPE` does not show. `MODIFY` / `CHANGE` are refused, like
    /// `generated`; a rename alone (`RENAME COLUMN`) and a drop are allowed.
    pub unsupported_attribute: Option<String>,
}

const MY: Dialect = Dialect::MySql;

/// Between two clauses of the `ALTER TABLE`.
const CLAUSE_SEPARATOR: &str = ",\n  ";

/// Types with a character set and a collation (`long` too, see [`is_text`]).
const TEXT_TYPES: [&str; 10] = [
    "char",
    "character",
    "varchar",
    "varcharacter",
    "tinytext",
    "text",
    "mediumtext",
    "longtext",
    "enum",
    "set",
];

/// The one `ALTER TABLE` that applies `ops` (already validated) to `info`. Its clauses come
/// in this order whatever the order of `ops`: `DROP INDEX`, `DROP COLUMN`, `CHANGE` /
/// `MODIFY` / `RENAME COLUMN` (existing indexes and columns in table order), `ADD COLUMN`,
/// `ADD [UNIQUE] INDEX` (in the order of `ops`), `RENAME TO` the same database. Not
/// transactional; notes `NotStrictSqlMode` (a type or nullability changes while the
/// sql_mode is not strict) and `IndexesAffected` (indexes holding a dropped column).
/// `Invalid` when the statement would not read as exactly one statement (a last guard:
/// validated fragments and quoted texts never get there).
pub fn plan(info: &TableInfo, ctx: &MyContext, ops: &[AlterOp]) -> AppResult<DdlPlan> {
    if ops.is_empty() {
        return Err(AppError::new(ErrorKind::Invalid, "nothing to change"));
    }
    let column_at = |name: &str| {
        ctx.columns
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
    let mut drop_indexes: Vec<(usize, &str)> = Vec::new();
    let mut drop_columns: Vec<(usize, &str)> = Vec::new();
    let mut alter_columns: Vec<(usize, String)> = Vec::new();
    let mut add_columns = Vec::new();
    let mut add_indexes = Vec::new();
    let mut rename_table = Vec::new();
    let mut retyped = false;
    // (table position, final name) of the columns whose type / nullability change.
    let mut type_changes: Vec<(usize, String)> = Vec::new();
    let mut null_changes: Vec<(usize, String)> = Vec::new();
    for (i, op) in ops.iter().enumerate() {
        match op {
            AlterOp::DropIndex { name } => drop_indexes.push((index_at(name), name.as_str())),
            AlterOp::DropColumn { name } => drop_columns.push((column_at(name), name.as_str())),
            AlterOp::AlterColumn { name, patch } => {
                let def = ctx
                    .columns
                    .iter()
                    .find(|c| c.name == *name)
                    .ok_or_else(|| change_error(i, format!("unknown column {}", shown(name))))?;
                let clause =
                    alter_column(def, patch, ctx).map_err(|e| change_error(i, e.message))?;
                alter_columns.push((column_at(name), clause));
                retyped |= patch.type_name.is_some() || patch.nullable.is_some();
                let shown_as = patch.name.clone().unwrap_or_else(|| name.clone());
                if patch.type_name.is_some() {
                    type_changes.push((column_at(name), shown_as.clone()));
                }
                if patch.nullable.is_some() {
                    null_changes.push((column_at(name), shown_as));
                }
            }
            AlterOp::AddColumn { column } => add_columns.push(format!(
                "ADD COLUMN {} {}",
                ident(&column.name),
                new_column_definition(column, ctx)
            )),
            AlterOp::AddIndex { index } => add_indexes.push(add_index(index)),
            AlterOp::RenameTable { name } => {
                // Qualified: unqualified, RENAME TO would move the table to the current database.
                let target = ObjectRef {
                    schema: info.object.schema.clone(),
                    name: name.clone(),
                };
                rename_table.push(format!("RENAME TO {}", qualified(MY, &target)));
            }
        }
    }
    drop_indexes.sort_by_key(|(at, _)| *at);
    drop_columns.sort_by_key(|(at, _)| *at);
    alter_columns.sort_by_key(|(at, _)| *at);

    let mut notes = Vec::new();
    if retyped && !ctx.strict {
        notes.push(DdlNote::NotStrictSqlMode);
    }
    // The server removes a dropped column from its indexes (and an index left empty).
    let affected: Vec<String> = info
        .indexes
        .iter()
        .filter(|ix| !drop_indexes.iter().any(|(_, d)| same_name(d, &ix.name)))
        .filter(|ix| {
            ix.columns
                .iter()
                .any(|c| drop_columns.iter().any(|(_, d)| same_name(d, c)))
        })
        .map(|ix| ix.name.clone())
        .collect();
    if !affected.is_empty() {
        notes.push(DdlNote::IndexesAffected { names: affected });
    }
    type_changes.sort_by_key(|(at, _)| *at);
    null_changes.sort_by_key(|(at, _)| *at);
    let names = |v: &[(usize, String)]| v.iter().map(|(_, n)| n.clone()).collect::<Vec<_>>();
    let mut long = Vec::new();
    if !type_changes.is_empty() {
        long.push((RewriteReason::TypeChange, names(&type_changes)));
    }
    if !null_changes.is_empty() {
        long.push((RewriteReason::Nullability, names(&null_changes)));
    }
    if !drop_columns.is_empty() && !instant_drop_column(ctx) {
        let dropped = drop_columns.iter().map(|(_, n)| n.to_string()).collect();
        long.push((RewriteReason::DropColumn, dropped));
    }
    if !add_indexes.is_empty() {
        let built = ops
            .iter()
            .filter_map(|op| match op {
                AlterOp::AddIndex { index } => Some(index.name.clone()),
                _ => None,
            })
            .collect();
        long.push((RewriteReason::IndexBuild, built));
    }
    if !type_changes.is_empty() && !copy_without_lock(ctx) {
        notes.push(DdlNote::TableLocked {
            waits: LockWaits::Writes,
        });
    }
    notes.extend(
        long.into_iter()
            .map(|(reason, names)| DdlNote::TableRewrite { reason, names }),
    );

    let clauses: Vec<String> = drop_indexes
        .iter()
        .map(|(_, name)| format!("DROP INDEX {}", ident(name)))
        .chain(
            drop_columns
                .iter()
                .map(|(_, name)| format!("DROP COLUMN {}", ident(name))),
        )
        .chain(alter_columns.into_iter().map(|(_, clause)| clause))
        .chain(add_columns)
        .chain(add_indexes)
        .chain(rename_table)
        .collect();
    let statement = format!(
        "ALTER TABLE {} {}",
        qualified(MY, &info.object),
        clauses.join(CLAUSE_SEPARATOR)
    );
    if !reads_as_one_statement(&statement, ctx) {
        return Err(AppError::new(
            ErrorKind::Invalid,
            "the ALTER TABLE would not read as one statement",
        ));
    }
    Ok(DdlPlan {
        statements: vec![statement],
        transactional: false,
        notes,
        rebuild: false,
    })
}

/// The `ALTER` names no `ALGORITHM` / `LOCK` (`driver/mysql/structure.rs`): the server
/// takes the most concurrent algorithm and the least restrictive lock it supports for the
/// operation. What the preview says from that (`DdlNote::TableRewrite`, `TableLocked`): a
/// type change copies the table (InnoDB cannot change a type in place), and the copy keeps
/// writers waiting (`LOCK=SHARED`) except on MariaDB 11.2 and later, where a copy runs with
/// `LOCK=NONE` by default; a nullability change rebuilds it; a dropped column rebuilds it
/// unless the server drops columns instantly ([`instant_drop_column`]); an index build reads
/// it whole (writers go on). Said as "may": another engine than InnoDB, or a server's
/// `alter_algorithm` / `old_mode`, changes what happens, and the context does not hold them.
fn copy_without_lock(ctx: &MyContext) -> bool {
    ctx.mariadb && ctx.version >= (11, 2, 0)
}

/// The server drops a column without rebuilding the table (`ALGORITHM=INSTANT`): MariaDB
/// from 10.4. MySQL 8 drops columns instantly too, but only up to a number of row versions
/// per table, past which it rebuilds: still noted ("may").
fn instant_drop_column(ctx: &MyContext) -> bool {
    ctx.mariadb && ctx.version >= (10, 4, 0)
}

/// The full definition of `def` after `patch` (the text after the column name of a
/// `MODIFY` / `CHANGE`): `<type> [CHARACTER SET x] [COLLATE y] {NULL | NOT NULL}
/// [DEFAULT …] [ON UPDATE …] [AUTO_INCREMENT] [INVISIBLE] [COMMENT '…'] [CHECK (…)]`, each
/// attribute from the patch, else from `def`.
///
/// - `CHARACTER SET` / `COLLATE` of `def` only while the type stays textual (`char`,
///   `varchar`, `*text`, `enum`, `set`), and not when a typed type names its own.
/// - The default: a typed one verbatim; an existing literal always quoted with the session's
///   mode (`ctx.backslash_escapes`); an existing expression in parentheses, except the
///   `CURRENT_TIMESTAMP` family, `NULL`, numbers and bit / hex literals.
/// - The typed type verbatim, as validated (never trimmed).
/// - MariaDB JSON (`json_check`): `longtext` and `CHECK (json_valid(col))` under the final
///   name, unless another type than `json` is typed.
///
/// `Invalid` for a generated column, one with an SRID, an `unsupported_attribute` or an
/// `ON UPDATE` outside the `CURRENT_TIMESTAMP` family (step 1 cannot restate them); when a
/// restated literal default or comment holds a NUL character; and under
/// `NO_BACKSLASH_ESCAPES` when catalog text restated as is (the type, an expression default,
/// `ON UPDATE`) holds a `\`: the server writes it doubled whatever the mode, so the type or
/// the default would change.
pub fn column_definition(
    def: &MyColumnDef,
    patch: &ColumnPatch,
    ctx: &MyContext,
) -> AppResult<String> {
    if def.generated {
        return Err(invalid(format!(
            "generated column {} cannot be modified yet",
            shown(&def.name)
        )));
    }
    if def.srid.is_some() {
        return Err(invalid(format!(
            "column {} has an SRID and cannot be modified yet",
            shown(&def.name)
        )));
    }
    if let Some(attribute) = &def.unsupported_attribute {
        return Err(invalid(format!(
            "column {} has {attribute} and cannot be modified yet",
            shown(&def.name)
        )));
    }
    if def
        .on_update
        .as_deref()
        .is_some_and(|e| !is_current_timestamp(e))
    {
        return Err(invalid(format!(
            "column {} has an ON UPDATE clause that cannot be restated yet",
            shown(&def.name)
        )));
    }
    let restated_literal = def
        .default
        .as_deref()
        .filter(|_| patch.default.is_none() && !def.default_is_expression);
    let restated_comment = patch.comment.is_none().then_some(def.comment.as_str());
    if [restated_literal, restated_comment]
        .into_iter()
        .flatten()
        .any(|t| t.contains('\0'))
    {
        return Err(invalid(format!(
            "column {} has a NUL character in its default or comment, which cannot be \
             restated yet",
            shown(&def.name)
        )));
    }
    // Spliced verbatim, as validated: trimming could turn `int --\u{A0}` into a comment.
    let typed = patch.type_name.as_deref();
    let json = def.json_check && typed.is_none_or(|t| t.eq_ignore_ascii_case("json"));
    let old_type = if def.json_check {
        "longtext"
    } else {
        def.column_type.as_str()
    };
    let ty = match typed {
        Some(_) if json => "longtext",
        Some(t) => t,
        None => old_type,
    };
    if !ctx.backslash_escapes {
        let restated_expression = def
            .default
            .as_deref()
            .filter(|_| patch.default.is_none() && def.default_is_expression);
        let catalog = [
            typed.is_none().then_some(ty),
            restated_expression,
            def.on_update.as_deref(),
        ];
        if catalog.into_iter().flatten().any(|t| t.contains('\\')) {
            return Err(invalid(format!(
                "column {} has a backslash in its type or default, which cannot be restated \
                 under NO_BACKSLASH_ESCAPES yet",
                shown(&def.name)
            )));
        }
    }

    let mut out = ty.to_string();
    if is_text(old_type) && is_text(ty) && !names_its_charset(ty, ctx.backslash_escapes) {
        if let Some(charset) = &def.charset {
            out.push_str(" CHARACTER SET ");
            out.push_str(&bare_name(charset));
        }
        if let Some(collation) = &def.collation {
            out.push_str(" COLLATE ");
            out.push_str(&bare_name(collation));
        }
    }
    push_nullability(&mut out, patch.nullable.unwrap_or(def.nullable));
    let default = match &patch.default {
        Some(typed) => typed_default(typed),
        None => restated_default(def, ctx),
    };
    if let Some(default) = default {
        out.push(' ');
        out.push_str(&default);
    }
    if let Some(on_update) = &def.on_update {
        out.push_str(" ON UPDATE ");
        out.push_str(on_update);
    }
    if def.auto_increment {
        out.push_str(" AUTO_INCREMENT");
    }
    if def.invisible {
        out.push_str(" INVISIBLE");
    }
    push_comment(
        &mut out,
        patch.comment.as_deref().unwrap_or(&def.comment),
        ctx,
    );
    if json {
        let name = patch.name.as_deref().unwrap_or(&def.name);
        out.push_str(&format!(" CHECK (json_valid({}))", ident(name)));
    }
    Ok(out)
}

/// The definition of a column to add: `<type> {NULL | NOT NULL} [DEFAULT …] [COMMENT '…']`,
/// type and default as typed, the comment quoted with the session's mode.
pub fn new_column_definition(col: &NewColumn, ctx: &MyContext) -> String {
    let mut out = col.type_name.clone();
    push_nullability(&mut out, col.nullable);
    if let Some(default) = typed_default(&col.default) {
        out.push(' ');
        out.push_str(&default);
    }
    push_comment(&mut out, col.comment.as_deref().unwrap_or(""), ctx);
    out
}

/// The value of the string literal MariaDB writes in `information_schema.COLUMNS.
/// COLUMN_DEFAULT` (`'it''s'`, `'a\\b'`), for a literal [`MyColumnDef::default`]; `None`
/// when `raw` is not exactly one such literal (a number, the word `NULL`, a function call,
/// an introducer `_utf8mb4'x'`…), which is then an expression. Read the way the server reads
/// it back with backslash escapes on: `''` and `\'` are `'`, `\"` is `"`, `\\` is `\`, `\0`
/// NUL, `\n`, `\r`, `\t`, `\b` (backspace), `\Z` (Ctrl+Z); `\%` and `\_` keep their
/// backslash; any other `\x` is `x`. The quoted `'NULL'` is the 4-letter text, not
/// `DEFAULT NULL` (written `NULL`, unquoted), and SQL NULL (no default) never gets here.
pub fn unquote_mariadb_default(raw: &str) -> Option<String> {
    let mut chars = raw.strip_prefix('\'')?.chars();
    let mut out = String::new();
    loop {
        match chars.next()? {
            '\'' => match chars.next() {
                None => return Some(out),
                Some('\'') => out.push('\''),
                // Text after the closing quote: not one literal.
                Some(_) => return None,
            },
            '\\' => match chars.next()? {
                '0' => out.push('\0'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'Z' => out.push('\u{1a}'),
                e @ ('%' | '_') => {
                    out.push('\\');
                    out.push(e);
                }
                e => out.push(e),
            },
            c => out.push(c),
        }
    }
}

/// `RENAME COLUMN` for a rename alone on a server that has it (the definition is not
/// rewritten), else `CHANGE COLUMN` with a rename, else `MODIFY COLUMN`.
fn alter_column(def: &MyColumnDef, patch: &ColumnPatch, ctx: &MyContext) -> AppResult<String> {
    let old = ident(&def.name);
    let rename_only = patch.type_name.is_none()
        && patch.nullable.is_none()
        && patch.default.is_none()
        && patch.comment.is_none();
    Ok(match patch.name.as_deref().filter(|n| *n != def.name) {
        Some(new) if rename_only && has_rename_column(ctx) => {
            format!("RENAME COLUMN {old} TO {}", ident(new))
        }
        Some(new) => format!(
            "CHANGE COLUMN {old} {} {}",
            ident(new),
            column_definition(def, patch, ctx)?
        ),
        None => format!(
            "MODIFY COLUMN {old} {}",
            column_definition(def, patch, ctx)?
        ),
    })
}

/// `RENAME COLUMN` exists from MySQL 8.0.0 and MariaDB 10.5.2.
fn has_rename_column(ctx: &MyContext) -> bool {
    ctx.version >= if ctx.mariadb { (10, 5, 2) } else { (8, 0, 0) }
}

fn add_index(index: &NewIndex) -> String {
    let columns: Vec<String> = index
        .columns
        .iter()
        .map(String::as_str)
        .map(ident)
        .collect();
    format!(
        "ADD {}INDEX {} ({})",
        if index.unique { "UNIQUE " } else { "" },
        ident(&index.name),
        columns.join(", ")
    )
}

/// A typed default, verbatim (validated as one expression before: never trimmed).
fn typed_default(default: &ColumnDefault) -> Option<String> {
    match default {
        ColumnDefault::None => None,
        ColumnDefault::Null => Some("DEFAULT NULL".into()),
        ColumnDefault::Expression(e) => Some(format!("DEFAULT {e}")),
    }
}

/// The existing default of `def` (see [`MyColumnDef::default`]): an expression verbatim
/// (bare or in parentheses), a literal always quoted with the session's mode.
fn restated_default(def: &MyColumnDef, ctx: &MyContext) -> Option<String> {
    let raw = def.default.as_deref()?;
    let sql = if !def.default_is_expression {
        quote_literal(MY, raw, ctx.backslash_escapes)
    } else if raw.eq_ignore_ascii_case("NULL")
        || is_current_timestamp(raw)
        || is_number(raw)
        || is_bit_literal(raw)
        || is_hex_literal(raw)
    {
        raw.to_string()
    } else {
        format!("({raw})")
    };
    Some(format!("DEFAULT {sql}"))
}

fn push_nullability(out: &mut String, nullable: bool) {
    out.push_str(if nullable { " NULL" } else { " NOT NULL" });
}

/// ` COMMENT '…'` unless `comment` is empty (a `MODIFY` without it clears the comment).
fn push_comment(out: &mut String, comment: &str, ctx: &MyContext) {
    if !comment.is_empty() {
        out.push_str(" COMMENT ");
        out.push_str(&quote_literal(MY, comment, ctx.backslash_escapes));
    }
}

fn ident(name: &str) -> String {
    quote_ident(MY, name)
}

/// A character set or collation name from the catalog, bare as `SHOW CREATE TABLE` writes
/// it, quoted if it ever holds anything else than `[A-Za-z0-9_]`.
fn bare_name(name: &str) -> String {
    if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        name.to_string()
    } else {
        ident(name)
    }
}

/// MySQL compares column and index names without case.
fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// `sql` reads as one statement for the driver's splitter (the check of its `refusal()`
/// guard), with the session's backslash mode, with and without `ANSI_QUOTES`.
fn reads_as_one_statement(sql: &str, ctx: &MyContext) -> bool {
    let base = if ctx.backslash_escapes {
        ""
    } else {
        "NO_BACKSLASH_ESCAPES"
    };
    [base.to_string(), format!("{base},ANSI_QUOTES")]
        .iter()
        .all(|mode| !has_multiple_statements(sql, Modes::from_sql_mode(mode)))
}

fn change_error(index: usize, message: String) -> AppError {
    AppError::new(ErrorKind::Invalid, format!("change {index}: {message}"))
}

fn invalid(message: String) -> AppError {
    AppError::new(ErrorKind::Invalid, message)
}

/// The first word of a type, lowercased: `varchar` of `varchar(255)`, `int` of
/// `int(10) unsigned`.
fn base_type(ty: &str) -> String {
    ty.trim_start_matches(|c: char| c.is_ascii_whitespace())
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// A text type: [`TEXT_TYPES`], or `long` / `long varchar` (MEDIUMTEXT), not `long varbinary`.
fn is_text(ty: &str) -> bool {
    match base_type(ty).as_str() {
        "long" => top_level_words(ty, true)
            .get(1)
            .is_none_or(|w| w != "varbinary"),
        base => TEXT_TYPES.contains(&base),
    }
}

/// A typed type that sets its own character set or collation (`varchar(20) CHARACTER SET
/// latin1`, `… COLLATE x`, `… binary`, `… ascii`): the old ones are not added to it. Words
/// inside parentheses or quotes (enum values) do not count.
fn names_its_charset(ty: &str, backslash_escapes: bool) -> bool {
    let words = top_level_words(ty, backslash_escapes);
    words.iter().skip(1).any(|w| {
        matches!(
            w.as_str(),
            "charset" | "collate" | "ascii" | "unicode" | "byte" | "binary"
        )
    }) || words
        .windows(2)
        .any(|w| w[0] == "character" && w[1] == "set")
}

/// The lowercased words of `ty` outside parentheses and quotes.
fn top_level_words(ty: &str, backslash_escapes: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut chars = ty.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == '\\' && backslash_escapes && q != '`' {
                chars.next();
            } else if c == q {
                if chars.peek() == Some(&q) {
                    chars.next();
                } else {
                    quote = None;
                }
            }
            continue;
        }
        if depth == 0 && (c.is_alphanumeric() || c == '_') {
            word.extend(c.to_lowercase());
            continue;
        }
        if !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        match c {
            '\'' | '"' | '`' => quote = Some(c),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// `CURRENT_TIMESTAMP`, `LOCALTIME`, `LOCALTIMESTAMP` with an optional precision, or
/// `now(…)` (MariaDB's `current_timestamp()` included): restated bare, as the server
/// requires for a `TIMESTAMP` / `DATETIME` default and its `ON UPDATE`.
fn is_current_timestamp(expr: &str) -> bool {
    let e = expr.to_ascii_lowercase();
    let (name, args) = match e.split_once('(') {
        Some((name, rest)) => match rest.strip_suffix(')') {
            Some(args) => (name, Some(args)),
            None => return false,
        },
        None => (e.as_str(), None),
    };
    if !args.is_none_or(|a| a.chars().all(|c| c.is_ascii_digit())) {
        return false;
    }
    match name {
        "current_timestamp" | "localtime" | "localtimestamp" => true,
        "now" => args.is_some(),
        _ => false,
    }
}

/// A decimal number: `0`, `-3`, `1.5`, `.5`, `1e3`, `-2.5E-3`.
fn is_number(s: &str) -> bool {
    let digits = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_digit());
    let unsigned = s.strip_prefix(['-', '+']).unwrap_or(s);
    let (mantissa, exponent) = match unsigned.split_once(['e', 'E']) {
        Some((m, e)) => (m, Some(e)),
        None => (unsigned, None),
    };
    let mantissa_ok = match mantissa.split_once('.') {
        Some((int, frac)) => {
            (digits(int) || int.is_empty()) && (digits(frac) || frac.is_empty()) && mantissa != "."
        }
        None => digits(mantissa),
    };
    mantissa_ok && exponent.is_none_or(|e| digits(e.strip_prefix(['-', '+']).unwrap_or(e)))
}

/// `b'0101'`, as the server reports a BIT default.
fn is_bit_literal(s: &str) -> bool {
    s.strip_prefix(['b', 'B'])
        .and_then(|r| r.strip_prefix('\''))
        .and_then(|r| r.strip_suffix('\''))
        .is_some_and(|bits| bits.chars().all(|c| c == '0' || c == '1'))
}

/// `0x6162` or `x'6162'`.
fn is_hex_literal(s: &str) -> bool {
    let hex = |t: &str| t.chars().all(|c| c.is_ascii_hexdigit());
    s.strip_prefix("0x")
        .is_some_and(|h| !h.is_empty() && hex(h))
        || s.strip_prefix(['x', 'X'])
            .and_then(|r| r.strip_prefix('\''))
            .and_then(|r| r.strip_suffix('\''))
            .is_some_and(hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::ObjectKind;
    use crate::driver::meta::IndexInfo;

    /// MySQL 8.4 as `ddl_context` reads it on a stock server.
    fn my84() -> MyContext {
        MyContext {
            mariadb: false,
            version: (8, 4, 3),
            ..MyContext::default()
        }
    }

    /// MariaDB 11.4 as `ddl_context` reads it on a stock server.
    fn maria114() -> MyContext {
        MyContext {
            mariadb: true,
            version: (11, 4, 4),
            ..MyContext::default()
        }
    }

    fn with(ctx: &MyContext, columns: Vec<MyColumnDef>) -> MyContext {
        MyContext {
            columns,
            ..ctx.clone()
        }
    }

    /// A nullable column of `ty`, without default, charset or comment.
    fn col(name: &str, ty: &str) -> MyColumnDef {
        MyColumnDef {
            name: name.into(),
            column_type: ty.into(),
            nullable: true,
            ..MyColumnDef::default()
        }
    }

    /// A nullable text column in `charset` / `collation`.
    fn text(name: &str, ty: &str, charset: &str, collation: &str) -> MyColumnDef {
        MyColumnDef {
            charset: Some(charset.into()),
            collation: Some(collation.into()),
            ..col(name, ty)
        }
    }

    fn index(name: &str, columns: &[&str], unique: bool) -> IndexInfo {
        IndexInfo {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
            primary: name == "PRIMARY",
            definition: None,
            owner: None,
        }
    }

    fn table(db: &str, name: &str, indexes: Vec<IndexInfo>) -> TableInfo {
        TableInfo {
            object: ObjectRef {
                schema: Some(db.into()),
                name: name.into(),
            },
            kind: ObjectKind::Table,
            columns: vec![],
            primary_key: vec![],
            indexes,
            foreign_keys: vec![],
            row_key: None,
            has_rowid: false,
            identity: None,
            order_key: Vec::new(),
        }
    }

    fn alter(name: &str, patch: ColumnPatch) -> AlterOp {
        AlterOp::AlterColumn {
            name: name.into(),
            patch,
        }
    }

    fn comment(text: &str) -> ColumnPatch {
        ColumnPatch {
            comment: Some(text.into()),
            ..ColumnPatch::default()
        }
    }

    fn rename(name: &str) -> ColumnPatch {
        ColumnPatch {
            name: Some(name.into()),
            ..ColumnPatch::default()
        }
    }

    fn retype(ty: &str) -> ColumnPatch {
        ColumnPatch {
            type_name: Some(ty.into()),
            ..ColumnPatch::default()
        }
    }

    fn nullable(nullable: bool) -> ColumnPatch {
        ColumnPatch {
            nullable: Some(nullable),
            ..ColumnPatch::default()
        }
    }

    fn default_to(default: ColumnDefault) -> ColumnPatch {
        ColumnPatch {
            default: Some(default),
            ..ColumnPatch::default()
        }
    }

    fn expr(text: &str) -> ColumnDefault {
        ColumnDefault::Expression(text.into())
    }

    fn new_column(
        name: &str,
        ty: &str,
        nullable: bool,
        default: ColumnDefault,
        comment: Option<&str>,
    ) -> NewColumn {
        NewColumn {
            name: name.into(),
            type_name: ty.into(),
            nullable,
            default,
            comment: comment.map(Into::into),
        }
    }

    fn new_index(name: &str, columns: &[&str], unique: bool) -> NewIndex {
        NewIndex {
            name: name.into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique,
        }
    }

    /// The one statement of the plan (not transactional, no rebuild).
    fn sql(info: &TableInfo, ctx: &MyContext, ops: &[AlterOp]) -> String {
        let planned = plan(info, ctx, ops).unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(planned.statements.len(), 1, "{:?}", planned.statements);
        assert!(!planned.transactional);
        assert!(!planned.rebuild);
        planned.statements.into_iter().next().unwrap()
    }

    /// The clause that applies `patch` to `def`, alone in the ALTER TABLE of `db`.`t`.
    fn clause(ctx: &MyContext, def: &MyColumnDef, patch: ColumnPatch) -> String {
        let ctx = with(ctx, vec![def.clone()]);
        let full = sql(&table("db", "t", vec![]), &ctx, &[alter(&def.name, patch)]);
        full.strip_prefix("ALTER TABLE `db`.`t` ")
            .unwrap_or_else(|| panic!("{full}"))
            .to_string()
    }

    /// `notes` without the rewrite and lock notes.
    fn without_long(notes: Vec<DdlNote>) -> Vec<DdlNote> {
        notes
            .into_iter()
            .filter(|n| {
                !matches!(
                    n,
                    DdlNote::TableRewrite { .. } | DdlNote::TableLocked { .. }
                )
            })
            .collect()
    }

    /// Gate 1 of #560: what may copy, rebuild or read the whole table, and who waits.
    #[test]
    fn long_steps_are_noted_with_who_waits() {
        let columns = vec![col("id", "int"), col("a", "int"), col("b", "varchar(10)")];
        let info = table("db", "t", vec![index("b_idx", &["b"], false)]);
        let rewrite = |reason, names: &[&str]| DdlNote::TableRewrite {
            reason,
            names: names.iter().map(|n| n.to_string()).collect(),
        };
        let writers = DdlNote::TableLocked {
            waits: LockWaits::Writes,
        };
        let notes = |ctx: &MyContext, ops: &[AlterOp]| {
            plan(&info, &with(ctx, columns.clone()), ops).unwrap().notes
        };
        let retyped = [alter(
            "a",
            ColumnPatch {
                name: Some("a2".into()),
                type_name: Some("bigint".into()),
                ..ColumnPatch::default()
            },
        )];
        // A copy: writers wait, except on MariaDB 11.2+ (LOCK=NONE by default).
        assert_eq!(
            notes(&my84(), &retyped),
            [writers.clone(), rewrite(RewriteReason::TypeChange, &["a2"])]
        );
        let maria = |version| MyContext {
            mariadb: true,
            version,
            ..MyContext::default()
        };
        assert_eq!(
            notes(&maria((11, 1, 9)), &retyped),
            [writers.clone(), rewrite(RewriteReason::TypeChange, &["a2"])]
        );
        assert_eq!(
            notes(&maria114(), &retyped),
            [rewrite(RewriteReason::TypeChange, &["a2"])]
        );
        // Nullability either way rebuilds (writers go on).
        for null in [true, false] {
            assert_eq!(
                notes(&my84(), &[alter("b", nullable(null))]),
                [rewrite(RewriteReason::Nullability, &["b"])]
            );
        }
        // A dropped column: instant on MariaDB 10.4+, "may" rebuild elsewhere.
        let drop = [AlterOp::DropColumn { name: "a".into() }];
        assert_eq!(
            notes(&my84(), &drop),
            [rewrite(RewriteReason::DropColumn, &["a"])]
        );
        assert_eq!(
            notes(&maria((10, 3, 39)), &drop),
            [rewrite(RewriteReason::DropColumn, &["a"])]
        );
        assert!(notes(&maria((10, 4, 0)), &drop).is_empty());
        // An index build reads the table, in the order they were added.
        assert_eq!(
            notes(
                &my84(),
                &[
                    AlterOp::AddIndex {
                        index: new_index("z_idx", &["a"], false)
                    },
                    AlterOp::AddIndex {
                        index: new_index("a_key", &["id"], true)
                    },
                ]
            ),
            [rewrite(RewriteReason::IndexBuild, &["z_idx", "a_key"])]
        );
        // Changes of the catalog alone: no note.
        for op in [
            alter("a", comment("k")),
            alter("a", rename("c")),
            alter("a", default_to(expr("1"))),
            AlterOp::DropIndex {
                name: "b_idx".into(),
            },
            AlterOp::RenameTable { name: "t2".into() },
            AlterOp::AddColumn {
                column: new_column("d", "int", true, ColumnDefault::None, None),
            },
        ] {
            assert!(notes(&my84(), std::slice::from_ref(&op)).is_empty(), "{op:?}");
        }
    }

    /// The `Invalid` message refusing the plan.
    fn refused(info: &TableInfo, ctx: &MyContext, ops: &[AlterOp]) -> String {
        let err = plan(info, ctx, ops).expect_err("refused");
        assert_eq!(err.kind, ErrorKind::Invalid, "{}", err.message);
        err.message
    }

    #[test]
    fn default_context_is_a_stock_server() {
        let ctx = MyContext::default();
        assert!(ctx.backslash_escapes);
        assert!(ctx.strict);
        // Quoted for a stock server, `\'` cannot close the literal early.
        assert_eq!(
            quote_literal(
                Dialect::MySql,
                r"x\'; DROP TABLE t; -- ",
                ctx.backslash_escapes
            ),
            r"'x\\''; DROP TABLE t; -- '"
        );
    }

    #[test]
    fn one_alter_with_clauses_in_canonical_order() {
        let ctx = with(
            &my84(),
            vec![
                MyColumnDef {
                    nullable: false,
                    auto_increment: true,
                    ..col("id", "int unsigned")
                },
                MyColumnDef {
                    nullable: false,
                    default: Some(String::new()),
                    ..text("email", "varchar(255)", "utf8mb4", "utf8mb4_0900_ai_ci")
                },
                text("legacy", "text", "utf8mb4", "utf8mb4_0900_ai_ci"),
                MyColumnDef {
                    default: Some("0".into()),
                    ..col("score", "int")
                },
                text("note", "varchar(50)", "utf8mb4", "utf8mb4_0900_ai_ci"),
            ],
        );
        let info = table(
            "db",
            "users",
            vec![
                index("PRIMARY", &["id"], true),
                index("email_idx", &["email"], false),
            ],
        );
        let rename_table = AlterOp::RenameTable {
            name: "people".into(),
        };
        let score_idx = AlterOp::AddIndex {
            index: new_index("score_idx", &["score"], false),
        };
        let nickname = AlterOp::AddColumn {
            column: new_column(
                "nickname",
                "varchar(40)",
                true,
                ColumnDefault::Null,
                Some("shown name"),
            ),
        };
        let note = alter("note", rename("memo"));
        let score = alter("score", default_to(expr("1")));
        let email = alter(
            "email",
            ColumnPatch {
                name: Some("mail".into()),
                type_name: Some("varchar(320)".into()),
                ..ColumnPatch::default()
            },
        );
        let legacy = AlterOp::DropColumn {
            name: "legacy".into(),
        };
        let email_idx = AlterOp::DropIndex {
            name: "email_idx".into(),
        };
        let mail_key = AlterOp::AddIndex {
            index: new_index("mail_key", &["mail"], true),
        };
        let expected = "ALTER TABLE `db`.`users` DROP INDEX `email_idx`,\n  \
             DROP COLUMN `legacy`,\n  \
             CHANGE COLUMN `email` `mail` varchar(320) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_0900_ai_ci NOT NULL DEFAULT '',\n  \
             MODIFY COLUMN `score` int NULL DEFAULT 1,\n  \
             RENAME COLUMN `note` TO `memo`,\n  \
             ADD COLUMN `nickname` varchar(40) NULL DEFAULT NULL COMMENT 'shown name',\n  \
             ADD INDEX `score_idx` (`score`),\n  \
             ADD UNIQUE INDEX `mail_key` (`mail`),\n  \
             RENAME TO `db`.`people`";

        let ops = [
            rename_table.clone(),
            score_idx.clone(),
            nickname.clone(),
            note.clone(),
            score.clone(),
            email.clone(),
            legacy.clone(),
            email_idx.clone(),
            mail_key.clone(),
        ];
        let planned = plan(&info, &ctx, &ops).unwrap();
        assert_eq!(planned.statements, [expected]);
        assert!(!planned.transactional);
        assert!(!planned.rebuild);
        assert_eq!(without_long(planned.notes), []);

        // Same statement in another order of the changes (adds keep their own order).
        let shuffled = [
            email_idx,
            score_idx,
            legacy,
            email,
            nickname,
            score,
            rename_table,
            note,
            mail_key,
        ];
        assert_eq!(sql(&info, &ctx, &shuffled), expected);
    }

    #[test]
    fn definition_restates_every_attribute() {
        let ctx = my84();
        let id = MyColumnDef {
            nullable: false,
            auto_increment: true,
            comment: "row id".into(),
            ..col("id", "int(10) unsigned zerofill")
        };
        let code = MyColumnDef {
            nullable: false,
            default: Some("x".into()),
            invisible: true,
            comment: "secret".into(),
            ..text("code", "varchar(20)", "utf8mb4", "utf8mb4_bin")
        };
        let touched = MyColumnDef {
            default: Some("CURRENT_TIMESTAMP(3)".into()),
            default_is_expression: true,
            on_update: Some("CURRENT_TIMESTAMP(3)".into()),
            comment: "last change".into(),
            ..col("touched", "timestamp(3)")
        };

        // Only the comment changes: everything else is restated.
        assert_eq!(
            clause(&ctx, &id, comment("the id")),
            "MODIFY COLUMN `id` int(10) unsigned zerofill NOT NULL AUTO_INCREMENT COMMENT 'the id'"
        );
        assert_eq!(
            clause(&ctx, &code, comment("the code")),
            "MODIFY COLUMN `code` varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NOT NULL DEFAULT 'x' INVISIBLE COMMENT 'the code'"
        );
        assert_eq!(
            clause(&ctx, &touched, comment("touched at")),
            "MODIFY COLUMN `touched` timestamp(3) NULL DEFAULT CURRENT_TIMESTAMP(3) \
             ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'touched at'"
        );

        // Only the default changes: the comment and the rest are restated.
        assert_eq!(
            clause(&ctx, &id, default_to(ColumnDefault::None)),
            "MODIFY COLUMN `id` int(10) unsigned zerofill NOT NULL AUTO_INCREMENT COMMENT 'row id'"
        );
        assert_eq!(
            clause(&ctx, &code, default_to(expr("'y'"))),
            "MODIFY COLUMN `code` varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NOT NULL DEFAULT 'y' INVISIBLE COMMENT 'secret'"
        );
        assert_eq!(
            clause(&ctx, &code, default_to(ColumnDefault::None)),
            "MODIFY COLUMN `code` varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NOT NULL INVISIBLE COMMENT 'secret'"
        );
        assert_eq!(
            clause(&ctx, &touched, default_to(expr("'2020-01-01 00:00:00'"))),
            "MODIFY COLUMN `touched` timestamp(3) NULL DEFAULT '2020-01-01 00:00:00' \
             ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'last change'"
        );

        // Type and nullability together: the default, INVISIBLE and the comment stay.
        assert_eq!(
            clause(
                &ctx,
                &code,
                ColumnPatch {
                    type_name: Some("varchar(40)".into()),
                    nullable: Some(true),
                    ..ColumnPatch::default()
                }
            ),
            "MODIFY COLUMN `code` varchar(40) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NULL DEFAULT 'x' INVISIBLE COMMENT 'secret'"
        );

        // Every attribute at once, in the order of the column definition.
        let all = MyColumnDef {
            name: "all".into(),
            column_type: "varchar(10)".into(),
            nullable: false,
            default: Some("a".into()),
            default_is_expression: false,
            on_update: Some("CURRENT_TIMESTAMP".into()),
            auto_increment: true,
            invisible: true,
            charset: Some("utf8mb4".into()),
            collation: Some("utf8mb4_bin".into()),
            comment: "c".into(),
            generated: false,
            srid: None,
            json_check: false,
            unsupported_attribute: None,
        };
        assert_eq!(
            column_definition(&all, &ColumnPatch::default(), &ctx).unwrap(),
            "varchar(10) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT 'a' \
             ON UPDATE CURRENT_TIMESTAMP AUTO_INCREMENT INVISIBLE COMMENT 'c'"
        );
    }

    #[test]
    fn expression_default_in_parentheses_except_current_timestamp() {
        let e = |name: &str, ty: &str, default: &str| MyColumnDef {
            default: Some(default.into()),
            default_is_expression: true,
            ..col(name, ty)
        };
        let k = || comment("k");

        // MySQL 8.4: COLUMN_DEFAULT of a column whose EXTRA has DEFAULT_GENERATED.
        let my = my84();
        for (def, expected) in [
            (
                e("uid", "varchar(36)", "uuid()"),
                "MODIFY COLUMN `uid` varchar(36) NULL DEFAULT (uuid()) COMMENT 'k'",
            ),
            (
                e("day", "date", "curdate()"),
                "MODIFY COLUMN `day` date NULL DEFAULT (curdate()) COMMENT 'k'",
            ),
            (
                e("sum", "int", "1 + 1"),
                "MODIFY COLUMN `sum` int NULL DEFAULT (1 + 1) COMMENT 'k'",
            ),
            (
                e("ts", "timestamp", "CURRENT_TIMESTAMP"),
                "MODIFY COLUMN `ts` timestamp NULL DEFAULT CURRENT_TIMESTAMP COMMENT 'k'",
            ),
            (
                e("ts3", "datetime(3)", "CURRENT_TIMESTAMP(3)"),
                "MODIFY COLUMN `ts3` datetime(3) NULL DEFAULT CURRENT_TIMESTAMP(3) COMMENT 'k'",
            ),
        ] {
            assert_eq!(clause(&my, &def, k()), expected);
        }

        // MariaDB 11.4: every default that is not a quoted string is an expression.
        let maria = maria114();
        for (def, expected) in [
            (
                e("ts", "timestamp", "current_timestamp()"),
                "MODIFY COLUMN `ts` timestamp NULL DEFAULT current_timestamp() COMMENT 'k'",
            ),
            (
                e("ts6", "datetime(6)", "current_timestamp(6)"),
                "MODIFY COLUMN `ts6` datetime(6) NULL DEFAULT current_timestamp(6) COMMENT 'k'",
            ),
            (
                e("at", "datetime", "now()"),
                "MODIFY COLUMN `at` datetime NULL DEFAULT now() COMMENT 'k'",
            ),
            (
                e("uid", "varchar(36)", "uuid()"),
                "MODIFY COLUMN `uid` varchar(36) NULL DEFAULT (uuid()) COMMENT 'k'",
            ),
            (
                e("n", "int(11)", "-3"),
                "MODIFY COLUMN `n` int(11) NULL DEFAULT -3 COMMENT 'k'",
            ),
            (
                e("f", "double", "1.5e3"),
                "MODIFY COLUMN `f` double NULL DEFAULT 1.5e3 COMMENT 'k'",
            ),
            (
                e("flags", "bit(3)", "b'101'"),
                "MODIFY COLUMN `flags` bit(3) NULL DEFAULT b'101' COMMENT 'k'",
            ),
            (
                e("raw", "varbinary(4)", "0x6162"),
                "MODIFY COLUMN `raw` varbinary(4) NULL DEFAULT 0x6162 COMMENT 'k'",
            ),
            (
                e("x", "varchar(10)", "NULL"),
                "MODIFY COLUMN `x` varchar(10) NULL DEFAULT NULL COMMENT 'k'",
            ),
            // Lookalikes of the CURRENT_TIMESTAMP family stay in parentheses.
            (
                e("y", "varchar(10)", "current_timestamp_x()"),
                "MODIFY COLUMN `y` varchar(10) NULL DEFAULT (current_timestamp_x()) COMMENT 'k'",
            ),
            (
                e("z", "datetime", "now() + interval 1 day"),
                "MODIFY COLUMN `z` datetime NULL DEFAULT (now() + interval 1 day) COMMENT 'k'",
            ),
        ] {
            assert_eq!(clause(&maria, &def, k()), expected);
        }

        // A typed default is written as typed, on both servers.
        for ctx in [my84(), maria114()] {
            assert_eq!(
                clause(
                    &ctx,
                    &col("ts", "timestamp"),
                    default_to(expr("CURRENT_TIMESTAMP"))
                ),
                "MODIFY COLUMN `ts` timestamp NULL DEFAULT CURRENT_TIMESTAMP"
            );
            assert_eq!(
                clause(
                    &ctx,
                    &col("uid", "varchar(36)"),
                    default_to(expr("(uuid())"))
                ),
                "MODIFY COLUMN `uid` varchar(36) NULL DEFAULT (uuid())"
            );
            assert_eq!(
                clause(
                    &ctx,
                    &e("uid", "varchar(36)", "uuid()"),
                    default_to(ColumnDefault::Null)
                ),
                "MODIFY COLUMN `uid` varchar(36) NULL DEFAULT NULL"
            );
        }
    }

    #[test]
    fn rename_only_uses_rename_column_when_the_server_has_it() {
        let note = MyColumnDef {
            comment: "free text".into(),
            ..text("note", "varchar(50)", "utf8mb4", "utf8mb4_general_ci")
        };
        let rename_column = "RENAME COLUMN `note` TO `memo`";
        let change = "CHANGE COLUMN `note` `memo` varchar(50) CHARACTER SET utf8mb4 \
                      COLLATE utf8mb4_general_ci NULL COMMENT 'free text'";
        for (mariadb, version, expected) in [
            (false, (5, 7, 44), change),
            (false, (8, 0, 0), rename_column),
            (false, (8, 4, 3), rename_column),
            (true, (10, 4, 34), change),
            (true, (10, 5, 1), change),
            (true, (10, 5, 2), rename_column),
            (true, (11, 4, 4), rename_column),
        ] {
            let ctx = MyContext {
                mariadb,
                version,
                ..MyContext::default()
            };
            assert_eq!(
                clause(&ctx, &note, rename("memo")),
                expected,
                "{mariadb} {version:?}"
            );
        }
        // An unknown version restates the definition, which every server understands.
        assert_eq!(clause(&MyContext::default(), &note, rename("memo")), change);
    }

    #[test]
    fn rename_with_changes_uses_change_column() {
        let a = MyColumnDef {
            default: Some("x".into()),
            comment: "old".into(),
            ..text("a", "varchar(10)", "utf8mb4", "utf8mb4_bin")
        };
        for ctx in [my84(), maria114()] {
            assert_eq!(
                clause(
                    &ctx,
                    &a,
                    ColumnPatch {
                        name: Some("b".into()),
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    }
                ),
                "CHANGE COLUMN `a` `b` varchar(10) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
                 NOT NULL DEFAULT 'x' COMMENT 'old'"
            );
            assert_eq!(
                clause(
                    &ctx,
                    &a,
                    ColumnPatch {
                        name: Some("b".into()),
                        type_name: Some("varchar(20)".into()),
                        comment: Some("new".into()),
                        ..ColumnPatch::default()
                    }
                ),
                "CHANGE COLUMN `a` `b` varchar(20) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
                 NULL DEFAULT 'x' COMMENT 'new'"
            );
            assert_eq!(
                clause(
                    &ctx,
                    &a,
                    ColumnPatch {
                        name: Some("b".into()),
                        default: Some(ColumnDefault::None),
                        ..ColumnPatch::default()
                    }
                ),
                "CHANGE COLUMN `a` `b` varchar(10) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
                 NULL COMMENT 'old'"
            );
        }
    }

    #[test]
    fn charset_and_collation_only_for_text_types() {
        let ctx = my84();
        let v = text("v", "varchar(10)", "utf8mb4", "utf8mb4_bin");
        let kept = |ty: &str| {
            format!("MODIFY COLUMN `v` {ty} CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL")
        };
        let alone = |ty: &str| format!("MODIFY COLUMN `v` {ty} NULL");

        // From text to text: restated.
        for ty in [
            "varchar(20)",
            "char(10)",
            "mediumtext",
            "TEXT",
            "enum('a','b')",
            "set('a','b')",
            // Words inside quoted values are values, not attributes.
            "enum('collate','binary')",
            // MEDIUMTEXT and VARCHAR synonyms.
            "long",
            "long varchar",
            "varcharacter(20)",
        ] {
            assert_eq!(clause(&ctx, &v, retype(ty)), kept(ty), "{ty}");
        }
        // To a type without a character set: dropped.
        for ty in [
            "int",
            "varbinary(10)",
            "blob",
            "json",
            "datetime",
            "long varbinary",
        ] {
            assert_eq!(clause(&ctx, &v, retype(ty)), alone(ty), "{ty}");
        }
        // A typed type naming its own character set or collation keeps it alone.
        for ty in [
            "varchar(20) CHARACTER SET latin1",
            "varchar(20) charset latin1",
            "varchar(20) COLLATE utf8mb4_0900_ai_ci",
            "varchar(20) binary",
            "char(3) ascii",
        ] {
            assert_eq!(clause(&ctx, &v, retype(ty)), alone(ty), "{ty}");
        }

        // Enum and set columns keep theirs when something else changes.
        let e = text("e", "enum('x','y')", "latin1", "latin1_swedish_ci");
        assert_eq!(
            clause(&ctx, &e, comment("k")),
            "MODIFY COLUMN `e` enum('x','y') CHARACTER SET latin1 COLLATE latin1_swedish_ci \
             NULL COMMENT 'k'"
        );
        let s = text("s", "set('x','y')", "ascii", "ascii_bin");
        assert_eq!(
            clause(&ctx, &s, nullable(false)),
            "MODIFY COLUMN `s` set('x','y') CHARACTER SET ascii COLLATE ascii_bin NOT NULL"
        );
        // Only what is known is restated.
        let c = MyColumnDef {
            collation: Some("utf8mb4_bin".into()),
            ..col("c", "char(3)")
        };
        assert_eq!(
            clause(&ctx, &c, comment("k")),
            "MODIFY COLUMN `c` char(3) COLLATE utf8mb4_bin NULL COMMENT 'k'"
        );
        // A column that was not text has nothing to restate.
        assert_eq!(
            clause(&ctx, &col("n", "int"), retype("varchar(10)")),
            "MODIFY COLUMN `n` varchar(10) NULL"
        );
    }

    #[test]
    fn generated_and_srid_columns_refuse_modify_but_allow_rename_and_drop() {
        let total = MyColumnDef {
            generated: true,
            ..col("total", "decimal(12,2)")
        };
        let pos = MyColumnDef {
            nullable: false,
            srid: Some(4326),
            ..col("pos", "point")
        };
        let info = table("db", "t", vec![]);
        let ctx = with(&my84(), vec![col("a", "int"), total.clone(), pos.clone()]);

        // Any MODIFY / CHANGE is refused, naming the change.
        assert_eq!(
            refused(
                &info,
                &ctx,
                &[alter("a", comment("k")), alter("total", comment("sum"))]
            ),
            "change 1: generated column \"total\" cannot be modified yet"
        );
        assert_eq!(
            refused(&info, &ctx, &[alter("pos", nullable(true))]),
            "change 0: column \"pos\" has an SRID and cannot be modified yet"
        );
        assert_eq!(
            refused(
                &info,
                &ctx,
                &[alter(
                    "total",
                    ColumnPatch {
                        name: Some("sum".into()),
                        comment: Some("k".into()),
                        ..ColumnPatch::default()
                    }
                )]
            ),
            "change 0: generated column \"total\" cannot be modified yet"
        );
        let err = column_definition(&total, &ColumnPatch::default(), &ctx).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, "generated column \"total\" cannot be modified yet");

        // Renamed alone or dropped: allowed.
        assert_eq!(
            sql(
                &info,
                &ctx,
                &[alter("pos", rename("place")), alter("total", rename("sum"))]
            ),
            "ALTER TABLE `db`.`t` RENAME COLUMN `total` TO `sum`,\n  \
             RENAME COLUMN `pos` TO `place`"
        );
        assert_eq!(
            sql(
                &info,
                &ctx,
                &[
                    AlterOp::DropColumn { name: "pos".into() },
                    AlterOp::DropColumn {
                        name: "total".into()
                    }
                ]
            ),
            "ALTER TABLE `db`.`t` DROP COLUMN `total`,\n  DROP COLUMN `pos`"
        );
        assert_eq!(
            clause(&maria114(), &total, rename("sum")),
            "RENAME COLUMN `total` TO `sum`"
        );
        // A server without RENAME COLUMN would need the definition restated.
        let old = MyContext {
            mariadb: true,
            version: (10, 4, 34),
            ..MyContext::default()
        };
        assert_eq!(
            refused(
                &info,
                &with(&old, vec![total]),
                &[alter("total", rename("sum"))]
            ),
            "change 0: generated column \"total\" cannot be modified yet"
        );
    }

    #[test]
    fn mariadb_json_column_restates_its_check() {
        let doc = MyColumnDef {
            json_check: true,
            ..text("doc", "longtext", "utf8mb4", "utf8mb4_bin")
        };
        let ctx = maria114();
        assert_eq!(
            clause(&ctx, &doc, comment("payload")),
            "MODIFY COLUMN `doc` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL \
             COMMENT 'payload' CHECK (json_valid(`doc`))"
        );
        // Renamed with another change: the check names the new column.
        assert_eq!(
            clause(
                &ctx,
                &doc,
                ColumnPatch {
                    name: Some("body".into()),
                    nullable: Some(false),
                    ..ColumnPatch::default()
                }
            ),
            "CHANGE COLUMN `doc` `body` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NOT NULL CHECK (json_valid(`body`))"
        );
        // Renamed alone: RENAME COLUMN, the server renames the column in its check.
        assert_eq!(
            clause(&ctx, &doc, rename("body")),
            "RENAME COLUMN `doc` TO `body`"
        );
        // Before 10.5.2, CHANGE restates the check under the new name.
        let old = MyContext {
            mariadb: true,
            version: (10, 4, 34),
            ..MyContext::default()
        };
        assert_eq!(
            clause(&old, &doc, rename("body")),
            "CHANGE COLUMN `doc` `body` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin \
             NULL CHECK (json_valid(`body`))"
        );
        // Typed `json` again (the type the Structure view shows): the same column.
        assert_eq!(
            clause(&ctx, &doc, retype("JSON")),
            "MODIFY COLUMN `doc` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL \
             CHECK (json_valid(`doc`))"
        );
        // Another type: no longer JSON, no check.
        assert_eq!(
            clause(&ctx, &doc, retype("mediumtext")),
            "MODIFY COLUMN `doc` mediumtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL"
        );
        // MySQL's JSON is a type of its own: nothing to add.
        assert_eq!(
            clause(&my84(), &col("doc", "json"), comment("payload")),
            "MODIFY COLUMN `doc` json NULL COMMENT 'payload'"
        );
    }

    #[test]
    fn literals_follow_backslash_escapes() {
        // An existing default and comment containing `\`, as information_schema reports
        // them (raw), restated by a MODIFY that changes something else.
        let path = MyColumnDef {
            default: Some(r"C:\temp".into()),
            comment: r"a \ path".into(),
            ..text("path", "varchar(64)", "utf8mb4", "utf8mb4_bin")
        };
        let evil = MyColumnDef {
            default: Some(r"x\'; DROP TABLE t; -- ".into()),
            ..col("e", "varchar(64)")
        };
        for server in [my84(), maria114()] {
            let stock = MyContext {
                backslash_escapes: true,
                ..server.clone()
            };
            let no_escapes = MyContext {
                backslash_escapes: false,
                ..server.clone()
            };

            // Stock sql_mode: `\` doubled.
            assert_eq!(
                clause(&stock, &path, nullable(false)),
                r"MODIFY COLUMN `path` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT 'C:\\temp' COMMENT 'a \\ path'"
            );
            // NO_BACKSLASH_ESCAPES: `\` is an ordinary character, written once.
            assert_eq!(
                clause(&no_escapes, &path, nullable(false)),
                r"MODIFY COLUMN `path` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NOT NULL DEFAULT 'C:\temp' COMMENT 'a \ path'"
            );
            // A new comment follows the mode too, the old default with it.
            assert_eq!(
                clause(&stock, &path, comment(r"it's \ new")),
                r"MODIFY COLUMN `path` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL DEFAULT 'C:\\temp' COMMENT 'it''s \\ new'"
            );
            assert_eq!(
                clause(&no_escapes, &path, comment(r"it's \ new")),
                r"MODIFY COLUMN `path` varchar(64) CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL DEFAULT 'C:\temp' COMMENT 'it''s \ new'"
            );
            // A default that would end the literal early stays one literal in each mode.
            assert_eq!(
                clause(&stock, &evil, comment("k")),
                r"MODIFY COLUMN `e` varchar(64) NULL DEFAULT 'x\\''; DROP TABLE t; -- ' COMMENT 'k'"
            );
            assert_eq!(
                clause(&no_escapes, &evil, comment("k")),
                r"MODIFY COLUMN `e` varchar(64) NULL DEFAULT 'x\''; DROP TABLE t; -- ' COMMENT 'k'"
            );

            // A new column: its comment follows the mode, its typed default is as typed.
            let add = |ctx: &MyContext| {
                sql(
                    &table("db", "t", vec![]),
                    ctx,
                    &[AlterOp::AddColumn {
                        column: new_column("n", "varchar(8)", true, expr(r"'a\\b'"), Some(r"a\b")),
                    }],
                )
            };
            assert_eq!(
                add(&stock),
                r"ALTER TABLE `db`.`t` ADD COLUMN `n` varchar(8) NULL DEFAULT 'a\\b' COMMENT 'a\\b'"
            );
            assert_eq!(
                add(&no_escapes),
                r"ALTER TABLE `db`.`t` ADD COLUMN `n` varchar(8) NULL DEFAULT 'a\\b' COMMENT 'a\b'"
            );
        }
        // The default context is a stock server.
        assert_eq!(
            clause(&MyContext::default(), &path, nullable(false)),
            clause(&my84(), &path, nullable(false))
        );
    }

    #[test]
    fn catalog_text_with_a_backslash_is_refused_without_backslash_escapes() {
        // The server writes `\` doubled in COLUMN_TYPE and in expression defaults whatever
        // the mode: restated under NO_BACKSLASH_ESCAPES, the enum or the default would change.
        let choice = text("choice", r"enum('a\\b','c')", "utf8mb4", "utf8mb4_bin");
        let joined = MyColumnDef {
            default: Some(r"concat('a\\b')".into()),
            default_is_expression: true,
            ..col("joined", "varchar(10)")
        };
        let info = table("db", "t", vec![]);
        for server in [my84(), maria114()] {
            let stock = with(&server, vec![choice.clone(), joined.clone()]);
            let no_escapes = MyContext {
                backslash_escapes: false,
                ..stock.clone()
            };
            assert_eq!(
                clause(&stock, &choice, comment("k")),
                r"MODIFY COLUMN `choice` enum('a\\b','c') CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL COMMENT 'k'"
            );
            assert_eq!(
                clause(&stock, &joined, comment("k")),
                r"MODIFY COLUMN `joined` varchar(10) NULL DEFAULT (concat('a\\b')) COMMENT 'k'"
            );
            assert_eq!(
                refused(&info, &no_escapes, &[alter("choice", comment("k"))]),
                "change 0: column \"choice\" has a backslash in its type or default, \
                 which cannot be restated under NO_BACKSLASH_ESCAPES yet"
            );
            assert_eq!(
                refused(&info, &no_escapes, &[alter("joined", nullable(false))]),
                "change 0: column \"joined\" has a backslash in its type or default, \
                 which cannot be restated under NO_BACKSLASH_ESCAPES yet"
            );
            // What replaces the catalog text is not restated: allowed.
            assert_eq!(
                clause(&no_escapes, &choice, retype("enum('a','c')")),
                "MODIFY COLUMN `choice` enum('a','c') CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL"
            );
            assert_eq!(
                clause(&no_escapes, &joined, default_to(expr("'ab'"))),
                "MODIFY COLUMN `joined` varchar(10) NULL DEFAULT 'ab'"
            );
            assert_eq!(
                clause(&no_escapes, &choice, rename("pick")),
                "RENAME COLUMN `choice` TO `pick`"
            );
        }
    }

    #[test]
    fn not_strict_sql_mode_is_noted() {
        let columns = vec![col("a", "int"), col("b", "varchar(10)")];
        let lax = with(
            &MyContext {
                strict: false,
                ..my84()
            },
            columns.clone(),
        );
        let strict = with(&my84(), columns);
        let info = table("db", "t", vec![]);
        // The notes this test is about (the rewrite and lock notes have their own test).
        let notes =
            |ctx: &MyContext, ops: &[AlterOp]| without_long(plan(&info, ctx, ops).unwrap().notes);

        assert_eq!(
            notes(&lax, &[alter("a", retype("tinyint"))]),
            [DdlNote::NotStrictSqlMode]
        );
        assert_eq!(
            notes(&lax, &[alter("b", nullable(false))]),
            [DdlNote::NotStrictSqlMode]
        );
        assert_eq!(
            notes(
                &lax,
                &[
                    alter("a", comment("k")),
                    alter("b", rename("c")),
                    AlterOp::AddColumn {
                        column: new_column("d", "int", false, ColumnDefault::None, None)
                    }
                ]
            ),
            []
        );
        assert_eq!(notes(&strict, &[alter("a", retype("tinyint"))]), []);
        assert_eq!(notes(&strict, &[alter("b", nullable(false))]), []);
    }

    #[test]
    fn rename_table_stays_in_its_database() {
        for ctx in [my84(), maria114()] {
            let rename_to = |name: &str| AlterOp::RenameTable { name: name.into() };
            assert_eq!(
                sql(
                    &table("shop", "orders", vec![]),
                    &ctx,
                    &[rename_to("orders_old")]
                ),
                "ALTER TABLE `shop`.`orders` RENAME TO `shop`.`orders_old`"
            );
            assert_eq!(
                sql(&table("my`db", "t", vec![]), &ctx, &[rename_to("new`name")]),
                "ALTER TABLE `my``db`.`t` RENAME TO `my``db`.`new``name`"
            );
        }
    }

    #[test]
    fn identifiers_are_quoted() {
        let ctx = with(&my84(), vec![col("we`ird", "int"), col("b", "int")]);
        let info = table("db", "t", vec![index("o`dd", &["b"], false)]);
        assert_eq!(
            sql(
                &info,
                &ctx,
                &[
                    alter("we`ird", rename("a b")),
                    AlterOp::DropIndex {
                        name: "o`dd".into()
                    },
                    AlterOp::AddColumn {
                        column: new_column("c`", "int", true, ColumnDefault::None, None)
                    },
                    AlterOp::AddIndex {
                        index: new_index("i`x", &["a b", "c`"], false)
                    },
                    alter("b", comment("it's")),
                ]
            ),
            "ALTER TABLE `db`.`t` DROP INDEX `o``dd`,\n  \
             RENAME COLUMN `we``ird` TO `a b`,\n  \
             MODIFY COLUMN `b` int NULL COMMENT 'it''s',\n  \
             ADD COLUMN `c``` int NULL,\n  \
             ADD INDEX `i``x` (`a b`, `c```)"
        );
    }

    #[test]
    fn comment_cleared_with_empty_string() {
        let a = MyColumnDef {
            comment: "old".into(),
            ..col("a", "int")
        };
        for ctx in [my84(), maria114()] {
            assert_eq!(clause(&ctx, &a, comment("")), "MODIFY COLUMN `a` int NULL");
            assert_eq!(
                new_column_definition(
                    &new_column("b", "int", false, ColumnDefault::None, Some("")),
                    &ctx
                ),
                "int NOT NULL"
            );
        }
    }

    #[test]
    fn dropped_column_indexes_are_noted() {
        let ctx = with(
            &my84(),
            vec![
                col("id", "int"),
                col("a", "int"),
                col("b", "int"),
                col("c", "int"),
            ],
        );
        let info = table(
            "db",
            "t",
            vec![
                index("PRIMARY", &["id"], true),
                index("a_idx", &["a"], false),
                index("ab_key", &["b", "a"], true),
                index("b_idx", &["b"], false),
                index("c_idx", &["c"], false),
            ],
        );
        let drop_column = |name: &str| AlterOp::DropColumn { name: name.into() };
        let dropped = plan(
            &info,
            &ctx,
            &[
                drop_column("c"),
                AlterOp::DropIndex {
                    name: "c_idx".into(),
                },
                drop_column("a"),
            ],
        )
        .unwrap();
        assert_eq!(
            dropped.statements,
            ["ALTER TABLE `db`.`t` DROP INDEX `c_idx`,\n  DROP COLUMN `a`,\n  DROP COLUMN `c`"]
        );
        // The index dropped on purpose is not "affected".
        assert_eq!(
            without_long(dropped.notes),
            [DdlNote::IndexesAffected {
                names: vec!["a_idx".into(), "ab_key".into()]
            }]
        );
        // Both notes, the sql_mode first.
        let lax = MyContext {
            strict: false,
            ..ctx.clone()
        };
        assert_eq!(
            without_long(
                plan(
                    &info,
                    &lax,
                    &[drop_column("b"), alter("a", nullable(false))]
                )
                .unwrap()
                .notes
            ),
            [
                DdlNote::NotStrictSqlMode,
                DdlNote::IndexesAffected {
                    names: vec!["ab_key".into(), "b_idx".into()]
                }
            ]
        );
        // No dropped column, no note.
        assert_eq!(
            plan(&info, &ctx, &[alter("a", comment("k"))])
                .unwrap()
                .notes,
            []
        );
    }

    #[test]
    fn new_column_definitions() {
        let ctx = my84();
        for (column, expected) in [
            (
                new_column("a", "numeric(12, 2)", false, expr("0"), None),
                "numeric(12, 2) NOT NULL DEFAULT 0",
            ),
            (
                new_column("b", "varchar(20)", true, ColumnDefault::None, None),
                "varchar(20) NULL",
            ),
            (
                new_column("c", "varchar(20)", true, ColumnDefault::Null, Some("note")),
                "varchar(20) NULL DEFAULT NULL COMMENT 'note'",
            ),
            (
                new_column("d", "enum('a','b;c')", false, expr("'a'"), Some("it's")),
                "enum('a','b;c') NOT NULL DEFAULT 'a' COMMENT 'it''s'",
            ),
            (
                new_column(
                    "e",
                    "datetime(3)",
                    false,
                    expr("CURRENT_TIMESTAMP(3)"),
                    None,
                ),
                "datetime(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)",
            ),
            (
                new_column("f", "varchar(36)", true, expr("(uuid())"), None),
                "varchar(36) NULL DEFAULT (uuid())",
            ),
        ] {
            assert_eq!(new_column_definition(&column, &ctx), expected);
        }
        // Columns are added in the order of the changes.
        assert_eq!(
            sql(
                &table("db", "t", vec![]),
                &ctx,
                &[
                    AlterOp::AddColumn {
                        column: new_column("z", "int", true, ColumnDefault::None, None)
                    },
                    AlterOp::AddColumn {
                        column: new_column("a", "int", true, ColumnDefault::None, None)
                    },
                ]
            ),
            "ALTER TABLE `db`.`t` ADD COLUMN `z` int NULL,\n  ADD COLUMN `a` int NULL"
        );
    }

    #[test]
    fn literal_defaults_are_always_quoted() {
        let lit = |name: &str, ty: &str, raw: &str| MyColumnDef {
            default: Some(raw.into()),
            ..col(name, ty)
        };
        let bare = |name: &str, ty: &str, raw: &str| MyColumnDef {
            default_is_expression: true,
            ..lit(name, ty, raw)
        };
        for ctx in [my84(), maria114()] {
            for (def, expected) in [
                // A literal that looks like a hex or bit literal is text: MariaDB's '0x41'
                // default on a VARBINARY is 4 characters, not the byte `A`.
                (
                    lit("raw", "varbinary(8)", "0x41"),
                    "MODIFY COLUMN `raw` varbinary(8) NULL DEFAULT '0x41' COMMENT 'k'",
                ),
                (
                    lit("flags", "bit(3)", "b'101'"),
                    "MODIFY COLUMN `flags` bit(3) NULL DEFAULT 'b''101''' COMMENT 'k'",
                ),
                // MySQL reports a number raw: quoted, as its own SHOW CREATE TABLE writes it.
                (
                    lit("n", "int", "-3"),
                    "MODIFY COLUMN `n` int NULL DEFAULT '-3' COMMENT 'k'",
                ),
                // The text 'NULL' is not the NULL default.
                (
                    lit("s", "varchar(8)", "NULL"),
                    "MODIFY COLUMN `s` varchar(8) NULL DEFAULT 'NULL' COMMENT 'k'",
                ),
                (
                    lit("blank", "varchar(8)", ""),
                    "MODIFY COLUMN `blank` varchar(8) NULL DEFAULT '' COMMENT 'k'",
                ),
                // What a server reports bare is an expression (Task 9 marks it so).
                (
                    bare("flags", "bit(3)", "b'101'"),
                    "MODIFY COLUMN `flags` bit(3) NULL DEFAULT b'101' COMMENT 'k'",
                ),
                (
                    bare("raw", "varbinary(8)", "0x616263"),
                    "MODIFY COLUMN `raw` varbinary(8) NULL DEFAULT 0x616263 COMMENT 'k'",
                ),
            ] {
                assert_eq!(clause(&ctx, &def, comment("k")), expected);
            }
        }
        // MariaDB 11.4: the catalog's quoted '0x41' on a VARBINARY, read back, stays text.
        let raw = unquote_mariadb_default("'0x41'").unwrap();
        assert_eq!(
            clause(
                &maria114(),
                &lit("raw", "varbinary(8)", raw.as_str()),
                nullable(false)
            ),
            "MODIFY COLUMN `raw` varbinary(8) NOT NULL DEFAULT '0x41'"
        );
        // A BIT column turned into an int keeps its value: b'101' is 5.
        assert_eq!(
            clause(&my84(), &bare("flags", "bit(3)", "b'101'"), retype("int")),
            "MODIFY COLUMN `flags` int NULL DEFAULT b'101'"
        );
    }

    #[test]
    fn unquote_mariadb_default_reads_the_catalog_text() {
        for (raw, value) in [
            ("'abc'", "abc"),
            ("''", ""),
            ("'it''s'", "it's"),
            (r"'it\'s'", "it's"),
            (r#"'say \"hi\"'"#, r#"say "hi""#),
            (r"'a\\b'", r"a\b"),
            (r"'\0\n\r\t\b\Z'", "\0\n\r\t\u{8}\u{1a}"),
            (r"'100\%\_'", r"100\%\_"),
            (r"'\q'", "q"),
            ("'NULL'", "NULL"),
            ("'0x41'", "0x41"),
        ] {
            assert_eq!(
                unquote_mariadb_default(raw).as_deref(),
                Some(value),
                "{raw}"
            );
        }
        // Not exactly one quoted literal: an expression (or no default at all).
        for raw in [
            "NULL",
            "0",
            "-1.5",
            "current_timestamp()",
            "uuid()",
            "_utf8mb4'x'",
            "'a' 'b'",
            "'a'b",
            "'abc",
            r"'a\'",
            "",
        ] {
            assert_eq!(unquote_mariadb_default(raw), None, "{raw}");
        }
        // Read back, then quoted for the session: the value survives both modes.
        let path = MyColumnDef {
            default: unquote_mariadb_default(r"'C:\\temp'"),
            ..col("path", "varchar(64)")
        };
        assert_eq!(
            clause(&maria114(), &path, comment("k")),
            r"MODIFY COLUMN `path` varchar(64) NULL DEFAULT 'C:\\temp' COMMENT 'k'"
        );
        let no_escapes = MyContext {
            backslash_escapes: false,
            ..maria114()
        };
        assert_eq!(
            clause(&no_escapes, &path, comment("k")),
            r"MODIFY COLUMN `path` varchar(64) NULL DEFAULT 'C:\temp' COMMENT 'k'"
        );
    }

    /// `sql` reads as one statement for the driver's splitter, in the given mode.
    fn one_statement(sql: &str, backslash_escapes: bool) -> bool {
        let mode = if backslash_escapes {
            ""
        } else {
            "NO_BACKSLASH_ESCAPES"
        };
        !has_multiple_statements(sql, Modes::from_sql_mode(mode))
    }

    #[test]
    fn typed_fragments_are_spliced_verbatim() {
        // `--` before U+00A0 is two minus signs for MySQL and for the fragment check (ASCII
        // spaces only). Trimmed, it would become a `-- ` comment hiding the rest of the
        // definition, and the comment's newline would then start a second statement.
        let nbsp_type = "int --\u{A0}";
        let nbsp_default = "0 --\u{A0}";
        let attack = "\n; DROP TABLE x; -- ";
        let a = MyColumnDef {
            nullable: false,
            comment: attack.into(),
            ..col("a", "int")
        };
        let info = table("db", "t", vec![]);
        for server in [my84(), maria114()] {
            for stock in [true, false] {
                let ctx = with(
                    &MyContext {
                        backslash_escapes: stock,
                        ..server.clone()
                    },
                    vec![a.clone()],
                );
                let modify = sql(&info, &ctx, &[alter("a", retype(nbsp_type))]);
                assert_eq!(
                    modify,
                    "ALTER TABLE `db`.`t` MODIFY COLUMN `a` int --\u{A0} NOT NULL \
                     COMMENT '\n; DROP TABLE x; -- '"
                );
                let change = sql(
                    &info,
                    &ctx,
                    &[alter(
                        "a",
                        ColumnPatch {
                            name: Some("b".into()),
                            default: Some(expr(nbsp_default)),
                            ..ColumnPatch::default()
                        },
                    )],
                );
                assert_eq!(
                    change,
                    "ALTER TABLE `db`.`t` CHANGE COLUMN `a` `b` int NOT NULL DEFAULT 0 --\u{A0} \
                     COMMENT '\n; DROP TABLE x; -- '"
                );
                let add = sql(
                    &info,
                    &ctx,
                    &[AlterOp::AddColumn {
                        column: new_column("c", nbsp_type, true, expr(nbsp_default), Some(attack)),
                    }],
                );
                assert_eq!(
                    add,
                    "ALTER TABLE `db`.`t` ADD COLUMN `c` int --\u{A0} NULL DEFAULT 0 --\u{A0} \
                     COMMENT '\n; DROP TABLE x; -- '"
                );
                for statement in [&modify, &change, &add] {
                    assert!(one_statement(statement, stock), "{statement:?}");
                }
                // What trimming would have written: two statements.
                assert!(!one_statement(
                    "ALTER TABLE `db`.`t` MODIFY COLUMN `a` int -- NOT NULL \
                     COMMENT '\n; DROP TABLE x; -- '",
                    stock
                ));
            }
        }
        // Spaces around a fragment stay too (the fragment check refuses them first).
        assert_eq!(
            new_column_definition(&new_column("d", " int ", true, expr(" 1 "), None), &my84()),
            " int  NULL DEFAULT  1 "
        );
    }

    #[test]
    fn comment_with_a_newline_stays_one_statement() {
        let info = table("db", "t", vec![]);
        for server in [my84(), maria114()] {
            for stock in [true, false] {
                let ctx = with(
                    &MyContext {
                        backslash_escapes: stock,
                        ..server.clone()
                    },
                    vec![col("a", "int")],
                );
                for text in [
                    "\n; DROP TABLE x; -- ",
                    "\\\n'; DROP TABLE x; -- ",
                    "\r\n# x\n; DROP TABLE x",
                ] {
                    let quoted = quote_literal(Dialect::MySql, text, stock);
                    for statement in [
                        sql(&info, &ctx, &[alter("a", comment(text))]),
                        sql(
                            &info,
                            &ctx,
                            &[AlterOp::AddColumn {
                                column: new_column(
                                    "b",
                                    "int",
                                    true,
                                    ColumnDefault::None,
                                    Some(text),
                                ),
                            }],
                        ),
                    ] {
                        assert!(one_statement(&statement, stock), "{statement:?}");
                        assert!(
                            statement.ends_with(&format!("COMMENT {quoted}")),
                            "{statement:?}"
                        );
                    }
                }
                assert_eq!(
                    sql(&info, &ctx, &[alter("a", comment("\n; DROP TABLE x; -- "))]),
                    "ALTER TABLE `db`.`t` MODIFY COLUMN `a` int NULL COMMENT '\n; DROP TABLE x; -- '"
                );
            }
        }
    }

    #[test]
    fn a_statement_that_would_split_is_refused() {
        // Fragments reach the generator validated (Task 2); unvalidated, the last guard
        // still refuses a second statement.
        let info = table("db", "t", vec![]);
        let ctx = with(
            &my84(),
            vec![MyColumnDef {
                comment: "\n; DROP TABLE x; -- ".into(),
                ..col("a", "int")
            }],
        );
        for ops in [
            vec![alter("a", retype("int; DROP TABLE x"))],
            vec![alter("a", default_to(expr("0 -- ")))],
            vec![AlterOp::AddColumn {
                column: new_column(
                    "b",
                    "int # x",
                    true,
                    ColumnDefault::None,
                    Some("\n; DROP TABLE x"),
                ),
            }],
        ] {
            assert_eq!(
                refused(&info, &ctx, &ops),
                "the ALTER TABLE would not read as one statement"
            );
        }
    }

    #[test]
    fn attributes_that_cannot_be_restated_are_refused() {
        let info = table("db", "t", vec![]);
        let checked = MyColumnDef {
            unsupported_attribute: Some("a CHECK constraint".into()),
            ..col("a", "int")
        };
        let spatial = MyColumnDef {
            nullable: false,
            srid: Some(4326),
            ..col("g", "geometry")
        };
        let odd_update = MyColumnDef {
            on_update: Some("now() + interval 1 second".into()),
            ..col("u", "datetime")
        };
        let nul = MyColumnDef {
            default: Some("a\0b".into()),
            ..col("n", "varchar(8)")
        };
        // MariaDB 11.4: a column-level CHECK and REF_SYSTEM_ID would be dropped by a MODIFY.
        let maria = with(
            &maria114(),
            vec![checked.clone(), spatial, odd_update, nul.clone()],
        );
        let check_refused = "change 0: column \"a\" has a CHECK constraint and cannot be modified yet";
        for (ops, message) in [
            (vec![alter("a", comment("k"))], check_refused),
            (
                vec![alter(
                    "a",
                    ColumnPatch {
                        name: Some("b".into()),
                        nullable: Some(false),
                        ..ColumnPatch::default()
                    },
                )],
                check_refused,
            ),
            (
                vec![alter("g", comment("k"))],
                "change 0: column \"g\" has an SRID and cannot be modified yet",
            ),
            (
                vec![alter("u", comment("k"))],
                "change 0: column \"u\" has an ON UPDATE clause that cannot be restated yet",
            ),
            (
                vec![alter("n", comment("k"))],
                "change 0: column \"n\" has a NUL character in its default or comment, \
                 which cannot be restated yet",
            ),
        ] {
            assert_eq!(refused(&info, &maria, &ops), message);
        }
        // A new default replaces the one with a NUL: allowed.
        assert_eq!(
            clause(&maria, &nul, default_to(expr("'ab'"))),
            "MODIFY COLUMN `n` varchar(8) NULL DEFAULT 'ab'"
        );
        // Renamed alone (the definition is not rewritten) or dropped: allowed.
        assert_eq!(
            sql(
                &info,
                &maria,
                &[
                    alter("a", rename("b")),
                    AlterOp::DropColumn { name: "g".into() }
                ]
            ),
            "ALTER TABLE `db`.`t` DROP COLUMN `g`,\n  RENAME COLUMN `a` TO `b`"
        );
        // Without RENAME COLUMN, a rename restates the definition: refused.
        let old = with(
            &MyContext {
                mariadb: true,
                version: (10, 4, 34),
                ..MyContext::default()
            },
            vec![checked],
        );
        assert_eq!(
            refused(&info, &old, &[alter("a", rename("b"))]),
            check_refused
        );
    }

    #[test]
    fn mysql_and_mariadb_read_the_same_table_their_own_way() {
        // CREATE TABLE shop.items (id int unsigned NOT NULL AUTO_INCREMENT PRIMARY KEY,
        //   label varchar(40) NOT NULL DEFAULT 'it''s', qty int NOT NULL DEFAULT 0,
        //   uid varchar(36) DEFAULT (uuid()), touched timestamp(3) NULL
        //   DEFAULT CURRENT_TIMESTAMP(3) ON UPDATE CURRENT_TIMESTAMP(3), doc json),
        // as information_schema.COLUMNS reports it on each server.
        let mysql = with(
            &my84(),
            vec![
                MyColumnDef {
                    nullable: false,
                    auto_increment: true,
                    ..col("id", "int unsigned")
                },
                MyColumnDef {
                    nullable: false,
                    default: Some("it's".into()),
                    ..text("label", "varchar(40)", "utf8mb4", "utf8mb4_0900_ai_ci")
                },
                MyColumnDef {
                    nullable: false,
                    default: Some("0".into()),
                    ..col("qty", "int")
                },
                MyColumnDef {
                    default: Some("uuid()".into()),
                    default_is_expression: true,
                    ..text("uid", "varchar(36)", "utf8mb4", "utf8mb4_0900_ai_ci")
                },
                MyColumnDef {
                    default: Some("CURRENT_TIMESTAMP(3)".into()),
                    default_is_expression: true,
                    on_update: Some("CURRENT_TIMESTAMP(3)".into()),
                    ..col("touched", "timestamp(3)")
                },
                col("doc", "json"),
            ],
        );
        let mariadb = with(
            &maria114(),
            vec![
                MyColumnDef {
                    nullable: false,
                    auto_increment: true,
                    ..col("id", "int(10) unsigned")
                },
                MyColumnDef {
                    nullable: false,
                    default: Some("it's".into()),
                    ..text("label", "varchar(40)", "utf8mb4", "utf8mb4_uca1400_ai_ci")
                },
                MyColumnDef {
                    nullable: false,
                    default: Some("0".into()),
                    default_is_expression: true,
                    ..col("qty", "int(11)")
                },
                MyColumnDef {
                    default: Some("uuid()".into()),
                    default_is_expression: true,
                    ..text("uid", "varchar(36)", "utf8mb4", "utf8mb4_uca1400_ai_ci")
                },
                MyColumnDef {
                    default: Some("current_timestamp(3)".into()),
                    default_is_expression: true,
                    on_update: Some("current_timestamp(3)".into()),
                    ..col("touched", "timestamp(3)")
                },
                MyColumnDef {
                    json_check: true,
                    ..text("doc", "longtext", "utf8mb4", "utf8mb4_bin")
                },
            ],
        );
        let info = table("shop", "items", vec![index("PRIMARY", &["id"], true)]);
        let ops = [
            alter("doc", comment("x")),
            alter("touched", comment("x")),
            alter("uid", comment("x")),
            alter("qty", rename("quantity")),
            alter("label", comment("x")),
            alter("id", comment("x")),
            AlterOp::RenameTable {
                name: "products".into(),
            },
        ];

        assert_eq!(
            sql(&info, &mysql, &ops),
            "ALTER TABLE `shop`.`items` \
             MODIFY COLUMN `id` int unsigned NOT NULL AUTO_INCREMENT COMMENT 'x',\n  \
             MODIFY COLUMN `label` varchar(40) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci \
             NOT NULL DEFAULT 'it''s' COMMENT 'x',\n  \
             RENAME COLUMN `qty` TO `quantity`,\n  \
             MODIFY COLUMN `uid` varchar(36) CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_ai_ci \
             NULL DEFAULT (uuid()) COMMENT 'x',\n  \
             MODIFY COLUMN `touched` timestamp(3) NULL DEFAULT CURRENT_TIMESTAMP(3) \
             ON UPDATE CURRENT_TIMESTAMP(3) COMMENT 'x',\n  \
             MODIFY COLUMN `doc` json NULL COMMENT 'x',\n  \
             RENAME TO `shop`.`products`"
        );
        assert_eq!(
            sql(&info, &mariadb, &ops),
            "ALTER TABLE `shop`.`items` \
             MODIFY COLUMN `id` int(10) unsigned NOT NULL AUTO_INCREMENT COMMENT 'x',\n  \
             MODIFY COLUMN `label` varchar(40) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_uca1400_ai_ci NOT NULL DEFAULT 'it''s' COMMENT 'x',\n  \
             RENAME COLUMN `qty` TO `quantity`,\n  \
             MODIFY COLUMN `uid` varchar(36) CHARACTER SET utf8mb4 \
             COLLATE utf8mb4_uca1400_ai_ci NULL DEFAULT (uuid()) COMMENT 'x',\n  \
             MODIFY COLUMN `touched` timestamp(3) NULL DEFAULT current_timestamp(3) \
             ON UPDATE current_timestamp(3) COMMENT 'x',\n  \
             MODIFY COLUMN `doc` longtext CHARACTER SET utf8mb4 COLLATE utf8mb4_bin NULL \
             COMMENT 'x' CHECK (json_valid(`doc`)),\n  \
             RENAME TO `shop`.`products`"
        );
        // The quantity's change alone, on each: MySQL quotes its number, MariaDB does not.
        assert_eq!(
            clause(&mysql, &mysql.columns[2], nullable(true)),
            "MODIFY COLUMN `qty` int NULL DEFAULT '0'"
        );
        assert_eq!(
            clause(&mariadb, &mariadb.columns[2], nullable(true)),
            "MODIFY COLUMN `qty` int(11) NULL DEFAULT 0"
        );
    }

    #[test]
    fn unknown_column_and_empty_commit_are_refused() {
        let ctx = with(&my84(), vec![col("a", "int")]);
        let info = table("db", "t", vec![]);
        assert_eq!(
            refused(
                &info,
                &ctx,
                &[alter("a", comment("k")), alter("nope", comment("k"))]
            ),
            "change 1: unknown column \"nope\""
        );
        assert_eq!(refused(&info, &ctx, &[]), "nothing to change");
    }
}
