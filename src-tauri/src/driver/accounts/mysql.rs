//! MySQL and MariaDB accounts, roles and privileges, read only (user management étape 1,
//! Task 3).
//!
//! Sources (spec §B.4, U2). Accounts and attributes: `mysql.user` by named columns
//! (MySQL), `mysql.global_priv` one named key at a time (MariaDB, whose `mysql.user` is a
//! view of it). Privileges: `information_schema` (`USER_PRIVILEGES`, `SCHEMA_PRIVILEGES`,
//! `TABLE_PRIVILEGES`, `COLUMN_PRIVILEGES`) and `mysql.procs_priv` for routines. Roles:
//! `mysql.role_edges` and `mysql.default_roles` (MySQL), `mysql.roles_mapping` (MariaDB),
//! else `information_schema.APPLICABLE_ROLES` for the connection's own account.
//!
//! What never happens here:
//! - no password and no hash: never `authentication_string`, the `Password` column, the
//!   whole `Priv` document or its `auth_or` key (MariaDB), `User_attributes` (MySQL keeps a
//!   second password hash there), `SHOW GRANTS` or `SHOW CREATE USER` (they print the hash);
//! - no account, role or host name in SQL text: every statement is one of the constants of
//!   [`ALL_SQL`] (a statement that is not listed is refused before it is sent) and names
//!   travel as bound parameters only, the `'name'@'host'` an `information_schema` grantee
//!   is compared to included;
//! - no write: every statement is a `SELECT` (`accounts::tests` classifies them all).
//!
//! Bounds: each statement carries its own `LIMIT` (privileges: one row past the cap, so a
//! cut is known; accounts and role grants: as many rows as a session keeps, and more is an
//! error, not a cut list). MySQL stops a statement after [`TIME_LIMIT`] by itself
//! (`MAX_EXECUTION_TIME`, a comment for MariaDB), and one `list` or `detail` as a whole
//! gets [`TIME_LIMIT`]: past it the statement that runs is interrupted, it and nothing else
//! on the connection (`Session::query_cancellable`, `KILL QUERY`), and the call fails with
//! [`TIMED_OUT`]. A cancel from outside (the session's canceller) ends the call with
//! `Cancelled` at the statement it interrupts. The driver checks every statement before
//! it is sent (one statement, under the session's `sql_mode` and client character set):
//! the constants are plain ASCII without `"`, `\` or `[`, so no mode changes their reading.
//!
//! An account that may not read `mysql.*` gets its own account from `CURRENT_USER()` and
//! what `information_schema` shows it, with a [`Limitation`] for each part it cannot read,
//! never an error for the whole call. Tables the account has no privilege on are known
//! from `information_schema.TABLES` (which hides them) and are not queried; a refusal that
//! still comes back is recognised by the server's message, since the driver keeps no
//! error code (English `lc_messages` only: see [`is_denied`]).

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

/// Accounts one `list` can return, and role grants one `detail` can (what a session keeps
/// of one result).
pub const MAX_ACCOUNTS: usize = MAX_RESULT_ROWS;

/// The `Invalid` message of a `list` on a server with more than [`MAX_ACCOUNTS`] accounts,
/// and of a `detail` with more role grants: `AccountList` and the role lists have no
/// "truncated" marker, and a list cut without a word would look complete.
pub const TOO_MANY: &str = "more than 10000 accounts or role grants: too many to list";

/// The `NotFound` message of `detail` (no name in it: a name is data).
pub const NO_ACCOUNT: &str = "account not found";

/// The `Invalid` message for a name or host with a NUL character.
pub const NUL_IN_NAME: &str = "an account name cannot contain a NUL character";

/// Longest account or role name (MariaDB: 128 characters; MySQL: 32) and host (255).
const MAX_NAME_CHARS: usize = 128;
const MAX_HOST_CHARS: usize = 255;

/// Default roles written in the `defaultRole` attribute (MySQL); more end with `…`.
const MAX_DEFAULT_ROLES: usize = 100;

/// Built-in accounts (`system: true`), whatever their host.
const SYSTEM_ACCOUNTS: [&str; 4] = [
    "mysql.sys",
    "mysql.session",
    "mysql.infoschema",
    "mariadb.sys",
];

/// A statement of this file: a `SELECT` with MySQL's time limit as an optimizer hint.
macro_rules! read {
    ($rest:literal) => {
        concat!("SELECT /*+ MAX_EXECUTION_TIME(30000) */ ", $rest)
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

const MYSQL_LIST_SQL: &str = read!("User, Host, account_locked FROM mysql.user LIMIT 10001");

/// MySQL has no role flag: a role is an account that is granted to another one.
const MYSQL_GRANTED_ROLES_SQL: &str =
    read!("FROM_USER, FROM_HOST FROM mysql.role_edges GROUP BY FROM_USER, FROM_HOST LIMIT 10001");

const MARIADB_LIST_SQL: &str = read!(
    "User, Host, JSON_VALUE(Priv, '$.is_role'), JSON_VALUE(Priv, '$.account_locked') \
     FROM mysql.global_priv LIMIT 10001"
);

const MYSQL_ACCOUNT_SQL: &str = read!(
    "User, Host, plugin, account_locked, password_expired, \
     CAST(password_last_changed AS CHAR), password_lifetime, max_questions, max_updates, \
     max_connections, max_user_connections, ssl_type \
     FROM mysql.user WHERE User = ? AND Host = ? LIMIT 1"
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
     FROM mysql.global_priv WHERE User = ? AND Host = ? LIMIT 1"
);

// The grantee of `information_schema` is `'name'@'host'` in a case-insensitive collation:
// compared byte for byte, `'App'@'%'` never gets the privileges of `'app'@'%'`. A `USAGE`
// row (no privilege) is kept only when it carries the grant option.
const GLOBAL_PRIVILEGES_SQL: &str = read!(
    "PRIVILEGE_TYPE, IS_GRANTABLE FROM information_schema.USER_PRIVILEGES \
     WHERE CAST(GRANTEE AS BINARY) = CAST(CONVERT(? USING utf8mb4) AS BINARY) \
     AND (PRIVILEGE_TYPE <> 'USAGE' OR IS_GRANTABLE = 'YES') \
     ORDER BY PRIVILEGE_TYPE LIMIT 5001"
);

/// Whether `information_schema` shows the connection's account the privileges of others:
/// it does with `SELECT` on the `mysql` database, else each account sees its own rows only
/// (a grant on `mysql.user` alone lists the accounts without their privileges).
const OTHERS_VISIBLE_SQL: &str = read!(
    "1 FROM information_schema.USER_PRIVILEGES \
     WHERE CAST(GRANTEE AS BINARY) <> CAST(CONVERT(? USING utf8mb4) AS BINARY) LIMIT 1"
);

const DATABASE_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, PRIVILEGE_TYPE, IS_GRANTABLE FROM information_schema.SCHEMA_PRIVILEGES \
     WHERE CAST(GRANTEE AS BINARY) = CAST(CONVERT(? USING utf8mb4) AS BINARY) \
     ORDER BY TABLE_SCHEMA, PRIVILEGE_TYPE LIMIT 5001"
);

const TABLE_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, TABLE_NAME, PRIVILEGE_TYPE, IS_GRANTABLE \
     FROM information_schema.TABLE_PRIVILEGES \
     WHERE CAST(GRANTEE AS BINARY) = CAST(CONVERT(? USING utf8mb4) AS BINARY) \
     ORDER BY TABLE_SCHEMA, TABLE_NAME, PRIVILEGE_TYPE LIMIT 5001"
);

const COLUMN_PRIVILEGES_SQL: &str = read!(
    "TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, PRIVILEGE_TYPE, IS_GRANTABLE \
     FROM information_schema.COLUMN_PRIVILEGES \
     WHERE CAST(GRANTEE AS BINARY) = CAST(CONVERT(? USING utf8mb4) AS BINARY) \
     ORDER BY TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, PRIVILEGE_TYPE LIMIT 5001"
);

/// `Proc_priv` is a set: `Execute`, `Alter Routine`, `Grant`.
const ROUTINE_PRIVILEGES_SQL: &str = read!(
    "Db, Routine_name, Proc_priv FROM mysql.procs_priv WHERE `User` = ? AND `Host` = ? \
     ORDER BY Db, Routine_name, Routine_type LIMIT 5001"
);

const MYSQL_MEMBER_OF_SQL: &str = read!(
    "FROM_USER, FROM_HOST, WITH_ADMIN_OPTION FROM mysql.role_edges \
     WHERE TO_USER = ? AND TO_HOST = ? LIMIT 10001"
);

const MYSQL_MEMBERS_SQL: &str = read!(
    "TO_USER, TO_HOST, WITH_ADMIN_OPTION FROM mysql.role_edges \
     WHERE FROM_USER = ? AND FROM_HOST = ? LIMIT 10001"
);

const MYSQL_DEFAULT_ROLES_SQL: &str = read!(
    "DEFAULT_ROLE_USER, DEFAULT_ROLE_HOST FROM mysql.default_roles \
     WHERE `USER` = ? AND `HOST` = ? ORDER BY DEFAULT_ROLE_USER, DEFAULT_ROLE_HOST LIMIT 101"
);

/// The roles granted to the connection's own account, for one that may not read
/// `mysql.role_edges` (roles granted to its roles have another grantee).
const MYSQL_OWN_ROLES_SQL: &str = read!(
    "ROLE_NAME, ROLE_HOST, IS_GRANTABLE FROM information_schema.APPLICABLE_ROLES \
     WHERE GRANTEE = ? AND GRANTEE_HOST = ? LIMIT 10001"
);

const MARIADB_MEMBER_OF_SQL: &str = read!(
    "`Role`, Admin_option FROM mysql.roles_mapping WHERE `User` = ? AND `Host` = ? \
     LIMIT 10001"
);

/// The grantees of a role: accounts, and roles (empty host).
const MARIADB_MEMBERS_SQL: &str = read!(
    "`User`, `Host`, Admin_option FROM mysql.roles_mapping WHERE `Role` = ? \
     LIMIT 10001"
);

/// The same as [`MYSQL_OWN_ROLES_SQL`]; MariaDB writes this grantee `name@host`.
const MARIADB_OWN_ROLES_SQL: &str = read!(
    "ROLE_NAME, IS_GRANTABLE FROM information_schema.APPLICABLE_ROLES \
     WHERE GRANTEE = ? LIMIT 10001"
);

/// Every statement this file runs (checked by `accounts::tests` and by the tests below);
/// [`Reads::query`] sends nothing else.
pub const ALL_SQL: &[&str] = &[
    CURRENT_ACCOUNT_SQL,
    VISIBLE_TABLES_SQL,
    MYSQL_LIST_SQL,
    MYSQL_GRANTED_ROLES_SQL,
    MARIADB_LIST_SQL,
    MYSQL_ACCOUNT_SQL,
    MARIADB_ACCOUNT_SQL,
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

/// Whether the server refused a read for lack of privileges: errors 1142 and 1143
/// (`SELECT command denied to user … for table | column …`), 1044 and 1227 (`Access
/// denied …`). The driver's `AppError` carries the server's message without its code, so
/// this reads the message: it holds for English `lc_messages` (the default). On a server
/// with translated messages such a refusal stays an error; it is rare, since the tables
/// the account has no privilege at all on are not queried (see [`Reads::visible`]).
fn is_denied(e: &AppError) -> bool {
    e.kind == ErrorKind::Query && e.message.to_ascii_lowercase().contains("denied")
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

fn attribute(key: &str, value: Option<String>) -> AccountAttribute {
    AccountAttribute {
        key: key.to_string(),
        value,
    }
}

fn is_system(name: &str, kind: AccountKind, mariadb: bool) -> bool {
    SYSTEM_ACCOUNTS.contains(&name) || (mariadb && kind == AccountKind::Role && name == "PUBLIC")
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
    /// a plain read), as for every other read of the connection.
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

    async fn current_account(&self) -> AppResult<AccountRef> {
        let rs = self.query(CURRENT_ACCOUNT_SQL, &[]).await?;
        let me = rs.rows.first().and_then(|row| cell(row, 0));
        Ok(split_current_user(&me.ok_or_else(unexpected)?))
    }
}

/// The rows of a list that must be whole (accounts, role grants): more than one result
/// keeps is refused, since the list would be cut.
fn all_rows(rs: &ResultSet) -> AppResult<&[Vec<CellValue>]> {
    if rs.truncated || rs.rows.len() > MAX_ACCOUNTS {
        return Err(AppError::new(ErrorKind::Invalid, TOO_MANY));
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

/// The accounts of the server: `mysql.user` (MySQL) or `mysql.global_priv` (MariaDB),
/// sorted by name then host; only the connection's own account, with `OwnAccountOnly`,
/// when it may not read that table.
pub async fn list(s: &dyn Session) -> AppResult<AccountList> {
    let mariadb = is_mariadb(&s.server_version());
    let reads = Reads::start(s).await?;
    let me = reads.current_account().await?;

    let (table, sql) = if mariadb {
        ("global_priv", MARIADB_LIST_SQL)
    } else {
        ("user", MYSQL_LIST_SQL)
    };
    let Some(rs) = reads.optional(table, sql, &[]).await? else {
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

    let mut accounts = Vec::new();
    let mut limitations = Vec::new();
    if mariadb {
        for row in all_rows(&rs)? {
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
        match reads
            .optional("role_edges", MYSQL_GRANTED_ROLES_SQL, &[])
            .await?
        {
            Some(granted) => {
                for row in all_rows(&granted)? {
                    roles.insert((required(row, 0)?, required(row, 1)?));
                }
            }
            None => limitations.push(Limitation::RolesHidden),
        }
        for row in all_rows(&rs)? {
            let key = (required(row, 0)?, required(row, 1)?);
            let kind = if roles.contains(&key) {
                AccountKind::Role
            } else {
                AccountKind::User
            };
            let (name, host) = key;
            accounts.push(AccountSummary {
                system: is_system(&name, kind, false),
                account: AccountRef {
                    name,
                    host: Some(host),
                },
                kind,
                locked: flag(cell(row, 2)),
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
    /// `None` on MySQL, where a role is known by its members.
    kind: Option<AccountKind>,
    /// Without `defaultRole` on MySQL (another table).
    attributes: Vec<AccountAttribute>,
    /// MariaDB: the `defaultRole` and `maxStatementTime` values, after the common keys.
    tail: Vec<AccountAttribute>,
}

fn mysql_found(row: &[CellValue]) -> AppResult<Found> {
    Ok(Found {
        user: required(row, 0)?,
        host: required(row, 1)?,
        kind: None,
        attributes: vec![
            attribute("authPlugin", cell(row, 2).filter(|p| !p.is_empty())),
            attribute("locked", bool_text(flag(cell(row, 3)))),
            attribute("passwordExpired", bool_text(flag(cell(row, 4)))),
            attribute("passwordLastChanged", cell(row, 5)),
            // NULL: the server's default policy; 0: never expires.
            attribute("passwordLifetime", cell(row, 6)),
            attribute("maxQueriesPerHour", limit(cell(row, 7))),
            attribute("maxUpdatesPerHour", limit(cell(row, 8))),
            attribute("maxConnectionsPerHour", limit(cell(row, 9))),
            attribute("maxUserConnections", limit(cell(row, 10))),
            attribute(
                "ssl",
                cell(row, 11)
                    .filter(|t| !t.is_empty())
                    .map(|t| t.to_ascii_uppercase()),
            ),
        ],
        tail: Vec::new(),
    })
}

fn mariadb_found(row: &[CellValue]) -> AppResult<Found> {
    let kind = if flag(cell(row, 2)) {
        AccountKind::Role
    } else {
        AccountKind::User
    };
    // 0 marks an expired password; then there is no date of a last change.
    let changed = cell(row, 5);
    let expired = changed.as_deref().is_some_and(|c| c.trim() == "0");
    let ssl = cell(row, 12).and_then(|t| match t.trim() {
        "" | "0" => None,
        "1" => Some("ANY".to_string()),
        "2" => Some("X509".to_string()),
        "3" => Some("SPECIFIED".to_string()),
        other => Some(other.to_string()),
    });
    Ok(Found {
        user: required(row, 0)?,
        host: required(row, 1)?,
        kind: Some(kind),
        attributes: vec![
            attribute("authPlugin", cell(row, 3).filter(|p| !p.is_empty())),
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
            attribute("ssl", ssl),
        ],
        tail: vec![
            attribute("defaultRole", cell(row, 13).filter(|r| !r.is_empty())),
            attribute("maxStatementTime", limit(cell(row, 14))),
        ],
    })
}

/// Privilege rows up to the cap; one more sets `truncated` and nothing else is read.
struct Capped<T> {
    rows: Vec<T>,
    cap: usize,
    truncated: bool,
}

impl<T> Capped<T> {
    fn new(cap: usize) -> Self {
        Capped {
            rows: Vec::new(),
            cap,
            truncated: false,
        }
    }

    fn push(&mut self, row: T) {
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

/// The rows of one `mysql.procs_priv` row (`Db`, `Routine_name`, `Proc_priv`): one per
/// privilege of the set, `Grant` being their grant option (alone, a `USAGE` row with it).
fn routine_rows(row: &[CellValue]) -> AppResult<Vec<PrivilegeRow>> {
    let object = format!("{}.{}", required(row, 0)?, required(row, 1)?);
    let set = cell(row, 2).unwrap_or_default();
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
/// must not be read as "no privilege".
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
    let (table, sql) = if mariadb {
        ("global_priv", MARIADB_ACCOUNT_SQL)
    } else {
        ("user", MYSQL_ACCOUNT_SQL)
    };
    let found = match reads.optional(table, sql, &asked).await? {
        Some(rs) => {
            let row = rs.rows.first().ok_or_else(not_found)?;
            if mariadb {
                mariadb_found(row)?
            } else {
                mysql_found(row)?
            }
        }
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
                attributes: Vec::new(),
                tail: Vec::new(),
            }
        }
    };
    let Found {
        user,
        host,
        kind,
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
    // MySQL: a role is an account granted to another one.
    let kind = kind.unwrap_or(if members.is_empty() {
        AccountKind::User
    } else {
        AccountKind::Role
    });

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
    let limitations = [
        (own_only, Limitation::OwnAccountOnly),
        (roles_hidden, Limitation::RolesHidden),
        (routines_hidden, Limitation::RoutinesHidden),
    ]
    .into_iter()
    .filter_map(|(set, limitation)| set.then_some(limitation))
    .collect();

    // A role of MariaDB has no host.
    let hostless = mariadb && kind == AccountKind::Role;
    Ok(AccountDetail {
        account: AccountRef {
            name: user,
            host: if hostless { None } else { Some(host) },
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

    fn denied(table: &str) -> AppResult<ResultSet> {
        Err(AppError::new(
            ErrorKind::Query,
            format!("SELECT command denied to user 'app'@'%' for table '{table}'"),
        ))
    }

    /// A MySQL server seen by an account with every right: `root@%`, an account `app@%`
    /// member of the role `readers@%`; any other account asked for exists, bare.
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
                &["zed", "%", "N"],
                &["app", "localhost", "Y"],
                &["readers", "%", "Y"],
                &["mysql.sys", "localhost", "Y"],
                &["app", "%", "N"],
                &["root", "%", "N"],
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
                &["shop", "close_day", "Execute,Alter Routine,Grant"],
                &["shop", "open_day", "Execute"],
                &["shop", "audit", "Grant"],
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
                &["readers", "", "1", "\0"],
                &["app", "%", "\0", "1"],
                &["PUBLIC", "", "1", "\0"],
                &["mariadb.sys", "localhost", "\0", "1"],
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
        // The keys of MariaDB's `Priv` document this file may read: attributes, never
        // `authentication_string` or `auth_or` (the alternative authentications, hashes
        // included).
        const KEYS: [&str; 12] = [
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
                "auth_or",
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
        let accounts = format!(" LIMIT {}", MAX_ACCOUNTS + 1);
        // Lists that must be whole: as many rows as a session keeps, one more is refused.
        for sql in [
            MYSQL_LIST_SQL,
            MYSQL_GRANTED_ROLES_SQL,
            MARIADB_LIST_SQL,
            MYSQL_MEMBER_OF_SQL,
            MYSQL_MEMBERS_SQL,
            MYSQL_OWN_ROLES_SQL,
            MARIADB_MEMBER_OF_SQL,
            MARIADB_MEMBERS_SQL,
            MARIADB_OWN_ROLES_SQL,
        ] {
            assert!(sql.ends_with(&accounts), "{sql}");
        }
        assert!(TOO_MANY.contains(&MAX_ACCOUNTS.to_string()));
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

    #[test]
    fn denied_is_read_from_the_message() {
        let query = |m: &str| AppError::new(ErrorKind::Query, m);
        for message in [
            "SELECT command denied to user 'app'@'%' for table 'user'",
            "SELECT command denied to user 'app'@'%' for table `mysql`.`global_priv`",
            "SELECT command denied to user 'app'@'%' for column 'account_locked' in table 'user'",
            "Access denied for user 'app'@'%' to database 'mysql'",
            "Access denied; you need (at least one of) the SUPER privilege(s) for this operation",
        ] {
            assert!(is_denied(&query(message)), "{message}");
        }
        assert!(!is_denied(&query("Table 'mysql.role_edges' doesn't exist")));
        assert!(!is_denied(&query(
            "Query execution was interrupted, maximum statement execution time exceeded"
        )));
        // Only a statement the server answered: not a lost link, not a cancel.
        assert!(!is_denied(&AppError::new(
            ErrorKind::ConnectionLost,
            "Access denied"
        )));
        assert!(!is_denied(&AppError::new(ErrorKind::Cancelled, "denied")));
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
                ("readers", Some("%"), Role, false, true),
                ("root", Some("%"), User, false, false),
                ("zed", Some("%"), User, false, false),
            ]
        );
        assert!(listed.limitations.is_empty());
        let sent = s.sent();
        assert_only_listed(&sent);
        assert!(sent.iter().all(|stmt| stmt.params.is_empty()));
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
                (Routine, Some("shop.close_day"), None, "EXECUTE", true),
                (Routine, Some("shop.close_day"), None, "ALTER ROUTINE", true),
                (Routine, Some("shop.open_day"), None, "EXECUTE", false),
                (Routine, Some("shop.audit"), None, "USAGE", true),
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
        assert!(d.limitations.is_empty());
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
            assert_eq!(
                d.limitations,
                [Limitation::OwnAccountOnly, Limitation::RoutinesHidden]
            );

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
        assert_eq!(listed.accounts.len(), 6);
        assert!(listed.accounts.iter().all(|a| a.kind == AccountKind::User));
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
        assert_eq!(d.privileges.len(), 4);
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
        // 2 global, 2 database, 1 table, 1 column and 4 routine rows.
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
        let d = detail_capped(&s, &app, 10).await.unwrap();
        assert_eq!(d.privileges.len(), 10);
        assert!(!d.truncated);
        let d = detail_capped(&s, &app, 9).await.unwrap();
        assert_eq!(d.privileges.len(), 9);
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
            for odd in ['"', '\\', '[', '\0', ';', '#'] {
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
                    assert_eq!(
                        guard_refusal_under(sql, mode, charset),
                        None,
                        "{mode} {charset}: {sql}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn too_many_accounts_is_an_error_not_a_cut_list() {
        let s = fake(MYSQL, |stmt| match stmt.sql.as_str() {
            MYSQL_LIST_SQL => Ok(ResultSet {
                truncated: true,
                ..rows(&[&["app", "%", "N"]])
            }),
            _ => mysql_server(stmt),
        });
        let err = list(&s).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, TOO_MANY)
        );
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
