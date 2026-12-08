//! MySQL / MariaDB ALTER generation (spec §4): DDL is not transactional there, so a commit
//! is exactly one `ALTER TABLE` carrying every clause, and `MODIFY` / `CHANGE` restate the
//! whole column definition. The generator arrives with Task 4 of the plan.

use super::{AlterOp, DdlPlan, not_available};
use crate::driver::meta::TableInfo;
use crate::error::AppResult;

/// What the MySQL / MariaDB generator needs beyond `TableInfo`, read by
/// `Session::ddl_context` on the commit's own connection.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MyContext {
    /// The server is MariaDB (from `server_version()`): JSON columns are `longtext` with a
    /// check, and `RENAME COLUMN` exists from 10.5.2.
    pub mariadb: bool,
    /// `(major, minor, patch)` of `server_version()` (`8.4.3`, `11.4.4-MariaDB-…`): a rename
    /// alone is `RENAME COLUMN` from MySQL 8.0.0 / MariaDB 10.5.2, else `CHANGE COLUMN`.
    pub version: (u32, u32, u32),
    /// The session's sql_mode lacks `NO_BACKSLASH_ESCAPES`: `\` is an escape in string
    /// literals, so `sql::quote_literal` doubles it.
    pub backslash_escapes: bool,
    /// The session's sql_mode has `STRICT_TRANS_TABLES` or `STRICT_ALL_TABLES`; without it a
    /// type or nullability change may truncate values silently (note `NotStrictSqlMode`).
    pub strict: bool,
    /// One definition per column of the table, in table order: what a `MODIFY` / `CHANGE`
    /// must restate so that nothing is lost.
    pub columns: Vec<MyColumnDef>,
}

/// One column as `information_schema.COLUMNS` describes it, read at commit time.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MyColumnDef {
    /// `COLUMN_NAME`.
    pub name: String,
    /// `COLUMN_TYPE` as is: length, `unsigned`, `zerofill`, enum values (`int(10) unsigned`).
    pub column_type: String,
    /// `IS_NULLABLE = 'YES'`.
    pub nullable: bool,
    /// `COLUMN_DEFAULT` as a SQL expression, like `ColumnInfo.default` (a literal quoted,
    /// `NULL`, `CURRENT_TIMESTAMP`…); `None` without a default.
    pub default: Option<String>,
    /// The default is an expression (`EXTRA` has `DEFAULT_GENERATED` on MySQL, MariaDB's
    /// unquoted defaults): restated `DEFAULT (expr)`, except the `CURRENT_TIMESTAMP` family.
    pub default_is_expression: bool,
    /// The `ON UPDATE` expression of `EXTRA` (`CURRENT_TIMESTAMP(3)`), restated as is.
    pub on_update: Option<String>,
    /// `EXTRA` has `auto_increment`.
    pub auto_increment: bool,
    /// `EXTRA` has `INVISIBLE`.
    pub invisible: bool,
    /// `CHARACTER_SET_NAME` (text columns): restated while the type stays textual.
    pub charset: Option<String>,
    /// `COLLATION_NAME` (text columns): restated while the type stays textual.
    pub collation: Option<String>,
    /// `COLUMN_COMMENT` (`""`: none).
    pub comment: String,
    /// A generated column (`VIRTUAL` / `STORED GENERATED`, `GENERATION_EXPRESSION`): its
    /// definition cannot be restated yet, so `MODIFY` is refused (rename and drop allowed).
    pub generated: bool,
    /// `SRS_ID` of a spatial column (MySQL ≥ 8.0): `MODIFY` refused, like `generated`.
    pub srid: Option<u32>,
    /// MariaDB JSON column (a `longtext` with `CHECK (json_valid(col))`): the check is
    /// restated by a `MODIFY`.
    pub json_check: bool,
}

/// The `ALTER TABLE` that applies `ops` to `info`; not available until Task 4.
pub fn plan(_info: &TableInfo, _ctx: &MyContext, _ops: &[AlterOp]) -> AppResult<DdlPlan> {
    Err(not_available())
}
