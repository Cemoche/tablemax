//! MySQL and MariaDB accounts, roles and privileges, read only (user management étape 1,
//! Task 3).
//!
//! Sources (spec §B.4, U2). Accounts and attributes: `mysql.user` by named columns
//! (MySQL); `mysql.global_priv` one named key at a time (MariaDB), else its `mysql.user`
//! view by named columns for an account that may read the view only (the view has no lock
//! state and no password dates). Privileges: `information_schema` (`USER_PRIVILEGES`,
//! `SCHEMA_PRIVILEGES`, `TABLE_PRIVILEGES`, `COLUMN_PRIVILEGES`) and `mysql.procs_priv` for
//! routines. Roles: `mysql.role_edges` and `mysql.default_roles` (MySQL),
//! `mysql.roles_mapping` (MariaDB), else `information_schema.APPLICABLE_ROLES` for the
//! connection's own account.
//!
//! What never happens here:
//! - no password and no hash: never `authentication_string`, the `Password` column, the
//!   whole `Priv` document (MariaDB; of its `auth_or` alternatives only each plugin's
//!   name), `User_attributes` (MySQL keeps a second password hash there), `SHOW GRANTS` or
//!   `SHOW CREATE USER` (they print the hash);
//! - no account, role or host name in SQL text: every statement is one of the constants of
//!   [`ALL_SQL`] (a statement that is not listed is refused before it is sent) and names
//!   travel as bound parameters only, the `'name'@'host'` an `information_schema` grantee
//!   is compared to included;
//! - no name compared in a column's collation: several of these columns are case- or
//!   accent-insensitive while account names are not, so every bound name is compared byte
//!   for byte ([`is!`]) and `App` never gets what belongs to `app`;
//! - no write: every statement is a `SELECT` (`accounts::tests` classifies them all).
//!
//! Bounds: each statement carries its own `LIMIT`. Privileges: one row past the cap, so a
//! cut is known. Accounts: pages of [`PAGE`] rows after the last key, up to
//! [`MAX_ACCOUNTS`]; role grants of one account: as many as a session keeps; more of
//! either is an error, not a cut list. MySQL stops a statement after [`TIME_LIMIT`] by
//! itself (`MAX_EXECUTION_TIME`, a comment for MariaDB), and one `list` or `detail` as a
//! whole gets [`TIME_LIMIT`]: past it the statement that runs is interrupted, it and
//! nothing else on the connection (`Session::query_cancellable`, `KILL QUERY`), and the
//! call fails with [`TIMED_OUT`]. A cancel from outside (the session's canceller) ends the
//! call with `Cancelled` at the statement it interrupts. The driver checks every statement
//! before it is sent (one statement, under the session's `sql_mode` and client character
//! set): the constants are plain ASCII without `"`, `\` or `[`, so no mode changes their
//! reading.
//!
//! An account that may not read `mysql.*` gets its own account from `CURRENT_USER()` and
//! what `information_schema` shows it, with a [`Limitation`] for each part it cannot read,
//! never an error for the whole call. Tables the account has no privilege on are known
//! from `information_schema.TABLES` (which hides them) and are not queried; a refusal that
//! still comes back is recognised by the server's error number ([`is_denied`]), not by its
//! message, which follows the server's `lc_messages`.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use super::{
    AccountAttribute, AccountDetail, AccountKind, AccountList, AccountRef, AccountSummary,
    Limitation, MAX_PRIVILEGE_ROWS, PrivilegeRow, PrivilegeScope, RoleGrant,
};
use crate::driver::cancel::StatementCancel;
use crate::driver::query::{SqlParam, Statement};
use crate::driver::{ResultSet, Session};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::{CellValue, MAX_RESULT_ROWS};

/// One `list` or `detail`, all its statements together; also what MySQL gives each
/// statement (the `MAX_EXECUTION_TIME` of [`read!`], in milliseconds).
pub const TIME_LIMIT: Duration = Duration::from_secs(30);

/// How long the cancel of a statement that passed [`TIME_LIMIT`] may take.
const CANCEL_WAIT: Duration = Duration::from_secs(5);

/// The `Query` message of a `list` or `detail` that passed [`TIME_LIMIT`].
pub const TIMED_OUT: &str = "reading the accounts took too long";

/// Accounts read by one statement of a `list` (the `LIMIT` of [`in_order!`]).
pub const PAGE: usize = 5_000;

/// Accounts one `list` can return (spec U6 does not cap the list; this bounds it, like
/// the PostgreSQL half).
pub const MAX_ACCOUNTS: usize = 100_000;

/// Role grants one `detail` can return, each way (what a session keeps of one result).
pub const MAX_ROLE_GRANTS: usize = MAX_RESULT_ROWS;

/// The `Invalid` message of a `list` on a server with more than [`MAX_ACCOUNTS`] accounts,
/// and of a `detail` with more than [`MAX_ROLE_GRANTS`] role grants: `AccountList` and the
/// role lists have no "truncated" marker, and a list cut without a word would look
/// complete.
pub const TOO_MANY: &str = "too many accounts or role grants to list";

/// The `NotFound` message of `detail` (no name in it: a name is data).
pub const NO_ACCOUNT: &str = "account not found";

/// The `Invalid` message for a name or host with a NUL character.
pub const NUL_IN_NAME: &str = "an account name cannot contain a NUL character";

/// Longest account or role name (MariaDB: 128 characters; MySQL: 32) and host (255).
const MAX_NAME_CHARS: usize = 128;
const MAX_HOST_CHARS: usize = 255;

/// Default roles written in the `defaultRole` attribute (MySQL); more end with `…`.
const MAX_DEFAULT_ROLES: usize = 100;

/// Alternative authentications read from MariaDB's `auth_or` (their plugin names); a
/// longer chain ends with `…`.
const MAX_AUTH_ALTERNATIVES: usize = 5;

/// Built-in accounts (`system: true`), whatever their host.
const SYSTEM_ACCOUNTS: [&str; 4] = [
    "mysql.sys",
    "mysql.session",
    "mysql.infoschema",
    "mariadb.sys",
];

/// A statement of this file: a `SELECT` with MySQL's time limit as an optimizer hint.
macro_rules! read {
    ($($part:expr),+ $(,)?) => {
        concat!("SELECT /*+ MAX_EXECUTION_TIME(30000) */ ", $($part),+)
    };
}

/// A column that is the bound name, byte for byte: never in the column's collation (often
/// case- and accent-insensitive, and blind to trailing spaces). Every `?` of this file is
/// written by this macro, [`after!`] or [`is_not!`].
macro_rules! is {
    ($column:literal) => {
        concat!(
            "CAST(",
            $column,
            " AS BINARY) = CAST(CONVERT(? USING utf8mb4) AS BINARY)"
        )
    };
}

macro_rules! is_not {
    ($column:literal) => {
        concat!(
            "CAST(",
            $column,
            " AS BINARY) <> CAST(CONVERT(? USING utf8mb4) AS BINARY)"
        )
    };
}

/// A column after the bound name in byte order.
macro_rules! after {
    ($column:literal) => {
        concat!(
            "CAST(",
            $column,
            " AS BINARY) > CAST(CONVERT(? USING utf8mb4) AS BINARY)"
        )
    };
}

/// The rows of one page of a list: all of them when the first parameter is empty (the
/// first page), else the ones after the key `(a, b)` in the order of [`in_order!`]. Bound
/// as `start`, `a`, `a`, `b`. One statement for every page, so the text that pages is the
/// text every `list` runs.
macro_rules! past {
    ($a:literal, $b:literal) => {
        concat!(
            "(",
            is!("''"),
            " OR ",
            after!($a),
            " OR (",
            is!($a),
            " AND ",
            after!($b),
            "))"
        )
    };
}

/// One page of a list: [`PAGE`] rows in the byte order of the key `(a, b)`.
macro_rules! in_order {
    ($a:literal, $b:literal) => {
        concat!(
            " ORDER BY CAST(",
            $a,
            " AS BINARY), CAST(",
            $b,
            " AS BINARY) LIMIT 5000"
        )
    };
}

const CURRENT_ACCOUNT_SQL: &str = read!("CURRENT_USER() LIMIT 1");

/// The grant tables the connection's account has some privilege on (`information_schema`
/// hides the others).
const VISIBLE_TABLES_SQL: &str = read!(
    "TABLE_NAME FROM information_schema.TABLES \
     WHERE TABLE_SCHEMA = 'mysql' AND TABLE_NAME IN \
     ('user', 'global_priv', 'procs_priv', 'role_edges', 'default_roles', 'roles_mapping') \
     LIMIT 6"
);

const MYSQL_LIST_SQL: &str = read!(
    "User, Host, account_locked, password_expired FROM mysql.user WHERE ",
    past!("User", "Host"),
    in_order!("User", "Host")
);

/// MySQL has no role flag: a role is first an account that is granted to another one.
const MYSQL_GRANTED_ROLES_SQL: &str = read!(
    "FROM_USER, FROM_HOST FROM mysql.role_edges WHERE ",
    past!("FROM_USER", "FROM_HOST"),
    " GROUP BY FROM_USER, FROM_HOST",
    in_order!("FROM_USER", "FROM_HOST")
);

const MARIADB_LIST_SQL: &str = read!(
    "User, Host, JSON_VALUE(Priv, '$.is_role'), JSON_VALUE(Priv, '$.account_locked') \
     FROM mysql.global_priv WHERE ",
    past!("User", "Host"),
    in_order!("User", "Host")
);

/// MariaDB's `mysql.user` view, for an account that may read it but not the table under
/// it: every account, without its lock state.
const MARIADB_VIEW_LIST_SQL: &str = read!(
    "User, Host, is_role FROM mysql.user WHERE ",
    past!("User", "Host"),
    in_order!("User", "Host")
);

const MYSQL_ACCOUNT_SQL: &str = read!(
    "User, Host, plugin, account_locked, password_expired, \
     CAST(password_last_changed AS CHAR), password_lifetime, max_questions, max_updates, \
     max_connections, max_user_connections, ssl_type \
     FROM mysql.user WHERE ",
    is!("User"),
    " AND ",
    is!("Host"),
    " LIMIT 1"
);

/// `password_last_changed` twice: as stored (seconds since 1970; 0 = expired) and as a
/// date in the session's time zone, like MySQL's column.
const MARIADB_ACCOUNT_SQL: &str = read!(
    "User, Host, JSON_VALUE(Priv, '$.is_role'), JSON_VALUE(Priv, '$.plugin'), \
     JSON_VALUE(Priv, '$.account_locked'), JSON_VALUE(Priv, '$.password_last_changed'), \
     CAST(FROM_UNIXTIME(CAST(JSON_VALUE(Priv, '$.password_last_changed') AS UNSIGNED)) AS CHAR), \
     JSON_VALUE(Priv, '$.password_lifetime'), JSON_VALUE(Priv, '$.max_questions'), \
     JSON_VALUE(Priv, '$.max_updates'), JSON_VALUE(Priv, '$.max_connections'), \
     JSON_VALUE(Priv, '$.max_user_connections'), JSON_VALUE(Priv, '$.ssl_type'), \
     JSON_VALUE(Priv, '$.default_role'), JSON_VALUE(Priv, '$.max_statement_time') \
     FROM mysql.global_priv WHERE ",
    is!("User"),
    " AND ",
    is!("Host"),
    " LIMIT 1"
);

/// The alternative authentications of an account (`IDENTIFIED VIA a OR b`): the plugin
/// name of each of the first [`MAX_AUTH_ALTERNATIVES`] entries of `auth_or`, never its
/// string. A statement of its own: it is the only one with a `[`, which the driver
/// refuses under MariaDB's `sql_mode = MSSQL`, and the account is read without it then.
const MARIADB_AUTH_CHAIN_SQL: &str = read!(
    "JSON_VALUE(Priv, '$.auth_or[0].plugin'), JSON_VALUE(Priv, '$.auth_or[1].plugin'), \
     JSON_VALUE(Priv, '$.auth_or[2].plugin'), JSON_VALUE(Priv, '$.auth_or[3].plugin'), \
     JSON_VALUE(Priv, '$.auth_or[4].plugin') \
     FROM mysql.global_priv WHERE ",
    is!("User"),
    " AND ",
    is!("Host"),
    " LIMIT 1"
);

/// The same account through the view: what the view has of it.
const MARIADB_VIEW_ACCOUNT_SQL: &str = read!(
    "User, Host, is_role, plugin, password_expired, max_questions, max_updates, \
     max_connections, max_user_connections, ssl_type, default_role, max_statement_time \
     FROM mysql.user WHERE ",
    is!("User"),
    " AND ",
    is!("Host"),
    " LIMIT 1"
);

// The grantee of `information_schema` is `'name'@'host'`. A `USAGE` row (no privilege) is
// kept only when it carries the grant option.
const GLOBAL_PRIVILEGES_SQL: &str = read!(
    "PRIVILEGE_TYPE, IS_GRANTABLE FROM information_schema.USER_PRIVILEGES WHERE ",
    is!("GRANTEE"),
    " AND (PRIVILEGE_TYPE <> 'USAGE' OR IS_GRANTABLE = 'YES') \
     ORDER BY PRIVILEGE_TYPE LIMIT 5001"
);

/// Whether `information_schema` shows the connection's account the privileges of others:
/// it does with `SELECT` on the `mysql` database, else each account sees its own rows only
/// (a grant on `mysql.user` alone lists the accounts without their privileges).
const OTHERS_VISIBLE_SQL: &str = read!(
    "1 FROM information_schema.USER_PRIVILEGES WHERE ",
    is_not!("GRANTEE"),
    " LIMIT 1"
);

const DATABASE_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, PRIVILEGE_TYPE, IS_GRANTABLE \
     FROM information_schema.SCHEMA_PRIVILEGES WHERE ",
    is!("GRANTEE"),
    " ORDER BY TABLE_SCHEMA, PRIVILEGE_TYPE LIMIT 5001"
);

const TABLE_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, TABLE_NAME, PRIVILEGE_TYPE, IS_GRANTABLE \
     FROM information_schema.TABLE_PRIVILEGES WHERE ",
    is!("GRANTEE"),
    " ORDER BY TABLE_SCHEMA, TABLE_NAME, PRIVILEGE_TYPE LIMIT 5001"
);

const COLUMN_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, PRIVILEGE_TYPE, IS_GRANTABLE \
     FROM information_schema.COLUMN_PRIVILEGES WHERE ",
    is!("GRANTEE"),
    " ORDER BY TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, PRIVILEGE_TYPE LIMIT 5001"
);

/// `Routine_type`: `FUNCTION`, `PROCEDURE` (MariaDB also `PACKAGE`, `PACKAGE BODY`);
/// `Proc_priv` is a set: `Execute`, `Alter Routine`, `Grant`.
const ROUTINE_PRIVILEGES_SQL: &str = read!(
    "Db, Routine_name, Routine_type, Proc_priv FROM mysql.procs_priv WHERE ",
    is!("`User`"),
    " AND ",
    is!("`Host`"),
    " ORDER BY Db, Routine_name, Routine_type LIMIT 5001"
);

const MYSQL_MEMBER_OF_SQL: &str = read!(
    "FROM_USER, FROM_HOST, WITH_ADMIN_OPTION FROM mysql.role_edges WHERE ",
    is!("TO_USER"),
    " AND ",
    is!("TO_HOST"),
    " LIMIT 10001"
);

const MYSQL_MEMBERS_SQL: &str = read!(
    "TO_USER, TO_HOST, WITH_ADMIN_OPTION FROM mysql.role_edges WHERE ",
    is!("FROM_USER"),
    " AND ",
    is!("FROM_HOST"),
    " LIMIT 10001"
);

const MYSQL_DEFAULT_ROLES_SQL: &str = read!(
    "DEFAULT_ROLE_USER, DEFAULT_ROLE_HOST FROM mysql.default_roles WHERE ",
    is!("`USER`"),
    " AND ",
    is!("`HOST`"),
    " ORDER BY DEFAULT_ROLE_USER, DEFAULT_ROLE_HOST LIMIT 101"
);

/// The roles granted to the connection's own account, for one that may not read
/// `mysql.role_edges`. The roles granted to its roles are rows of another grantee, and
/// this grantee column is case- and accent-insensitive: byte for byte, or the roles of a
/// role named `App` would be listed as direct grants of the account `app`.
const MYSQL_OWN_ROLES_SQL: &str = read!(
    "ROLE_NAME, ROLE_HOST, IS_GRANTABLE FROM information_schema.APPLICABLE_ROLES WHERE ",
    is!("GRANTEE"),
    " AND ",
    is!("GRANTEE_HOST"),
    " LIMIT 10001"
);

const MARIADB_MEMBER_OF_SQL: &str = read!(
    "`Role`, Admin_option FROM mysql.roles_mapping WHERE ",
    is!("`User`"),
    " AND ",
    is!("`Host`"),
    " LIMIT 10001"
);

/// The grantees of a role: accounts, and roles (empty host).
const MARIADB_MEMBERS_SQL: &str = read!(
    "`User`, `Host`, Admin_option FROM mysql.roles_mapping WHERE ",
    is!("`Role`"),
    " LIMIT 10001"
);

/// The same as [`MYSQL_OWN_ROLES_SQL`]; MariaDB writes this grantee `name@host`.
const MARIADB_OWN_ROLES_SQL: &str = read!(
    "ROLE_NAME, IS_GRANTABLE FROM information_schema.APPLICABLE_ROLES WHERE ",
    is!("GRANTEE"),
    " LIMIT 10001"
);

/// Every statement this file runs (checked by `accounts::tests` and by the tests below);
/// [`Reads::query`] sends nothing else.
pub const ALL_SQL: &[&str] = &[
    CURRENT_ACCOUNT_SQL,
    VISIBLE_TABLES_SQL,
    MYSQL_LIST_SQL,
    MYSQL_GRANTED_ROLES_SQL,
    MARIADB_LIST_SQL,
    MARIADB_VIEW_LIST_SQL,
    MYSQL_ACCOUNT_SQL,
    MARIADB_ACCOUNT_SQL,
    MARIADB_AUTH_CHAIN_SQL,
    MARIADB_VIEW_ACCOUNT_SQL,
    OTHERS_VISIBLE_SQL,
    GLOBAL_PRIVILEGES_SQL,
    DATABASE_PRIVILEGES_SQL,
    TABLE_PRIVILEGES_SQL,
    COLUMN_PRIVILEGES_SQL,
    ROUTINE_PRIVILEGES_SQL,
    MYSQL_MEMBER_OF_SQL,
    MYSQL_MEMBERS_SQL,
    MYSQL_DEFAULT_ROLES_SQL,
    MYSQL_OWN_ROLES_SQL,
    MARIADB_MEMBER_OF_SQL,
    MARIADB_MEMBERS_SQL,
    MARIADB_OWN_ROLES_SQL,
];

/// MariaDB says so in its version (`11.4.4-MariaDB-ubu2404`), whatever driver the
/// connection form chose (spec U3).
pub fn is_mariadb(version: &str) -> bool {
    version.to_ascii_lowercase().contains("mariadb")
}

/// `CURRENT_USER()` is `name@host`; a host has no `@` (the servers refuse one), a name may.
fn split_current_user(s: &str) -> AccountRef {
    match s.rsplit_once('@') {
        Some((name, host)) => AccountRef {
            name: name.to_string(),
            host: Some(host.to_string()),
        },
        None => AccountRef {
            name: s.to_string(),
            host: None,
        },
    }
}

/// Whether the server refused a read for lack of privileges, by its error number (the
/// driver keeps it; the message follows the server's `lc_messages`): 1142 and 1143
/// (`SELECT command denied to user … for table | column …`), 1044, 1045 and 1227 (`Access
/// denied …`).
fn is_denied(e: &AppError) -> bool {
    matches!(e.code, Some(1142 | 1143 | 1044 | 1045 | 1227))
}

/// The server's own time limit stopped the statement: MySQL 3024 (the
/// `MAX_EXECUTION_TIME` of [`read!`]), MariaDB 1969 (`max_statement_time`, when the
/// server or the account has one).
fn is_server_timeout(e: &AppError) -> bool {
    matches!(e.code, Some(3024 | 1969))
}

fn unexpected() -> AppError {
    AppError::new(ErrorKind::Query, "unexpected value in a catalog row")
}

fn not_found() -> AppError {
    AppError::new(ErrorKind::NotFound, NO_ACCOUNT)
}

fn timed_out() -> AppError {
    AppError::new(ErrorKind::Query, TIMED_OUT)
}

fn too_many() -> AppError {
    AppError::new(ErrorKind::Invalid, TOO_MANY)
}

/// A catalog value as text; `None` for NULL (and for bytes, which no statement here
/// selects).
fn text(cell: Option<&CellValue>) -> Option<String> {
    match cell? {
        CellValue::Text(s)
        | CellValue::Json(s)
        | CellValue::Temporal(s)
        | CellValue::Decimal(s)
        | CellValue::BigInt(s) => Some(s.clone()),
        CellValue::LongText { preview, .. } => Some(preview.clone()),
        CellValue::Int(i) => Some(i.to_string()),
        CellValue::Float(f) => Some(f.to_string()),
        CellValue::Bool(b) => Some(b.to_string()),
        CellValue::Null | CellValue::Absent | CellValue::Bytes { .. } => None,
    }
}

fn cell(row: &[CellValue], i: usize) -> Option<String> {
    text(row.get(i))
}

/// A name the catalogs always hold: anything else is an error, not an empty name.
fn required(row: &[CellValue], i: usize) -> AppResult<String> {
    cell(row, i).ok_or_else(unexpected)
}

/// `Y` / `YES` (enum columns), `1` / `true` (a JSON boolean read by `JSON_VALUE`).
fn flag(value: Option<String>) -> bool {
    value.is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "y" | "yes" | "1" | "true"))
}

fn bool_text(b: bool) -> Option<String> {
    Some(b.to_string())
}

/// A resource limit: 0 (or nothing) is "no limit".
fn limit(value: Option<String>) -> Option<String> {
    value.filter(|v| v.parse::<f64>().map_or(!v.is_empty(), |n| n != 0.0))
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

fn attribute(key: &str, value: Option<String>) -> AccountAttribute {
    AccountAttribute {
        key: key.to_string(),
        value,
    }
}

fn is_system(name: &str, kind: AccountKind, mariadb: bool) -> bool {
    SYSTEM_ACCOUNTS.contains(&name) || (mariadb && kind == AccountKind::Role && name == "PUBLIC")
}

/// MySQL has no role flag. An account is a role when it is granted to another one, or
/// when it is as `CREATE ROLE` makes it: locked, with an expired password (a role nobody
/// received yet). An account an administrator locked and expired is one too: by the
/// contract a `User` can log in, and that one cannot.
fn mysql_kind(granted: bool, locked: bool, expired: bool) -> AccountKind {
    if granted || (locked && expired) {
        AccountKind::Role
    } else {
        AccountKind::User
    }
}

/// What `detail` is asked for must be a possible name before anything is sent: no NUL
/// (`Invalid`), and no longer than a server can store (`NotFound`: no such account).
fn check_account(a: &AccountRef) -> AppResult<()> {
    let host = a.host.as_deref().unwrap_or("");
    if a.name.contains('\0') || host.contains('\0') {
        return Err(AppError::new(ErrorKind::Invalid, NUL_IN_NAME));
    }
    if a.name.chars().count() > MAX_NAME_CHARS || host.chars().count() > MAX_HOST_CHARS {
        return Err(not_found());
    }
    Ok(())
}

/// The statements of one `list` or `detail`: one time budget, and the grant tables the
/// account can see.
struct Reads<'a> {
    s: &'a dyn Session,
    deadline: Instant,
    visible: HashSet<String>,
}

impl<'a> Reads<'a> {
    async fn start(s: &'a dyn Session) -> AppResult<Reads<'a>> {
        let mut reads = Reads {
            s,
            deadline: Instant::now() + TIME_LIMIT,
            visible: HashSet::new(),
        };
        let rs = reads.query(VISIBLE_TABLES_SQL, &[]).await?;
        reads.visible = rs
            .rows
            .iter()
            .filter_map(|row| cell(row, 0))
            .map(|table| table.to_ascii_lowercase())
            .collect();
        Ok(reads)
    }

    /// Runs one statement of [`ALL_SQL`] with its bound parameters. Past the deadline the
    /// statement is cancelled (`Session::query_cancellable`: only this statement, and only
    /// while it holds the connection) and then awaited to its end, never dropped half-read
    /// (the driver would skip its cleanup): the call fails with [`TIMED_OUT`], or with the
    /// statement's own error when the connection is lost. A cancel that cannot be sent
    /// leaves the statement to its own end (MySQL's time limit; MariaDB has none that is
    /// a plain read), as for every other read of the connection. The server's own time
    /// limit, when it wins the race, is [`TIMED_OUT`] too.
    async fn query(&self, sql: &'static str, params: &[&str]) -> AppResult<ResultSet> {
        if !ALL_SQL.contains(&sql) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "not a statement of the account catalog",
            ));
        }
        if Instant::now() >= self.deadline {
            return Err(timed_out());
        }
        let stmt = Statement {
            sql: sql.to_string(),
            params: params
                .iter()
                .map(|p| SqlParam::Text((*p).to_string()))
                .collect(),
        };
        let cancel = StatementCancel::default();
        let query = self.s.query_cancellable(&stmt, &cancel);
        tokio::pin!(query);
        match tokio::time::timeout_at(self.deadline, &mut query).await {
            Ok(Err(e)) if is_server_timeout(&e) => Err(timed_out()),
            Ok(out) => out,
            Err(_) => {
                // Still waiting for the connection: it will not run. Running: the driver
                // interrupts this statement and nothing else on the connection.
                cancel.request();
                let send = tokio::time::timeout(CANCEL_WAIT, cancel.send());
                let (_, out) = tokio::join!(send, &mut query);
                match out {
                    Err(e) if e.kind == ErrorKind::ConnectionLost => Err(e),
                    _ => Err(timed_out()),
                }
            }
        }
    }

    /// A source the account may be unable to read: `None` when `table` (of the `mysql`
    /// schema) is hidden from it or the server refuses the read; other errors stay errors.
    async fn optional(
        &self,
        table: &str,
        sql: &'static str,
        params: &[&str],
    ) -> AppResult<Option<ResultSet>> {
        if !self.visible.contains(table) {
            return Ok(None);
        }
        match self.query(sql, params).await {
            Ok(rs) => Ok(Some(rs)),
            Err(e) if is_denied(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// A whole list of accounts, read by pages of [`PAGE`] rows: `sql` (a [`past!`]
    /// statement) from the start, then after the last key read (the first two columns, in
    /// byte order) until a page is not full. `None` when `table` cannot be read; more
    /// than [`MAX_ACCOUNTS`] rows is refused.
    async fn pages(
        &self,
        table: &str,
        sql: &'static str,
    ) -> AppResult<Option<Vec<Vec<CellValue>>>> {
        let mut rows: Vec<Vec<CellValue>> = Vec::new();
        let mut last: Option<(String, String)> = None;
        loop {
            // An empty first parameter: from the start.
            let after = match &last {
                None => ["", "", "", ""],
                Some((user, host)) => ["-", user.as_str(), user.as_str(), host.as_str()],
            };
            let Some(page) = self.optional(table, sql, &after).await? else {
                return Ok(None);
            };
            let full = page.truncated || page.rows.len() >= PAGE;
            for row in page.rows {
                let key = (required(&row, 0)?, required(&row, 1)?);
                // Strictly forward, whatever the server answers: each page starts after
                // the last key, so the read ends and no account comes twice.
                let forward = last.as_ref().is_none_or(|(user, host)| {
                    (user.as_bytes(), host.as_bytes()) < (key.0.as_bytes(), key.1.as_bytes())
                });
                if !forward {
                    return Err(unexpected());
                }
                last = Some(key);
                rows.push(row);
            }
            if rows.len() > MAX_ACCOUNTS {
                return Err(too_many());
            }
            if !full {
                return Ok(Some(rows));
            }
        }
    }

    async fn current_account(&self) -> AppResult<AccountRef> {
        let rs = self.query(CURRENT_ACCOUNT_SQL, &[]).await?;
        let me = rs.rows.first().and_then(|row| cell(row, 0));
        Ok(split_current_user(&me.ok_or_else(unexpected)?))
    }
}

/// The rows of a list of role grants, which must be whole: more than one result keeps is
/// refused, since the list would be cut.
fn all_rows(rs: &ResultSet) -> AppResult<&[Vec<CellValue>]> {
    if rs.truncated || rs.rows.len() > MAX_ROLE_GRANTS {
        return Err(too_many());
    }
    Ok(&rs.rows)
}

/// The order of every list of accounts: by name without regard to case (`Admin`, `app`,
/// `Zed`, as the PostgreSQL half sorts), then exactly, then by host.
fn order(a: &AccountRef) -> (String, &str, Option<&str>) {
    (a.name.to_lowercase(), a.name.as_str(), a.host.as_deref())
}

fn sorted(mut accounts: Vec<AccountSummary>) -> Vec<AccountSummary> {
    accounts.sort_by(|a, b| order(&a.account).cmp(&order(&b.account)));
    accounts
}

fn sorted_grants(mut grants: Vec<RoleGrant>) -> Vec<RoleGrant> {
    grants.sort_by(|a, b| order(&a.role).cmp(&order(&b.role)));
    grants
}

/// The accounts of the server: `mysql.user` (MySQL), `mysql.global_priv` or else the
/// `mysql.user` view (MariaDB), sorted by name then host; only the connection's own
/// account, with `OwnAccountOnly`, when it may read none of them.
pub async fn list(s: &dyn Session) -> AppResult<AccountList> {
    let mariadb = is_mariadb(&s.server_version());
    let reads = Reads::start(s).await?;
    let me = reads.current_account().await?;

    let mut rows = if mariadb {
        reads.pages("global_priv", MARIADB_LIST_SQL).await?
    } else {
        reads.pages("user", MYSQL_LIST_SQL).await?
    };
    if mariadb && rows.is_none() {
        rows = reads.pages("user", MARIADB_VIEW_LIST_SQL).await?;
    }
    let Some(rows) = rows else {
        return Ok(AccountList {
            accounts: vec![AccountSummary {
                system: is_system(&me.name, AccountKind::User, mariadb),
                account: me,
                kind: AccountKind::User,
                locked: false,
            }],
            limitations: vec![Limitation::OwnAccountOnly],
        });
    };

    let mut accounts = Vec::with_capacity(rows.len());
    let mut limitations = Vec::new();
    if mariadb {
        // `User`, `Host`, the role flag, and the lock (the table only: the view has none).
        for row in &rows {
            let (name, host) = (required(row, 0)?, required(row, 1)?);
            let kind = if flag(cell(row, 2)) {
                AccountKind::Role
            } else {
                AccountKind::User
            };
            accounts.push(AccountSummary {
                system: is_system(&name, kind, true),
                account: AccountRef {
                    name,
                    // A role has no host (an empty one in the table).
                    host: (kind == AccountKind::User).then_some(host),
                },
                kind,
                locked: flag(cell(row, 3)),
            });
        }
    } else {
        let mut roles: HashSet<(String, String)> = HashSet::new();
        match reads.pages("role_edges", MYSQL_GRANTED_ROLES_SQL).await? {
            Some(granted) => {
                for row in &granted {
                    roles.insert((required(row, 0)?, required(row, 1)?));
                }
            }
            None => limitations.push(Limitation::RolesHidden),
        }
        for row in &rows {
            let key = (required(row, 0)?, required(row, 1)?);
            let locked = flag(cell(row, 2));
            let kind = mysql_kind(roles.contains(&key), locked, flag(cell(row, 3)));
            let (name, host) = key;
            accounts.push(AccountSummary {
                system: is_system(&name, kind, false),
                account: AccountRef {
                    name,
                    host: Some(host),
                },
                kind,
                locked,
            });
        }
    }
    Ok(AccountList {
        accounts: sorted(accounts),
        limitations,
    })
}

/// Attributes, roles and privileges of `a`, with at most `MAX_PRIVILEGE_ROWS` privileges
/// (`truncated` past it). `NotFound` when the server has no such account or does not show
/// it to the connection's account.
pub async fn detail(s: &dyn Session, a: &AccountRef) -> AppResult<AccountDetail> {
    detail_capped(s, a, MAX_PRIVILEGE_ROWS).await
}

/// An account as its attribute source shows it.
struct Found {
    /// The server's own spelling of the name and host (what the other tables hold).
    user: String,
    host: String,
    /// `None` on MySQL, where a role is first known by its members.
    kind: Option<AccountKind>,
    /// MySQL: as `CREATE ROLE` leaves an account (see [`mysql_kind`]).
    role_like: bool,
    /// Without `defaultRole` on MySQL (another table).
    attributes: Vec<AccountAttribute>,
    /// MariaDB: the `defaultRole` and `maxStatementTime` values, after the common keys.
    tail: Vec<AccountAttribute>,
}

fn mysql_found(row: &[CellValue]) -> AppResult<Found> {
    let (locked, expired) = (flag(cell(row, 3)), flag(cell(row, 4)));
    Ok(Found {
        user: required(row, 0)?,
        host: required(row, 1)?,
        kind: None,
        role_like: locked && expired,
        attributes: vec![
            // The first factor's plugin (the others are in `User_attributes`, never read).
            attribute("authPlugin", non_empty(cell(row, 2))),
            attribute("locked", bool_text(locked)),
            attribute("passwordExpired", bool_text(expired)),
            attribute("passwordLastChanged", cell(row, 5)),
            // NULL: the server's default policy; 0: never expires.
            attribute("passwordLifetime", cell(row, 6)),
            attribute("maxQueriesPerHour", limit(cell(row, 7))),
            attribute("maxUpdatesPerHour", limit(cell(row, 8))),
            attribute("maxConnectionsPerHour", limit(cell(row, 9))),
            attribute("maxUserConnections", limit(cell(row, 10))),
            attribute(
                "ssl",
                non_empty(cell(row, 11)).map(|t| t.to_ascii_uppercase()),
            ),
        ],
        tail: Vec::new(),
    })
}

/// The plugins an account may authenticate with, `a OR b` in the order of
/// `IDENTIFIED VIA a OR b`: `top` is the account's own `plugin`, `alternatives` the plugin
/// of each `auth_or` entry. That array holds every authentication of the chain in order,
/// one of them as an empty object standing for the account's own (`plugin` and
/// `authentication_string` beside `auth_or`); an entry without a plugin is therefore that
/// one, or the end of the array.
fn auth_chain(top: Option<String>, alternatives: &[Option<String>]) -> Option<String> {
    let Some(last) = alternatives.iter().rposition(Option::is_some) else {
        return top;
    };
    // The account's own place: the gap before the last named entry, else right after it.
    let own = alternatives[..last]
        .iter()
        .position(Option::is_none)
        .unwrap_or(last + 1);
    let mut names: Vec<String> = Vec::new();
    for i in 0..=last.max(own) {
        let name = if i == own {
            top.clone()
        } else {
            alternatives.get(i).cloned().flatten()
        };
        names.extend(name);
    }
    // Every entry read has a plugin: the chain may go on.
    if alternatives.iter().all(Option::is_some) {
        names.push("…".to_string());
    }
    Some(names.join(" OR "))
}

/// MariaDB's `ssl_type`: a number in `Priv`, a word in the view.
fn mariadb_ssl(value: Option<String>) -> Option<String> {
    value.and_then(|t| match t.trim() {
        "" | "0" => None,
        "1" => Some("ANY".to_string()),
        "2" => Some("X509".to_string()),
        "3" => Some("SPECIFIED".to_string()),
        other => Some(other.to_ascii_uppercase()),
    })
}

fn mariadb_kind(is_role: Option<String>) -> AccountKind {
    if flag(is_role) {
        AccountKind::Role
    } else {
        AccountKind::User
    }
}

fn mariadb_found(row: &[CellValue], chain: &[CellValue]) -> AppResult<Found> {
    // 0 marks an expired password; then there is no date of a last change.
    let changed = cell(row, 5);
    let expired = changed.as_deref().is_some_and(|c| c.trim() == "0");
    let alternatives: Vec<Option<String>> = (0..MAX_AUTH_ALTERNATIVES)
        .map(|i| non_empty(cell(chain, i)))
        .collect();
    Ok(Found {
        user: required(row, 0)?,
        host: required(row, 1)?,
        kind: Some(mariadb_kind(cell(row, 2))),
        role_like: false,
        attributes: vec![
            attribute(
                "authPlugin",
                auth_chain(non_empty(cell(row, 3)), &alternatives),
            ),
            attribute("locked", bool_text(flag(cell(row, 4)))),
            attribute("passwordExpired", bool_text(expired)),
            attribute(
                "passwordLastChanged",
                if expired || changed.is_none() {
                    None
                } else {
                    cell(row, 6)
                },
            ),
            // Absent or -1: the server's default policy; 0: never expires.
            attribute(
                "passwordLifetime",
                cell(row, 7).filter(|d| d.trim() != "-1"),
            ),
            attribute("maxQueriesPerHour", limit(cell(row, 8))),
            attribute("maxUpdatesPerHour", limit(cell(row, 9))),
            attribute("maxConnectionsPerHour", limit(cell(row, 10))),
            attribute("maxUserConnections", limit(cell(row, 11))),
            attribute("ssl", mariadb_ssl(cell(row, 12))),
        ],
        tail: vec![
            attribute("defaultRole", non_empty(cell(row, 13))),
            attribute("maxStatementTime", limit(cell(row, 14))),
        ],
    })
}

/// The account through MariaDB's `mysql.user` view: no `locked`, `passwordLastChanged` or
/// `passwordLifetime` key (the view has none of them), and the first plugin only.
fn mariadb_view_found(row: &[CellValue]) -> AppResult<Found> {
    Ok(Found {
        user: required(row, 0)?,
        host: required(row, 1)?,
        kind: Some(mariadb_kind(cell(row, 2))),
        role_like: false,
        attributes: vec![
            attribute("authPlugin", non_empty(cell(row, 3))),
            attribute("passwordExpired", bool_text(flag(cell(row, 4)))),
            attribute("maxQueriesPerHour", limit(cell(row, 5))),
            attribute("maxUpdatesPerHour", limit(cell(row, 6))),
            attribute("maxConnectionsPerHour", limit(cell(row, 7))),
            attribute("maxUserConnections", limit(cell(row, 8))),
            attribute("ssl", mariadb_ssl(cell(row, 9))),
        ],
        tail: vec![
            attribute("defaultRole", non_empty(cell(row, 10))),
            attribute("maxStatementTime", limit(cell(row, 11))),
        ],
    })
}

/// Privilege rows up to the cap; one more sets `truncated` and nothing else is read.
struct Capped {
    rows: Vec<PrivilegeRow>,
    cap: usize,
    truncated: bool,
}

impl Capped {
    fn new(cap: usize) -> Self {
        Capped {
            rows: Vec::new(),
            cap,
            truncated: false,
        }
    }

    fn push(&mut self, row: PrivilegeRow) {
        if self.rows.len() < self.cap {
            self.rows.push(row);
        } else {
            self.truncated = true;
        }
    }
}

/// One row of an `information_schema` privilege table: the object's parts, the column
/// (`Column` scope), the privilege, `IS_GRANTABLE`.
fn privilege_row(scope: PrivilegeScope, row: &[CellValue]) -> AppResult<PrivilegeRow> {
    let parts = match scope {
        PrivilegeScope::Global => 0,
        PrivilegeScope::Database => 1,
        _ => 2,
    };
    let object = (0..parts)
        .map(|i| required(row, i))
        .collect::<AppResult<Vec<_>>>()?;
    let mut next = parts;
    let column = if scope == PrivilegeScope::Column {
        next += 1;
        Some(required(row, parts)?)
    } else {
        None
    };
    Ok(PrivilegeRow {
        scope,
        object: (parts > 0).then(|| object.join(".")),
        column,
        privilege: required(row, next)?,
        grantable: flag(cell(row, next + 1)),
        via: None,
    })
}

/// The rows of one `mysql.procs_priv` row (`Db`, `Routine_name`, `Routine_type`,
/// `Proc_priv`): one per privilege of the set, `Grant` being their grant option (alone, a
/// `USAGE` row with it). The object says which routine it is (`shop.total (function)`): a
/// function and a procedure may share a name.
fn routine_rows(row: &[CellValue]) -> AppResult<Vec<PrivilegeRow>> {
    let mut object = format!("{}.{}", required(row, 0)?, required(row, 1)?);
    if let Some(kind) = non_empty(cell(row, 2)) {
        object.push_str(&format!(" ({})", kind.to_ascii_lowercase()));
    }
    let set = cell(row, 3).unwrap_or_default();
    let all: Vec<&str> = set
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let grantable = all.iter().any(|p| p.eq_ignore_ascii_case("grant"));
    let mut privileges: Vec<String> = all
        .iter()
        .filter(|p| !p.eq_ignore_ascii_case("grant"))
        .map(|p| p.to_ascii_uppercase())
        .collect();
    if privileges.is_empty() && grantable {
        privileges.push("USAGE".to_string());
    }
    Ok(privileges
        .into_iter()
        .map(|privilege| PrivilegeRow {
            scope: PrivilegeScope::Routine,
            object: Some(object.clone()),
            column: None,
            privilege,
            grantable,
            via: None,
        })
        .collect())
}

/// `detail` with another cap on the privilege rows (tests).
///
/// `OwnAccountOnly` in a detail: the account catalog is not readable. For the connection's
/// own account its attributes are missing; for another account (seen through a grant on
/// the account table alone) its `information_schema` privileges are, and the empty list
/// must not be read as "no privilege". `GlobalPrivilegesHidden`: a MariaDB role, whose
/// global privileges `information_schema` does not list (they are a bit mask in `Priv`,
/// not decoded here).
pub(crate) async fn detail_capped(
    s: &dyn Session,
    a: &AccountRef,
    cap: usize,
) -> AppResult<AccountDetail> {
    check_account(a)?;
    let mariadb = is_mariadb(&s.server_version());
    let reads = Reads::start(s).await?;
    let me = reads.current_account().await?;
    let asked_host = a.host.as_deref().unwrap_or("");
    let asked = [a.name.as_str(), asked_host];
    let my_host = me.host.clone().unwrap_or_default();
    // What stays unread for lack of privileges (the limitations of the answer).
    let (mut own_only, mut roles_hidden, mut routines_hidden) = (false, false, false);

    // The account and its attributes.
    let first = |rs: &ResultSet| rs.rows.first().cloned().ok_or_else(not_found);
    let mut found = None;
    if !mariadb {
        if let Some(rs) = reads.optional("user", MYSQL_ACCOUNT_SQL, &asked).await? {
            found = Some(mysql_found(&first(&rs)?)?);
        }
    } else if let Some(rs) = reads
        .optional("global_priv", MARIADB_ACCOUNT_SQL, &asked)
        .await?
    {
        let row = first(&rs)?;
        // The other plugins of an `OR` chain; without them (the driver refuses the
        // statement under `sql_mode = MSSQL`), the account's own plugin alone.
        let chain = match reads.query(MARIADB_AUTH_CHAIN_SQL, &asked).await {
            Ok(rs) => rs.rows.into_iter().next().unwrap_or_default(),
            Err(e) if e.kind == ErrorKind::Invalid || is_denied(&e) => Vec::new(),
            Err(e) => return Err(e),
        };
        found = Some(mariadb_found(&row, &chain)?);
    } else if let Some(rs) = reads
        .optional("user", MARIADB_VIEW_ACCOUNT_SQL, &asked)
        .await?
    {
        found = Some(mariadb_view_found(&first(&rs)?)?);
    }
    let found = match found {
        Some(found) => found,
        // The account list is not readable: only the connection's own account is known
        // to exist, and its attributes stay unread.
        None => {
            if a.name != me.name || asked_host != my_host {
                return Err(not_found());
            }
            own_only = true;
            Found {
                user: me.name.clone(),
                host: my_host.clone(),
                kind: mariadb.then_some(AccountKind::User),
                role_like: false,
                attributes: Vec::new(),
                tail: Vec::new(),
            }
        }
    };
    let Found {
        user,
        host,
        kind,
        role_like,
        mut attributes,
        tail,
    } = found;
    let own = user == me.name && host == my_host;
    let account_params = [user.as_str(), host.as_str()];

    // Roles: the grant tables, else what `information_schema` says of the own account.
    let mut member_of: Vec<RoleGrant> = Vec::new();
    let mut members: Vec<RoleGrant> = Vec::new();
    if mariadb {
        match reads
            .optional("roles_mapping", MARIADB_MEMBER_OF_SQL, &account_params)
            .await?
        {
            Some(rs) => {
                for row in all_rows(&rs)? {
                    member_of.push(RoleGrant {
                        role: AccountRef {
                            name: required(row, 0)?,
                            host: None,
                        },
                        admin: flag(cell(row, 1)),
                    });
                }
                if kind == Some(AccountKind::Role) {
                    match reads
                        .optional("roles_mapping", MARIADB_MEMBERS_SQL, &[user.as_str()])
                        .await?
                    {
                        Some(rs) => {
                            for row in all_rows(&rs)? {
                                // An empty host: the grantee is a role.
                                let host = required(row, 1)?;
                                members.push(RoleGrant {
                                    role: AccountRef {
                                        name: required(row, 0)?,
                                        host: (!host.is_empty()).then_some(host),
                                    },
                                    admin: flag(cell(row, 2)),
                                });
                            }
                        }
                        None => roles_hidden = true,
                    }
                }
            }
            None if own => {
                let grantee = format!("{user}@{host}");
                let rs = reads
                    .query(MARIADB_OWN_ROLES_SQL, &[grantee.as_str()])
                    .await?;
                for row in all_rows(&rs)? {
                    member_of.push(RoleGrant {
                        role: AccountRef {
                            name: required(row, 0)?,
                            host: None,
                        },
                        admin: flag(cell(row, 1)),
                    });
                }
            }
            None => roles_hidden = true,
        }
    } else {
        let edge = |row: &[CellValue]| -> AppResult<RoleGrant> {
            Ok(RoleGrant {
                role: AccountRef {
                    name: required(row, 0)?,
                    host: Some(required(row, 1)?),
                },
                admin: flag(cell(row, 2)),
            })
        };
        match reads
            .optional("role_edges", MYSQL_MEMBER_OF_SQL, &account_params)
            .await?
        {
            Some(rs) => {
                for row in all_rows(&rs)? {
                    member_of.push(edge(row)?);
                }
                match reads
                    .optional("role_edges", MYSQL_MEMBERS_SQL, &account_params)
                    .await?
                {
                    Some(rs) => {
                        for row in all_rows(&rs)? {
                            members.push(edge(row)?);
                        }
                    }
                    None => roles_hidden = true,
                }
            }
            None if own => {
                let rs = reads.query(MYSQL_OWN_ROLES_SQL, &account_params).await?;
                for row in all_rows(&rs)? {
                    member_of.push(edge(row)?);
                }
                // `APPLICABLE_ROLES` shows what the account is granted, never who it is
                // granted to: an empty `members` would read as "no account is a member".
                roles_hidden = true;
            }
            None => roles_hidden = true,
        }
        // The default roles: an attribute, absent when their table cannot be read.
        if let Some(rs) = reads
            .optional("default_roles", MYSQL_DEFAULT_ROLES_SQL, &account_params)
            .await?
            && !attributes.is_empty()
        {
            let mut roles = Vec::new();
            for row in rs.rows.iter().take(MAX_DEFAULT_ROLES) {
                roles.push(format!("{}@{}", required(row, 0)?, required(row, 1)?));
            }
            if rs.rows.len() > MAX_DEFAULT_ROLES {
                roles.push("…".to_string());
            }
            attributes.push(attribute(
                "defaultRole",
                (!roles.is_empty()).then(|| roles.join(", ")),
            ));
        }
    }
    attributes.extend(tail);
    let kind = kind.unwrap_or_else(|| mysql_kind(!members.is_empty(), role_like, role_like));

    // Privileges, scope after scope until the cap. `information_schema` writes a grantee
    // `'name'@'host'` with nothing escaped (a role of MariaDB: an empty host).
    let grantee = format!("'{user}'@'{host}'");
    let mut privileges = Capped::new(cap);
    // Another account's rows are there only for an account that may read the `mysql`
    // database: without them the privileges are unknown, not empty.
    if !own {
        let my_grantee = format!("'{}'@'{}'", me.name, my_host);
        let others = reads
            .query(OTHERS_VISIBLE_SQL, &[my_grantee.as_str()])
            .await?;
        own_only = others.rows.is_empty();
    }
    let scopes = [
        (PrivilegeScope::Global, GLOBAL_PRIVILEGES_SQL),
        (PrivilegeScope::Database, DATABASE_PRIVILEGES_SQL),
        (PrivilegeScope::Table, TABLE_PRIVILEGES_SQL),
        (PrivilegeScope::Column, COLUMN_PRIVILEGES_SQL),
    ];
    for (scope, sql) in scopes {
        if privileges.truncated || (own_only && !own) {
            break;
        }
        let rs = reads.query(sql, &[grantee.as_str()]).await?;
        for row in &rs.rows {
            privileges.push(privilege_row(scope, row)?);
        }
    }
    if !privileges.truncated {
        match reads
            .optional("procs_priv", ROUTINE_PRIVILEGES_SQL, &account_params)
            .await?
        {
            Some(rs) => {
                for row in &rs.rows {
                    for privilege in routine_rows(row)? {
                        privileges.push(privilege);
                    }
                }
            }
            None => routines_hidden = true,
        }
    }
    // A role of MariaDB has no host, and `information_schema.USER_PRIVILEGES` lists the
    // global privileges of accounts only: whatever the role holds on `*.*` is not above.
    let mariadb_role = mariadb && kind == AccountKind::Role;
    let limitations = [
        (own_only, Limitation::OwnAccountOnly),
        (roles_hidden, Limitation::RolesHidden),
        (routines_hidden, Limitation::RoutinesHidden),
        (mariadb_role, Limitation::GlobalPrivilegesHidden),
    ]
    .into_iter()
    .filter_map(|(set, limitation)| set.then_some(limitation))
    .collect();

    Ok(AccountDetail {
        account: AccountRef {
            name: user,
            host: if mariadb_role { None } else { Some(host) },
        },
        kind,
        attributes,
        truncated: privileges.truncated,
        member_of: sorted_grants(member_of),
        members: sorted_grants(members),
        privileges: privileges.rows,
        database: None,
        limitations,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::super::secrets_in;
    use super::*;
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::meta::TableInfo;
    use crate::driver::{
        Canceller, DbObject, Dialect, ObjectRef, RowCount, SessionBase, StatementOutcome,
    };
    use crate::safety::{StatementClass, classify};

    const MYSQL: &str = "8.4.3";
    const MARIADB: &str = "11.4.4-MariaDB-ubu2404";
    const HEAD: &str = "SELECT /*+ MAX_EXECUTION_TIME(30000) */ ";

    type Answer = Box<dyn Fn(&Statement) -> AppResult<ResultSet> + Send + Sync>;

    /// A session that answers each statement from a closure and records what it was sent.
    struct Fake {
        version: &'static str,
        answer: Answer,
        sent: Mutex<Vec<Statement>>,
        /// Every statement waits for the canceller, then ends like an interrupted one.
        hangs: bool,
        /// The connection is busy with something else: no statement gets it.
        queued: bool,
        cancel: Arc<tokio::sync::Notify>,
        cancels: Arc<AtomicUsize>,
    }

    fn fake(
        version: &'static str,
        answer: impl Fn(&Statement) -> AppResult<ResultSet> + Send + Sync + 'static,
    ) -> Fake {
        Fake {
            version,
            answer: Box::new(answer),
            sent: Mutex::new(Vec::new()),
            hangs: false,
            queued: false,
            cancel: Arc::default(),
            cancels: Arc::default(),
        }
    }

    impl Fake {
        fn sent(&self) -> Vec<Statement> {
            self.sent.lock().unwrap().clone()
        }
    }

    struct FakeCanceller {
        cancel: Arc<tokio::sync::Notify>,
        cancels: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Canceller for FakeCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.cancels.fetch_add(1, Ordering::SeqCst);
            self.cancel.notify_one();
            Ok(())
        }
    }

    fn stub<T>() -> AppResult<T> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }

    #[async_trait]
    impl SessionBase for Fake {
        fn server_version(&self) -> String {
            self.version.to_string()
        }
        async fn list_schemas(&self) -> AppResult<Vec<String>> {
            stub()
        }
        async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<DbObject>> {
            stub()
        }
        async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
            stub()
        }
        fn canceller(&self) -> Arc<dyn Canceller> {
            Arc::new(FakeCanceller {
                cancel: self.cancel.clone(),
                cancels: self.cancels.clone(),
            })
        }
        async fn close(&self) -> AppResult<()> {
            Ok(())
        }
        async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
            stub()
        }
        async fn list_databases(&self) -> AppResult<Vec<String>> {
            stub()
        }
    }

    #[async_trait]
    impl Session for Fake {
        fn dialect(&self) -> Dialect {
            Dialect::MySql
        }
        async fn query(&self, stmt: &Statement) -> AppResult<ResultSet> {
            self.sent.lock().unwrap().push(stmt.clone());
            if self.hangs {
                self.cancel.notified().await;
                return Err(AppError::new(ErrorKind::Cancelled, "query cancelled"));
            }
            (self.answer)(stmt)
        }
        /// As a driver does: wait for the connection, arm the cancel, run, disarm.
        async fn query_cancellable(
            &self,
            stmt: &Statement,
            cancel: &StatementCancel,
        ) -> AppResult<ResultSet> {
            while self.queued && !cancel.is_requested() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            cancel.arm(self.canceller())?;
            let out = self.query(stmt).await;
            cancel.disarm().await;
            out
        }
        async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
            stub()
        }
        async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
            stub()
        }
        async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
            stub()
        }
        async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
            stub()
        }
        async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
            stub()
        }
        async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
            stub()
        }
    }

    fn t(s: &str) -> CellValue {
        CellValue::Text(s.to_string())
    }

    fn cells(rows: Vec<Vec<CellValue>>) -> ResultSet {
        ResultSet {
            columns: vec![],
            rows,
            truncated: false,
        }
    }

    /// Text rows; `"\0"` stands for NULL.
    fn rows(rows: &[&[&str]]) -> ResultSet {
        cells(
            rows.iter()
                .map(|row| {
                    row.iter()
                        .map(|v| if *v == "\0" { CellValue::Null } else { t(v) })
                        .collect()
                })
                .collect(),
        )
    }

    fn acc(name: &str, host: Option<&str>) -> AccountRef {
        AccountRef {
            name: name.to_string(),
            host: host.map(str::to_string),
        }
    }

    fn param(stmt: &Statement, i: usize) -> String {
        match &stmt.params[i] {
            SqlParam::Text(t) => t.clone(),
            SqlParam::Bytes(_) => panic!("a bytes parameter"),
        }
    }

    /// The server's refusal (error 1142), in the language of a French `lc_messages`.
    fn denied(table: &str) -> AppResult<ResultSet> {
        Err(AppError::new(
            ErrorKind::Query,
            format!(
                "La commande 'SELECT' est interdite à l'utilisateur: 'app'@'%' sur la table '{table}'"
            ),
        )
        .with_code(1142))
    }

    /// A MySQL server seen by an account with every right: `root@%`, an account `app@%`
    /// member of the role `readers@%`, a role `writers@%` nobody received yet; any other
    /// account asked for exists, bare. The list comes in the byte order of its key.
    fn mysql_server(stmt: &Statement) -> AppResult<ResultSet> {
        Ok(match stmt.sql.as_str() {
            CURRENT_ACCOUNT_SQL => rows(&[&["root@%"]]),
            VISIBLE_TABLES_SQL => rows(&[
                &["user"],
                &["procs_priv"],
                &["role_edges"],
                &["default_roles"],
            ]),
            MYSQL_LIST_SQL => rows(&[
                &["app", "%", "N", "N"],
                &["app", "localhost", "Y", "N"],
                &["mysql.sys", "localhost", "Y", "N"],
                &["readers", "%", "N", "N"],
                &["root", "%", "N", "N"],
                &["writers", "%", "Y", "Y"],
                &["zed", "%", "N", "Y"],
            ]),
            MYSQL_GRANTED_ROLES_SQL => rows(&[&["readers", "%"]]),
            MYSQL_ACCOUNT_SQL if param(stmt, 0) == "app" => cells(vec![vec![
                t("app"),
                t("%"),
                t("caching_sha2_password"),
                t("N"),
                t("Y"),
                CellValue::Temporal("2026-12-01 10:00:00".into()),
                CellValue::Null,
                CellValue::Int(10),
                CellValue::Int(0),
                CellValue::Int(0),
                CellValue::Int(3),
                t("ANY"),
            ]]),
            MYSQL_ACCOUNT_SQL => cells(vec![vec![
                t(&param(stmt, 0)),
                t(&param(stmt, 1)),
                t(""),
                t("Y"),
                t("N"),
                CellValue::Null,
                CellValue::Int(0),
                CellValue::Int(0),
                CellValue::Int(0),
                CellValue::Int(0),
                CellValue::Int(0),
                t(""),
            ]]),
            MYSQL_MEMBER_OF_SQL if param(stmt, 0) == "app" => rows(&[&["readers", "%", "Y"]]),
            MYSQL_MEMBERS_SQL if param(stmt, 0) == "readers" => rows(&[&["app", "%", "Y"]]),
            MYSQL_DEFAULT_ROLES_SQL if param(stmt, 0) == "app" => rows(&[&["readers", "%"]]),
            OTHERS_VISIBLE_SQL => {
                assert_eq!(param(stmt, 0), "'root'@'%'");
                rows(&[&["1"]])
            }
            GLOBAL_PRIVILEGES_SQL if param(stmt, 0) == "'app'@'%'" => {
                rows(&[&["PROCESS", "NO"], &["USAGE", "YES"]])
            }
            DATABASE_PRIVILEGES_SQL if param(stmt, 0) == "'app'@'%'" => {
                rows(&[&["shop", "SELECT", "YES"], &["shop\\_%", "INSERT", "NO"]])
            }
            TABLE_PRIVILEGES_SQL if param(stmt, 0) == "'app'@'%'" => {
                rows(&[&["shop", "orders", "INSERT", "NO"]])
            }
            COLUMN_PRIVILEGES_SQL if param(stmt, 0) == "'app'@'%'" => {
                rows(&[&["shop", "orders", "total", "UPDATE", "NO"]])
            }
            ROUTINE_PRIVILEGES_SQL if param(stmt, 0) == "app" => rows(&[
                &["shop", "audit", "PROCEDURE", "Grant"],
                &[
                    "shop",
                    "close_day",
                    "PROCEDURE",
                    "Execute,Alter Routine,Grant",
                ],
                &["shop", "total", "FUNCTION", "Execute"],
                &["shop", "total", "PROCEDURE", "Execute"],
            ]),
            _ => rows(&[]),
        })
    }

    /// The MariaDB twin: the role `readers` has no host.
    fn mariadb_server(stmt: &Statement) -> AppResult<ResultSet> {
        Ok(match stmt.sql.as_str() {
            CURRENT_ACCOUNT_SQL => rows(&[&["root@%"]]),
            VISIBLE_TABLES_SQL => rows(&[
                &["user"],
                &["global_priv"],
                &["procs_priv"],
                &["roles_mapping"],
            ]),
            MARIADB_LIST_SQL => rows(&[
                &["PUBLIC", "", "1", "\0"],
                &["app", "%", "\0", "1"],
                &["mariadb.sys", "localhost", "\0", "1"],
                &["readers", "", "1", "\0"],
                &["root", "%", "\0", "\0"],
            ]),
            MARIADB_ACCOUNT_SQL if param(stmt, 0) == "app" && param(stmt, 1) == "%" => rows(&[&[
                "app",
                "%",
                "\0",
                "mysql_native_password",
                "1",
                "1764583200",
                "2025-12-01 10:00:00",
                "90",
                "10",
                "0",
                "\0",
                "\0",
                "1",
                "readers",
                "2.500000",
            ]]),
            MARIADB_ACCOUNT_SQL if param(stmt, 0) == "readers" && param(stmt, 1).is_empty() => {
                rows(&[&[
                    "readers",
                    "",
                    "1",
                    "\0",
                    "\0",
                    "0",
                    "1970-01-01 00:00:00",
                    "-1",
                    "\0",
                    "\0",
                    "\0",
                    "\0",
                    "0",
                    "\0",
                    "0.000000",
                ]])
            }
            OTHERS_VISIBLE_SQL => rows(&[&["1"]]),
            MARIADB_MEMBER_OF_SQL if param(stmt, 0) == "app" => rows(&[&["readers", "Y"]]),
            MARIADB_MEMBERS_SQL if param(stmt, 0) == "readers" => {
                rows(&[&["app", "%", "Y"], &["writers", "", "N"]])
            }
            DATABASE_PRIVILEGES_SQL if param(stmt, 0) == "'readers'@''" => {
                rows(&[&["shop", "SELECT", "NO"]])
            }
            _ => rows(&[]),
        })
    }

    fn summary(list: &AccountList) -> Vec<(&str, Option<&str>, AccountKind, bool, bool)> {
        list.accounts
            .iter()
            .map(|a| {
                (
                    a.account.name.as_str(),
                    a.account.host.as_deref(),
                    a.kind,
                    a.system,
                    a.locked,
                )
            })
            .collect()
    }

    fn attributes(detail: &AccountDetail) -> Vec<(&str, Option<&str>)> {
        detail
            .attributes
            .iter()
            .map(|a| (a.key.as_str(), a.value.as_deref()))
            .collect()
    }

    /// `(scope, object, column, privilege, grantable)`.
    type Privilege<'a> = (
        PrivilegeScope,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        bool,
    );

    fn privileges(detail: &AccountDetail) -> Vec<Privilege<'_>> {
        detail
            .privileges
            .iter()
            .map(|p| {
                assert_eq!(p.via, None);
                (
                    p.scope,
                    p.object.as_deref(),
                    p.column.as_deref(),
                    p.privilege.as_str(),
                    p.grantable,
                )
            })
            .collect()
    }

    /// Nothing but the constants of `ALL_SQL` reaches the session.
    fn assert_only_listed(sent: &[Statement]) {
        for stmt in sent {
            assert!(ALL_SQL.contains(&stmt.sql.as_str()), "{}", stmt.sql);
        }
    }

    #[test]
    fn every_statement_is_a_read() {
        for sql in ALL_SQL {
            assert_eq!(classify(Dialect::MySql, sql), StatementClass::Read, "{sql}");
            // One `SELECT`, time-limited by MySQL itself and bounded by its own LIMIT.
            assert!(sql.starts_with(HEAD), "{sql}");
            assert_eq!(sql.matches("SELECT").count(), 1, "{sql}");
            assert!(sql.contains(" LIMIT "), "{sql}");
        }
        assert_eq!(ALL_SQL.len(), 23);
        assert_eq!(
            HEAD,
            format!(
                "SELECT /*+ MAX_EXECUTION_TIME({}) */ ",
                TIME_LIMIT.as_millis()
            )
        );
        let unique: HashSet<&str> = ALL_SQL.iter().copied().collect();
        assert_eq!(unique.len(), ALL_SQL.len());
    }

    #[test]
    fn sql_never_reads_secrets() {
        // The keys of MariaDB's `Priv` document this file may read: attributes, and of
        // each alternative authentication (`auth_or`) its plugin name; never an
        // `authentication_string`.
        const KEYS: [&str; 17] = [
            "auth_or[0].plugin",
            "auth_or[1].plugin",
            "auth_or[2].plugin",
            "auth_or[3].plugin",
            "auth_or[4].plugin",
            "is_role",
            "account_locked",
            "plugin",
            "password_last_changed",
            "password_lifetime",
            "max_questions",
            "max_updates",
            "max_connections",
            "max_user_connections",
            "ssl_type",
            "default_role",
            "max_statement_time",
        ];
        for sql in ALL_SQL {
            let found = secrets_in(Dialect::MySql, sql);
            assert!(found.is_empty(), "{found:?} in {sql}");
            let lower = sql.to_ascii_lowercase();
            // MySQL keeps a second password hash in `User_attributes`; `SHOW GRANTS` and
            // `SHOW CREATE USER` print `IDENTIFIED … AS '<hash>'`.
            for word in [
                "user_attributes",
                "identified",
                "show",
                "json_extract",
                "json_query",
                "json_detailed",
            ] {
                assert!(!lower.contains(word), "{word} in {sql}");
            }
            // `Priv` only as `JSON_VALUE(Priv, '$.<allowed key>')`.
            assert_eq!(
                lower.matches("json_value(").count(),
                lower.matches("json_value(priv, '$.").count(),
                "{sql}"
            );
            for (i, _) in sql.match_indices("'$.") {
                let key = sql[i + 3..].split('\'').next().unwrap();
                assert!(KEYS.contains(&key), "{key} in {sql}");
            }
            // `auth_or` only in those paths, and only in the statement made for them.
            assert_eq!(
                lower.matches("auth_or").count(),
                lower.matches("'$.auth_or[").count(),
                "{sql}"
            );
            assert_eq!(
                lower.contains("auth_or"),
                *sql == MARIADB_AUTH_CHAIN_SQL,
                "{sql}"
            );
        }
        // The guard does see what it is there for.
        assert_eq!(
            secrets_in(
                Dialect::MySql,
                "SELECT User, authentication_string FROM mysql.user"
            ),
            ["authentication_string"]
        );
    }

    #[test]
    fn statements_are_bounded() {
        // Accounts: by pages, in the byte order of the key each page continues after.
        let page = format!(" LIMIT {PAGE}");
        for sql in [
            MYSQL_LIST_SQL,
            MYSQL_GRANTED_ROLES_SQL,
            MARIADB_LIST_SQL,
            MARIADB_VIEW_LIST_SQL,
        ] {
            assert!(sql.ends_with(&page), "{sql}");
            assert!(sql.contains(" ORDER BY CAST("), "{sql}");
            assert_eq!(sql.matches('?').count(), 4, "{sql}");
        }
        const { assert!(PAGE <= MAX_RESULT_ROWS && PAGE <= MAX_ACCOUNTS) };
        // Role grants must be whole: as many rows as a session keeps, one more is refused.
        let grants = format!(" LIMIT {}", MAX_ROLE_GRANTS + 1);
        for sql in [
            MYSQL_MEMBER_OF_SQL,
            MYSQL_MEMBERS_SQL,
            MYSQL_OWN_ROLES_SQL,
            MARIADB_MEMBER_OF_SQL,
            MARIADB_MEMBERS_SQL,
            MARIADB_OWN_ROLES_SQL,
        ] {
            assert!(sql.ends_with(&grants), "{sql}");
        }
        // One row past the cap, so a cut is known; a session keeps that many rows.
        const { assert!(MAX_PRIVILEGE_ROWS < MAX_RESULT_ROWS) };
        let capped = format!(" LIMIT {}", MAX_PRIVILEGE_ROWS + 1);
        for sql in [
            GLOBAL_PRIVILEGES_SQL,
            DATABASE_PRIVILEGES_SQL,
            TABLE_PRIVILEGES_SQL,
            COLUMN_PRIVILEGES_SQL,
            ROUTINE_PRIVILEGES_SQL,
        ] {
            assert!(sql.ends_with(&capped), "{sql}");
        }
        assert!(MYSQL_DEFAULT_ROLES_SQL.ends_with(&format!(" LIMIT {}", MAX_DEFAULT_ROLES + 1)));
    }

    #[test]
    fn is_mariadb_from_version() {
        assert!(is_mariadb("11.4.4-MariaDB-ubu2404"));
        assert!(is_mariadb("5.5.5-10.6.18-mariadb-log"));
        assert!(!is_mariadb("8.4.3"));
        assert!(!is_mariadb("8.0.36-0ubuntu0.22.04.1"));
    }

    #[test]
    fn current_user_split() {
        assert_eq!(split_current_user("a@b@%"), acc("a@b", Some("%")));
        assert_eq!(
            split_current_user("root@localhost"),
            acc("root", Some("localhost"))
        );
        assert_eq!(split_current_user("@localhost"), acc("", Some("localhost")));
        assert_eq!(
            split_current_user("we'ird na\\me@10.0.%"),
            acc("we'ird na\\me", Some("10.0.%"))
        );
        assert_eq!(split_current_user("odd"), acc("odd", None));
    }

    /// Account names are case-sensitive; several of the columns they are compared with
    /// are not (and ignore accents and trailing spaces). Every bound name is therefore
    /// compared byte for byte: no `?` stands anywhere else in a statement.
    #[test]
    fn every_bound_name_is_compared_byte_for_byte() {
        const BOUND: &str = " CAST(CONVERT(? USING utf8mb4) AS BINARY)";
        let mut bound = 0;
        for sql in ALL_SQL {
            for (i, _) in sql.match_indices('?') {
                // `CAST(<column> AS BINARY) <operator> CAST(CONVERT(? USING utf8mb4) AS BINARY)`
                let start = i - " CAST(CONVERT(".len();
                assert!(sql[start..].starts_with(BOUND), "{sql}");
                let left = &sql[..start];
                let operator = ["<>", "=", ">"]
                    .into_iter()
                    .find(|op| left.ends_with(op))
                    .unwrap_or_else(|| panic!("no comparison before a parameter: {sql}"));
                let left = left[..left.len() - operator.len()].trim_end();
                assert!(left.ends_with(" AS BINARY)"), "{sql}");
                let column = &left[left.rfind("CAST(").expect("a cast")..];
                assert!(
                    !column.contains('?') && !column.contains("CONVERT"),
                    "{sql}"
                );
                bound += 1;
            }
            // No comparison with a name written any other way.
            assert!(!sql.contains("= ?") && !sql.contains("LIKE"), "{sql}");
        }
        assert_eq!(bound, 43);
    }

    /// A refusal is known by the server's error number, whatever the language of its
    /// message (`lc_messages`).
    #[test]
    fn denied_is_read_from_the_error_number() {
        let query = |m: &str, code: u16| AppError::new(ErrorKind::Query, m).with_code(code);
        for (message, code) in [
            (
                "SELECT command denied to user 'app'@'%' for table 'user'",
                1142,
            ),
            (
                "La commande 'SELECT' est interdite à l'utilisateur: 'app'@'%' sur la table 'user'",
                1142,
            ),
            (
                "Befehl SELECT nicht erlaubt für Benutzer 'app'@'%' und Feld 'Host' in Tabelle 'user'",
                1143,
            ),
            (
                "Accès refusé pour l'utilisateur: 'app'@'%'. Base 'mysql'",
                1044,
            ),
            (
                "Access denied; you need (at least one of) the SUPER privilege(s) for this operation",
                1227,
            ),
        ] {
            assert!(is_denied(&query(message, code)), "{message}");
        }
        assert!(is_denied(
            &AppError::new(ErrorKind::Auth, "Access denied for user 'app'@'%'").with_code(1045)
        ));
        // Another error, or the same words without the server's number.
        assert!(!is_denied(&query(
            "Table 'mysql.role_edges' doesn't exist",
            1146
        )));
        assert!(!is_denied(&AppError::new(
            ErrorKind::Query,
            "SELECT command denied to user 'app'@'%' for table 'user'"
        )));
        assert!(!is_denied(&AppError::new(
            ErrorKind::ConnectionLost,
            "Access denied"
        )));
        // The servers' own time limits.
        assert!(is_server_timeout(&query(
            "maximum statement execution time exceeded",
            3024
        )));
        assert!(is_server_timeout(&query(
            "max_statement_time exceeded",
            1969
        )));
        assert!(!is_server_timeout(&query(
            "Query execution was interrupted",
            1317
        )));
    }

    #[tokio::test]
    async fn mysql_list_is_sorted_and_flagged() {
        let s = fake(MYSQL, mysql_server);
        let listed = list(&s).await.unwrap();
        use AccountKind::{Role, User};
        assert_eq!(
            summary(&listed),
            [
                ("app", Some("%"), User, false, false),
                ("app", Some("localhost"), User, false, true),
                ("mysql.sys", Some("localhost"), User, true, true),
                // Granted to `app`: a role, though nothing else says so.
                ("readers", Some("%"), Role, false, false),
                ("root", Some("%"), User, false, false),
                // As `CREATE ROLE` left it (locked, password expired): a role nobody
                // received yet. An expired password alone (`zed`) is a user.
                ("writers", Some("%"), Role, false, true),
                ("zed", Some("%"), User, false, false),
            ]
        );
        assert!(listed.limitations.is_empty());
        let sent = s.sent();
        assert_only_listed(&sent);
        // One page each, from the start (an empty first parameter).
        let from_the_start = vec![SqlParam::Text(String::new()); 4];
        for stmt in &sent {
            match stmt.sql.as_str() {
                MYSQL_LIST_SQL | MYSQL_GRANTED_ROLES_SQL => {
                    assert_eq!(stmt.params, from_the_start);
                }
                _ => assert!(stmt.params.is_empty()),
            }
        }
        assert_eq!(sent.len(), 4);
    }

    #[tokio::test]
    async fn mariadb_list_roles_have_no_host() {
        let s = fake(MARIADB, mariadb_server);
        let listed = list(&s).await.unwrap();
        use AccountKind::{Role, User};
        assert_eq!(
            summary(&listed),
            [
                ("app", Some("%"), User, false, true),
                ("mariadb.sys", Some("localhost"), User, true, true),
                ("PUBLIC", None, Role, true, false),
                ("readers", None, Role, false, false),
                ("root", Some("%"), User, false, false),
            ]
        );
        assert!(listed.limitations.is_empty());
        let sent: Vec<String> = s.sent().into_iter().map(|stmt| stmt.sql).collect();
        assert_eq!(
            sent,
            [VISIBLE_TABLES_SQL, CURRENT_ACCOUNT_SQL, MARIADB_LIST_SQL]
        );
    }

    #[tokio::test]
    async fn mysql_detail_of_an_account() {
        let s = fake(MYSQL, mysql_server);
        let d = detail(&s, &acc("app", Some("%"))).await.unwrap();
        assert_eq!(d.account, acc("app", Some("%")));
        assert_eq!(d.kind, AccountKind::User);
        assert_eq!(
            attributes(&d),
            [
                ("authPlugin", Some("caching_sha2_password")),
                ("locked", Some("false")),
                ("passwordExpired", Some("true")),
                ("passwordLastChanged", Some("2026-12-01 10:00:00")),
                ("passwordLifetime", None),
                ("maxQueriesPerHour", Some("10")),
                ("maxUpdatesPerHour", None),
                ("maxConnectionsPerHour", None),
                ("maxUserConnections", Some("3")),
                ("ssl", Some("ANY")),
                ("defaultRole", Some("readers@%")),
            ]
        );
        assert_eq!(
            d.member_of,
            [RoleGrant {
                role: acc("readers", Some("%")),
                admin: true
            }]
        );
        assert!(d.members.is_empty());
        use PrivilegeScope::*;
        assert_eq!(
            privileges(&d),
            [
                (Global, None, None, "PROCESS", false),
                (Global, None, None, "USAGE", true),
                (Database, Some("shop"), None, "SELECT", true),
                (Database, Some("shop\\_%"), None, "INSERT", false),
                (Table, Some("shop.orders"), None, "INSERT", false),
                (Column, Some("shop.orders"), Some("total"), "UPDATE", false),
                (Routine, Some("shop.audit (procedure)"), None, "USAGE", true),
                (
                    Routine,
                    Some("shop.close_day (procedure)"),
                    None,
                    "EXECUTE",
                    true
                ),
                (
                    Routine,
                    Some("shop.close_day (procedure)"),
                    None,
                    "ALTER ROUTINE",
                    true
                ),
                // A function and a procedure of one name are two objects.
                (
                    Routine,
                    Some("shop.total (function)"),
                    None,
                    "EXECUTE",
                    false
                ),
                (
                    Routine,
                    Some("shop.total (procedure)"),
                    None,
                    "EXECUTE",
                    false
                ),
            ]
        );
        assert!(!d.truncated);
        assert_eq!(d.database, None);
        assert!(d.limitations.is_empty());
        assert_only_listed(&s.sent());

        // A role: an account with members.
        let d = detail(&s, &acc("readers", Some("%"))).await.unwrap();
        assert_eq!(d.kind, AccountKind::Role);
        assert_eq!(
            d.members,
            [RoleGrant {
                role: acc("app", Some("%")),
                admin: true
            }]
        );
        assert_eq!(attributes(&d)[0], ("authPlugin", None));
        assert_eq!(attributes(&d)[4], ("passwordLifetime", Some("0")));
        assert_eq!(attributes(&d)[9], ("ssl", None));
        assert_eq!(attributes(&d)[10], ("defaultRole", None));
    }

    #[tokio::test]
    async fn mariadb_detail_of_an_account_and_of_a_role() {
        let s = fake(MARIADB, mariadb_server);
        let d = detail(&s, &acc("app", Some("%"))).await.unwrap();
        assert_eq!(d.account, acc("app", Some("%")));
        assert_eq!(d.kind, AccountKind::User);
        assert_eq!(
            attributes(&d),
            [
                ("authPlugin", Some("mysql_native_password")),
                ("locked", Some("true")),
                ("passwordExpired", Some("false")),
                ("passwordLastChanged", Some("2025-12-01 10:00:00")),
                ("passwordLifetime", Some("90")),
                ("maxQueriesPerHour", Some("10")),
                ("maxUpdatesPerHour", None),
                ("maxConnectionsPerHour", None),
                ("maxUserConnections", None),
                ("ssl", Some("ANY")),
                ("defaultRole", Some("readers")),
                ("maxStatementTime", Some("2.500000")),
            ]
        );
        assert_eq!(
            d.member_of,
            [RoleGrant {
                role: acc("readers", None),
                admin: true
            }]
        );
        // A user has no members: the question is not asked.
        assert!(d.members.is_empty());
        assert!(s.sent().iter().all(|stmt| stmt.sql != MARIADB_MEMBERS_SQL));

        // The role, asked for without a host; its grantee has an empty one.
        let d = detail(&s, &acc("readers", None)).await.unwrap();
        assert_eq!(d.account, acc("readers", None));
        assert_eq!(d.kind, AccountKind::Role);
        assert_eq!(
            attributes(&d),
            [
                ("authPlugin", None),
                ("locked", Some("false")),
                ("passwordExpired", Some("true")),
                ("passwordLastChanged", None),
                ("passwordLifetime", None),
                ("maxQueriesPerHour", None),
                ("maxUpdatesPerHour", None),
                ("maxConnectionsPerHour", None),
                ("maxUserConnections", None),
                ("ssl", None),
                ("defaultRole", None),
                ("maxStatementTime", None),
            ]
        );
        assert_eq!(
            d.members,
            [
                RoleGrant {
                    role: acc("app", Some("%")),
                    admin: true
                },
                RoleGrant {
                    role: acc("writers", None),
                    admin: false
                },
            ]
        );
        assert_eq!(
            privileges(&d),
            [(
                PrivilegeScope::Database,
                Some("shop"),
                None,
                "SELECT",
                false
            )]
        );
        // Whatever the role holds on `*.*` is not in `information_schema`: said, not
        // left out without a word.
        assert_eq!(d.limitations, [Limitation::GlobalPrivilegesHidden]);
        assert_only_listed(&s.sent());
    }

    /// An account with no right on `mysql.*`: the tables `information_schema` hides are not
    /// even queried, and the answer is its own account with a note for each missing part.
    #[tokio::test]
    async fn restricted_account_gets_itself_and_limitations() {
        for version in [MYSQL, MARIADB] {
            let s = fake(version, |stmt| {
                Ok(match stmt.sql.as_str() {
                    CURRENT_ACCOUNT_SQL => rows(&[&["app@10.0.%"]]),
                    VISIBLE_TABLES_SQL => rows(&[]),
                    DATABASE_PRIVILEGES_SQL if param(stmt, 0) == "'app'@'10.0.%'" => {
                        rows(&[&["shop", "SELECT", "NO"]])
                    }
                    MYSQL_OWN_ROLES_SQL => {
                        assert_eq!(
                            (param(stmt, 0), param(stmt, 1)),
                            ("app".into(), "10.0.%".into())
                        );
                        rows(&[&["readers", "%", "NO"]])
                    }
                    MARIADB_OWN_ROLES_SQL => {
                        assert_eq!(param(stmt, 0), "app@10.0.%");
                        rows(&[&["readers", "YES"]])
                    }
                    sql if sql.contains("mysql.") => panic!("a hidden table was queried: {sql}"),
                    _ => rows(&[]),
                })
            });
            let me = acc("app", Some("10.0.%"));
            let listed = list(&s).await.unwrap();
            assert_eq!(
                summary(&listed),
                [("app", Some("10.0.%"), AccountKind::User, false, false)]
            );
            assert_eq!(listed.limitations, [Limitation::OwnAccountOnly]);

            let d = detail(&s, &me).await.unwrap();
            assert_eq!(d.account, me);
            assert_eq!(d.kind, AccountKind::User);
            assert!(d.attributes.is_empty());
            let role_host = (version == MYSQL).then_some("%");
            assert_eq!(
                d.member_of,
                [RoleGrant {
                    role: acc("readers", role_host),
                    admin: version == MARIADB
                }]
            );
            assert_eq!(
                privileges(&d),
                [(
                    PrivilegeScope::Database,
                    Some("shop"),
                    None,
                    "SELECT",
                    false
                )]
            );
            // MySQL: any account can have members, and `APPLICABLE_ROLES` lists none of
            // them, so they are said to be hidden, not shown as none. MariaDB: only a role
            // has members, and the own account is not one.
            let expected: &[Limitation] = if version == MYSQL {
                &[
                    Limitation::OwnAccountOnly,
                    Limitation::RolesHidden,
                    Limitation::RoutinesHidden,
                ]
            } else {
                &[Limitation::OwnAccountOnly, Limitation::RoutinesHidden]
            };
            assert_eq!(d.limitations, expected);

            // Any other account, existing or not, is not shown.
            for other in [
                acc("root", Some("%")),
                acc("app", Some("%")),
                acc("app", None),
            ] {
                let err = detail(&s, &other).await.unwrap_err();
                assert_eq!(err.kind, ErrorKind::NotFound);
                assert_eq!(err.message, NO_ACCOUNT);
            }
            assert_only_listed(&s.sent());
        }
    }

    /// A table the account sees but may not read (a privilege on other columns, say).
    #[tokio::test]
    async fn a_refused_read_becomes_a_limitation() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_GRANTED_ROLES_SQL | MYSQL_MEMBER_OF_SQL | MYSQL_MEMBERS_SQL => {
                denied("role_edges")
            }
            MYSQL_DEFAULT_ROLES_SQL => denied("default_roles"),
            ROUTINE_PRIVILEGES_SQL => denied("procs_priv"),
            _ => mysql_server(stmt),
        });
        let listed = list(&s).await.unwrap();
        assert_eq!(listed.accounts.len(), 7);
        // Without the grants, only what `CREATE ROLE` leaves tells a role (`writers`);
        // `readers`, known by its grant alone, is listed as a user.
        let roles: Vec<_> = listed
            .accounts
            .iter()
            .filter(|a| a.kind == AccountKind::Role)
            .map(|a| a.account.name.as_str())
            .collect();
        assert_eq!(roles, ["writers"]);
        assert_eq!(listed.limitations, [Limitation::RolesHidden]);

        let d = detail(&s, &acc("app", Some("%"))).await.unwrap();
        assert!(d.member_of.is_empty() && d.members.is_empty());
        assert_eq!(d.privileges.len(), 6);
        assert_eq!(
            d.limitations,
            [Limitation::RolesHidden, Limitation::RoutinesHidden]
        );
        // No `defaultRole` key: its table could not be read.
        assert_eq!(d.attributes.len(), 10);
        assert!(d.attributes.iter().all(|a| a.key != "defaultRole"));

        // The account list itself refused: the own account only.
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_LIST_SQL | MYSQL_ACCOUNT_SQL => denied("user"),
            _ => mysql_server(stmt),
        });
        let listed = list(&s).await.unwrap();
        assert_eq!(
            summary(&listed),
            [("root", Some("%"), AccountKind::User, false, false)]
        );
        assert_eq!(listed.limitations, [Limitation::OwnAccountOnly]);
        let err = detail(&s, &acc("app", Some("%"))).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        let d = detail(&s, &acc("root", Some("%"))).await.unwrap();
        assert_eq!(d.limitations, [Limitation::OwnAccountOnly]);
    }

    /// `SELECT` on the account table alone: the accounts are listed, but `information_schema`
    /// keeps the privileges of the others for itself. That is a limitation, not "none".
    #[tokio::test]
    async fn privileges_of_others_can_be_hidden() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            OTHERS_VISIBLE_SQL => Ok(rows(&[])),
            _ => mysql_server(stmt),
        });
        let d = detail(&s, &acc("app", Some("%"))).await.unwrap();
        assert_eq!(d.attributes.len(), 11);
        // What the grant tables themselves give stays: here the routines.
        assert!(
            d.privileges
                .iter()
                .all(|p| p.scope == PrivilegeScope::Routine)
        );
        assert_eq!(d.privileges.len(), 5);
        assert_eq!(d.limitations, [Limitation::OwnAccountOnly]);
        let sent = s.sent();
        for unread in [
            GLOBAL_PRIVILEGES_SQL,
            DATABASE_PRIVILEGES_SQL,
            TABLE_PRIVILEGES_SQL,
            COLUMN_PRIVILEGES_SQL,
        ] {
            assert!(sent.iter().all(|stmt| stmt.sql != unread), "{unread}");
        }
        // The own account never needs the question.
        let d = detail(&s, &acc("root", Some("%"))).await.unwrap();
        assert!(d.limitations.is_empty());
        let asked = s
            .sent()
            .iter()
            .filter(|stmt| stmt.sql == OTHERS_VISIBLE_SQL)
            .count();
        assert_eq!(asked, 1);
    }

    #[tokio::test]
    async fn other_errors_stay_errors() {
        let failing = |kind: ErrorKind, message: &'static str| {
            fake(MYSQL, move |stmt| match stmt.sql.as_str() {
                ROUTINE_PRIVILEGES_SQL | MYSQL_GRANTED_ROLES_SQL => {
                    Err(AppError::new(kind, message))
                }
                _ => mysql_server(stmt),
            })
        };
        for (kind, message) in [
            (ErrorKind::Query, "Table 'mysql.procs_priv' doesn't exist"),
            (ErrorKind::ConnectionLost, "connection closed"),
            (ErrorKind::Cancelled, "query cancelled"),
        ] {
            let s = failing(kind, message);
            let err = detail(&s, &acc("app", Some("%"))).await.unwrap_err();
            assert_eq!((err.kind, err.message.as_str()), (kind, message));
            let err = list(&s).await.unwrap_err();
            assert_eq!((err.kind, err.message.as_str()), (kind, message));
        }
        // An unknown account of a readable list.
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_ACCOUNT_SQL => Ok(rows(&[])),
            _ => mysql_server(stmt),
        });
        let err = detail(&s, &acc("ghost", Some("%"))).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::NotFound, NO_ACCOUNT)
        );
        // A name that is not text is an error, not an account without a name.
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_LIST_SQL => Ok(cells(vec![vec![CellValue::Null, t("%"), t("N")]])),
            _ => mysql_server(stmt),
        });
        assert_eq!(list(&s).await.unwrap_err().kind, ErrorKind::Query);
    }

    /// A cancel from outside (the workspace closes) ends the call where it lands.
    #[tokio::test]
    async fn an_outside_cancel_ends_the_call() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            GLOBAL_PRIVILEGES_SQL => Err(AppError::new(ErrorKind::Cancelled, "query cancelled")),
            _ => mysql_server(stmt),
        });
        let err = detail(&s, &acc("app", Some("%"))).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled);
        assert_eq!(s.sent().last().unwrap().sql, GLOBAL_PRIVILEGES_SQL);
    }

    /// Names are data: quotes, backslashes, `%`, newlines and SQL travel as parameters,
    /// and come back as text.
    #[tokio::test]
    async fn names_are_bound_never_written() {
        for (name, host) in [
            ("x' OR '1'='1", "%"),
            ("back\\slash\\", "10.0.0.%"),
            ("new\nline -- ", "local'host"),
            ("`tick` \"quote\"; DROP USER root", "%"),
            ("percent%_", "%.example.com"),
            ("é漢😀", "%"),
            ("", "localhost"),
        ] {
            let s = fake(MYSQL, mysql_server);
            let d = detail(&s, &acc(name, Some(host))).await.unwrap();
            assert_eq!(d.account, acc(name, Some(host)));
            let sent = s.sent();
            assert_only_listed(&sent);
            let grantee = format!("'{name}'@'{host}'");
            for stmt in &sent {
                match stmt.sql.as_str() {
                    CURRENT_ACCOUNT_SQL | VISIBLE_TABLES_SQL => assert!(stmt.params.is_empty()),
                    OTHERS_VISIBLE_SQL => {
                        assert_eq!(stmt.params, [SqlParam::Text("'root'@'%'".into())]);
                    }
                    GLOBAL_PRIVILEGES_SQL
                    | DATABASE_PRIVILEGES_SQL
                    | TABLE_PRIVILEGES_SQL
                    | COLUMN_PRIVILEGES_SQL => {
                        assert_eq!(stmt.params, [SqlParam::Text(grantee.clone())]);
                    }
                    _ => assert_eq!(
                        stmt.params,
                        [SqlParam::Text(name.into()), SqlParam::Text(host.into())]
                    ),
                }
            }
            assert_eq!(sent.len(), 12);
        }
    }

    #[tokio::test]
    async fn impossible_names_are_refused_before_anything_is_sent() {
        let s = fake(MYSQL, mysql_server);
        for (name, host) in [("a\0b", Some("%")), ("app", Some("local\0host"))] {
            let err = detail(&s, &acc(name, host)).await.unwrap_err();
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::Invalid, NUL_IN_NAME)
            );
        }
        let mib = "n".repeat(1 << 20);
        let long_host = "h".repeat(MAX_HOST_CHARS + 1);
        let long_name = "é".repeat(MAX_NAME_CHARS + 1);
        for (name, host) in [
            (mib.as_str(), Some("%")),
            ("app", Some(mib.as_str())),
            ("app", Some(long_host.as_str())),
            (long_name.as_str(), None),
        ] {
            let err = detail(&s, &acc(name, host)).await.unwrap_err();
            // A fixed message: the name is not echoed.
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::NotFound, NO_ACCOUNT)
            );
        }
        assert!(s.sent().is_empty());
        // The longest possible names do reach the server (characters, not bytes).
        let name = "é".repeat(MAX_NAME_CHARS);
        let host = "h".repeat(MAX_HOST_CHARS);
        let d = detail(&s, &acc(&name, Some(&host))).await.unwrap();
        assert_eq!(d.account, acc(&name, Some(&host)));
    }

    #[tokio::test]
    async fn privileges_are_capped() {
        let s = fake(MYSQL, mysql_server);
        let app = acc("app", Some("%"));
        // 2 global, 2 database, 1 table, 1 column and 5 routine rows.
        let d = detail_capped(&s, &app, 3).await.unwrap();
        assert_eq!(d.privileges.len(), 3);
        assert!(d.truncated);
        assert_eq!(d.privileges[2].object.as_deref(), Some("shop"));
        // Nothing is read past the scope that reached the cap.
        let sent = s.sent();
        for unread in [
            TABLE_PRIVILEGES_SQL,
            COLUMN_PRIVILEGES_SQL,
            ROUTINE_PRIVILEGES_SQL,
        ] {
            assert!(sent.iter().all(|stmt| stmt.sql != unread), "{unread}");
        }
        // The cap exactly: everything, and not truncated.
        let d = detail_capped(&s, &app, 11).await.unwrap();
        assert_eq!(d.privileges.len(), 11);
        assert!(!d.truncated);
        let d = detail_capped(&s, &app, 10).await.unwrap();
        assert_eq!(d.privileges.len(), 10);
        assert!(d.truncated);
        // The cap is for the privileges; the roles are whole.
        let d = detail_capped(&s, &app, 0).await.unwrap();
        assert!(d.privileges.is_empty());
        assert_eq!(d.member_of.len(), 1);
        assert!(d.truncated);
    }

    /// The role lists have no "truncated" mark: more grants than a result keeps is an
    /// error, like too many accounts.
    #[tokio::test]
    async fn too_many_role_grants_is_an_error_not_a_cut_list() {
        for (version, cut) in [
            (MYSQL, MYSQL_MEMBER_OF_SQL),
            (MYSQL, MYSQL_MEMBERS_SQL),
            (MARIADB, MARIADB_MEMBER_OF_SQL),
            (MARIADB, MARIADB_MEMBERS_SQL),
        ] {
            let s = fake(version, move |stmt| {
                let answer = if version == MYSQL {
                    mysql_server(stmt)
                } else {
                    mariadb_server(stmt)
                };
                if stmt.sql == cut {
                    return Ok(ResultSet {
                        truncated: true,
                        ..rows(&[])
                    });
                }
                answer
            });
            let role = acc("readers", (version == MYSQL).then_some("%"));
            let err = detail(&s, &role).await.unwrap_err();
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::Invalid, TOO_MANY),
                "{cut}"
            );
        }
    }

    /// Lists are sorted alike on every engine: by name without regard to case, then
    /// exactly, then by host.
    #[test]
    fn the_order_of_accounts() {
        let summary = |name: &str, host: Option<&str>| AccountSummary {
            account: acc(name, host),
            kind: AccountKind::User,
            system: false,
            locked: false,
        };
        let listed = sorted(vec![
            summary("Zed", Some("%")),
            summary("app", Some("localhost")),
            summary("App", Some("%")),
            summary("admin", None),
            summary("app", Some("%")),
            summary("Admin", Some("%")),
        ]);
        let order: Vec<_> = listed
            .iter()
            .map(|a| (a.account.name.as_str(), a.account.host.as_deref()))
            .collect();
        assert_eq!(
            order,
            [
                ("Admin", Some("%")),
                ("admin", None),
                ("App", Some("%")),
                ("app", Some("%")),
                ("app", Some("localhost")),
                ("Zed", Some("%")),
            ]
        );
    }

    /// The driver checks every statement before it sends it (one statement, comments it
    /// trusts, ASCII only under a client character set that is not UTF-8): none of the
    /// constants is refused, whatever the session's `sql_mode`.
    #[test]
    fn the_driver_guard_lets_every_statement_through() {
        use crate::driver::mysql::guard_refusal_under;
        for sql in ALL_SQL {
            assert!(sql.is_ascii(), "{sql}");
            // Nothing a mode reads another way: `"` (ANSI_QUOTES), `\`
            // (NO_BACKSLASH_ESCAPES), `[` (MSSQL), and no second statement or line comment.
            // One statement has a `[`: the plugin names of `auth_or`, read apart.
            let brackets = *sql == MARIADB_AUTH_CHAIN_SQL;
            assert_eq!(sql.contains('['), brackets, "{sql}");
            for odd in ['"', '\\', '\0', ';', '#'] {
                assert!(!sql.contains(odd), "{odd:?} in {sql}");
            }
            assert!(!sql.contains("--"), "{sql}");
            for mode in [
                "",
                "ANSI_QUOTES",
                "NO_BACKSLASH_ESCAPES",
                "ANSI_QUOTES,NO_BACKSLASH_ESCAPES,PIPES_AS_CONCAT,IGNORE_SPACE",
                "MSSQL",
                "ORACLE",
            ] {
                for charset in ["utf8mb4", "utf8mb3", "latin1", "ascii"] {
                    let refused = guard_refusal_under(sql, mode, charset).is_some();
                    assert_eq!(
                        refused,
                        brackets && mode == "MSSQL",
                        "{mode} {charset}: {sql}"
                    );
                }
            }
        }
    }

    /// The plugin names of an `OR` chain are read apart; when that read is refused (the
    /// driver, under `sql_mode = MSSQL`), the account is still read, with its own plugin.
    #[tokio::test]
    async fn the_authentication_chain_is_optional() {
        let with_chain = |chain: AppResult<ResultSet>| {
            fake(MARIADB, move |stmt| match stmt.sql.as_str() {
                MARIADB_AUTH_CHAIN_SQL => chain.clone(),
                _ => mariadb_server(stmt),
            })
        };
        let plugin = |d: &AccountDetail| attributes(d)[0].1.map(str::to_string);
        let app = acc("app", Some("%"));

        let s = with_chain(Ok(rows(&[&["unix_socket", "\0", "\0", "\0", "\0"]])));
        let d = detail(&s, &app).await.unwrap();
        assert_eq!(
            plugin(&d).as_deref(),
            Some("unix_socket OR mysql_native_password")
        );

        let refused = AppError::new(
            ErrorKind::Invalid,
            "sql_mode MSSQL: a statement holding [ is not supported",
        );
        let s = with_chain(Err(refused));
        let d = detail(&s, &app).await.unwrap();
        assert_eq!(plugin(&d).as_deref(), Some("mysql_native_password"));
        assert_eq!(d.attributes.len(), 12);

        // Anything else is an error of the whole read.
        let s = with_chain(Err(AppError::new(ErrorKind::ConnectionLost, "gone")));
        let err = detail(&s, &app).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConnectionLost);
    }

    /// `auth_or` holds the chain in order, with an empty entry where the account's own
    /// plugin stands.
    #[test]
    fn the_plugins_of_an_authentication_chain() {
        let chain = |top: Option<&str>, entries: &[Option<&str>]| {
            let entries: Vec<Option<String>> =
                entries.iter().map(|e| e.map(str::to_string)).collect();
            auth_chain(top.map(str::to_string), &entries)
        };
        let native = Some("mysql_native_password");
        // No alternative: the plugin alone (none for a role).
        assert_eq!(chain(native, &[None; 5]).as_deref(), native);
        assert_eq!(chain(None, &[None; 5]), None);
        assert_eq!(chain(native, &[]).as_deref(), native);
        // `VIA ed25519 OR mysql_native_password`: `[{ed25519}, {}]`.
        assert_eq!(
            chain(native, &[Some("ed25519"), None, None, None, None]).as_deref(),
            Some("ed25519 OR mysql_native_password")
        );
        // `VIA mysql_native_password OR unix_socket`: `[{}, {unix_socket}]`.
        assert_eq!(
            chain(native, &[None, Some("unix_socket"), None, None, None]).as_deref(),
            Some("mysql_native_password OR unix_socket")
        );
        // Three, the account's own in the middle.
        assert_eq!(
            chain(
                native,
                &[Some("ed25519"), None, Some("unix_socket"), None, None]
            )
            .as_deref(),
            Some("ed25519 OR mysql_native_password OR unix_socket")
        );
        // More entries than are read: the chain goes on.
        assert_eq!(
            chain(
                Some("pam"),
                &[Some("a"), Some("b"), Some("c"), Some("d"), Some("e")]
            )
            .as_deref(),
            Some("a OR b OR c OR d OR e OR pam OR …")
        );
    }

    /// MariaDB, with `SELECT` on the `mysql.user` view but not on the table under it: the
    /// view lists every account, without the lock state and the password dates.
    #[tokio::test]
    async fn mariadb_view_when_the_table_is_closed() {
        for table_visible in [false, true] {
            let s = fake(MARIADB, move |stmt| {
                Ok(match stmt.sql.as_str() {
                    VISIBLE_TABLES_SQL if table_visible => rows(&[&["user"], &["global_priv"]]),
                    VISIBLE_TABLES_SQL => rows(&[&["user"]]),
                    MARIADB_LIST_SQL | MARIADB_ACCOUNT_SQL | MARIADB_AUTH_CHAIN_SQL => {
                        assert!(table_visible, "a hidden table was queried");
                        return denied("global_priv");
                    }
                    MARIADB_VIEW_LIST_SQL => rows(&[
                        &["app", "%", "N"],
                        &["readers", "", "Y"],
                        &["root", "%", "N"],
                    ]),
                    MARIADB_VIEW_ACCOUNT_SQL if param(stmt, 0) == "app" => rows(&[&[
                        "app",
                        "%",
                        "N",
                        "mysql_native_password",
                        "Y",
                        "10",
                        "0",
                        "0",
                        "0",
                        "ANY",
                        "readers",
                        "0.000000",
                    ]]),
                    MARIADB_VIEW_ACCOUNT_SQL => rows(&[]),
                    OTHERS_VISIBLE_SQL => rows(&[]),
                    _ => return mariadb_server(stmt),
                })
            });
            let listed = list(&s).await.unwrap();
            use AccountKind::{Role, User};
            assert_eq!(
                summary(&listed),
                [
                    ("app", Some("%"), User, false, false),
                    ("readers", None, Role, false, false),
                    ("root", Some("%"), User, false, false),
                ]
            );
            assert!(listed.limitations.is_empty());

            let d = detail(&s, &acc("app", Some("%"))).await.unwrap();
            assert_eq!(
                attributes(&d),
                [
                    ("authPlugin", Some("mysql_native_password")),
                    ("passwordExpired", Some("true")),
                    ("maxQueriesPerHour", Some("10")),
                    ("maxUpdatesPerHour", None),
                    ("maxConnectionsPerHour", None),
                    ("maxUserConnections", None),
                    ("ssl", Some("ANY")),
                    ("defaultRole", Some("readers")),
                    ("maxStatementTime", None),
                ]
            );
            // Its privileges, roles and routines are not readable with the view alone.
            assert!(d.privileges.is_empty());
            assert_eq!(
                d.limitations,
                [
                    Limitation::OwnAccountOnly,
                    Limitation::RolesHidden,
                    Limitation::RoutinesHidden
                ]
            );
            let err = detail(&s, &acc("ghost", Some("%"))).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound);
            assert_only_listed(&s.sent());
        }
    }

    /// `n` accounts `u000000@%`… in order, as a server pages them: `PAGE` rows after the
    /// key of the request.
    fn paged(stmt: &Statement, n: usize) -> ResultSet {
        let from = if param(stmt, 0).is_empty() {
            0
        } else {
            assert_eq!(param(stmt, 1), param(stmt, 2));
            assert_eq!(param(stmt, 3), "%");
            param(stmt, 1)[1..].parse::<usize>().unwrap() + 1
        };
        cells(
            (from..n.min(from + PAGE))
                .map(|i| vec![t(&format!("u{i:06}")), t("%"), t("N"), t("N")])
                .collect(),
        )
    }

    /// The list is not capped at what one result keeps: it is read page after page, each
    /// one after the last key of the one before.
    #[tokio::test]
    async fn accounts_are_read_by_pages() {
        for (n, statements) in [
            (PAGE - 1, 1),
            (PAGE, 2),
            (2 * PAGE + 3, 3),
            (MAX_ACCOUNTS, 21),
        ] {
            let s = fake(MYSQL, move |stmt| match stmt.sql.as_str() {
                MYSQL_LIST_SQL => Ok(paged(stmt, n)),
                _ => mysql_server(stmt),
            });
            let listed = list(&s).await.unwrap();
            assert_eq!(listed.accounts.len(), n);
            assert_eq!(
                listed.accounts[n - 1].account.name,
                format!("u{:06}", n - 1)
            );
            let pages: Vec<_> = s
                .sent()
                .into_iter()
                .filter(|stmt| stmt.sql == MYSQL_LIST_SQL)
                .collect();
            assert_eq!(pages.len(), statements, "{n}");
            // Every page after the first one continues after the last account read.
            for (i, page) in pages.iter().enumerate().skip(1) {
                let last = format!("u{:06}", i * PAGE - 1);
                assert_eq!(
                    page.params,
                    [
                        SqlParam::Text("-".into()),
                        SqlParam::Text(last.clone()),
                        SqlParam::Text(last),
                        SqlParam::Text("%".into()),
                    ]
                );
            }
        }
    }

    #[tokio::test]
    async fn too_many_accounts_is_an_error_not_a_cut_list() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_LIST_SQL => Ok(paged(stmt, MAX_ACCOUNTS + 1)),
            _ => mysql_server(stmt),
        });
        let err = list(&s).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, TOO_MANY)
        );
        // The granted roles of MySQL are a list of accounts too.
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_GRANTED_ROLES_SQL => Ok(paged(stmt, MAX_ACCOUNTS + 1)),
            _ => mysql_server(stmt),
        });
        assert_eq!(list(&s).await.unwrap_err().message, TOO_MANY);
    }

    /// A server that answers a page with rows at or before its key (it cannot, unless the
    /// comparison is not the one this file asks for) is an error, not an endless read.
    #[tokio::test]
    async fn a_page_that_does_not_move_forward_is_an_error() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_LIST_SQL => Ok(paged(
                &Statement {
                    sql: String::new(),
                    params: vec![SqlParam::Text(String::new())],
                },
                PAGE,
            )),
            _ => mysql_server(stmt),
        });
        let err = list(&s).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Query);
        assert_eq!(
            s.sent()
                .iter()
                .filter(|stmt| stmt.sql == MYSQL_LIST_SQL)
                .count(),
            2
        );
    }

    /// The server's own time limit can stop a statement before the call's deadline does:
    /// the same error, not the server's text.
    #[tokio::test]
    async fn the_servers_own_time_limit_is_the_same_error() {
        for (version, code) in [(MYSQL, 3024), (MARIADB, 1969)] {
            let s = fake(version, move |stmt| match stmt.sql.as_str() {
                TABLE_PRIVILEGES_SQL => Err(AppError::new(
                    ErrorKind::Query,
                    "Query execution was interrupted, maximum statement execution time exceeded",
                )
                .with_code(code)),
                _ if version == MYSQL => mysql_server(stmt),
                _ => mariadb_server(stmt),
            });
            let err = detail(&s, &acc("app", Some("%"))).await.unwrap_err();
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::Query, TIMED_OUT)
            );
        }
    }

    fn within_a_second_of_the_limit(elapsed: Duration) -> bool {
        elapsed >= TIME_LIMIT && elapsed < TIME_LIMIT + Duration::from_secs(1)
    }

    /// Past the time limit the running statement is cancelled through the session's
    /// canceller and awaited to its end; nothing else is sent.
    #[tokio::test(start_paused = true)]
    async fn a_read_past_the_time_limit_is_cancelled() {
        let mut s = fake(MYSQL, mysql_server);
        s.hangs = true;
        let started = Instant::now();
        let err = list(&s).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Query, TIMED_OUT)
        );
        assert!(within_a_second_of_the_limit(started.elapsed()));
        assert_eq!(s.cancels.load(Ordering::SeqCst), 1);
        assert_eq!(s.sent().len(), 1);

        let started = Instant::now();
        let err = detail(&s, &acc("app", Some("%"))).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Query, TIMED_OUT)
        );
        assert!(within_a_second_of_the_limit(started.elapsed()));
        assert_eq!(s.cancels.load(Ordering::SeqCst), 2);
        assert_eq!(s.sent().len(), 2);
    }

    /// A statement still waiting for the connection at the limit (a commit holds it) never
    /// runs, and nothing is interrupted: the cancel is only sent for a running statement.
    #[tokio::test(start_paused = true)]
    async fn a_statement_still_queued_at_the_limit_never_runs() {
        let mut s = fake(MYSQL, mysql_server);
        s.queued = true;
        let started = Instant::now();
        let err = list(&s).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Query, TIMED_OUT)
        );
        assert!(within_a_second_of_the_limit(started.elapsed()));
        assert!(s.sent().is_empty());
        assert_eq!(s.cancels.load(Ordering::SeqCst), 0);
    }

    /// The limit is for the whole call: a slow statement leaves less to the next ones.
    #[tokio::test(start_paused = true)]
    async fn the_time_limit_covers_the_whole_call() {
        let s = fake(MYSQL, mysql_server);
        let reads = Reads::start(&s).await.unwrap();
        tokio::time::advance(TIME_LIMIT).await;
        let before = s.sent().len();
        let err = reads.query(CURRENT_ACCOUNT_SQL, &[]).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Query, TIMED_OUT)
        );
        assert_eq!(s.sent().len(), before);
        assert_eq!(s.cancels.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn only_listed_statements_are_sent() {
        let s = fake(MYSQL, mysql_server);
        let reads = Reads::start(&s).await.unwrap();
        let err = reads.query("SELECT 1", &[]).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        let err = reads
            .query("SELECT User, authentication_string FROM mysql.user", &[])
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(s.sent().len(), 1);
    }
}
