//! SQL Server users, roles, memberships and permissions of the current database, read only
//! (SQL Server plan, Task 11).
//!
//! What is read: the principals of the current database (`sys.database_principals`):
//! users (SQL, Windows, external, certificate and key mapped: `User`) and roles (database
//! and application roles: `Role`), each with `host: None`; their role memberships
//! (`sys.database_role_members`, never with an admin option: SQL Server has none) and the
//! permissions granted or denied to them on the database, its schemas, objects and columns
//! (`sys.database_permissions`; a denied one reads `DENY <permission>`, a grant `WITH GRANT
//! OPTION` is `grantable`). The login a user maps to is an attribute, read through
//! `sys.server_principals` by its SID (never selected), and a disabled login makes the
//! user `locked`.
//!
//! Not read: the logins and server roles themselves and server-level permissions (a login
//! and a user often share a name, and `AccountRef` has nothing to tell them apart; candidate
//! issue), objects a principal owns (`via: owner`), what reaches it through `public` or a
//! role, and anything about passwords: no statement names `sys.sql_logins` (where
//! `password_hash` lives), `LOGINPROPERTY` or the password functions ([`super::secrets_in`]).
//!
//! Read only, as the other engines: every statement is a constant of [`ALL_SQL`] (the
//! manager's `AccountReads` sends nothing else, and [`Call::read`] refuses any other text),
//! a read for safe mode's T-SQL reader, and names every column it reads (no `*`). An
//! account name from the interface is only ever a bound parameter; the principal is
//! resolved to its id first, and that id (checked to be an integer) is bound again. Every
//! value is read as text (`CONVERT(nvarchar…)`), so the mapping does not depend on how the
//! driver types numbers.
//!
//! What a user may not see is not listed: `sys.database_principals` shows a user without
//! `VIEW DEFINITION` itself, the fixed roles and the principals it has a permission on;
//! `sys.server_principals` shows a login without `VIEW ANY DEFINITION` its own login only
//! (the others read as not mapped and not locked).
//!
//! Bounds: one `list` or `detail` call has `postgres::TIME_LIMIT` for all its statements;
//! past it the statement running is cancelled (its own cancel only). Lists stop at
//! `postgres::MAX_ACCOUNTS` (refused past it), privileges at [`MAX_PRIVILEGE_ROWS`]
//! (`truncated`).

use std::time::Duration;

use tokio::time::Instant;

use super::postgres::{CANCEL_GRACE, MAX_ACCOUNTS, STILL_RUNNING, TIME_LIMIT, TIMED_OUT, TOO_MANY};
use super::{
    AccountAttribute, AccountDetail, AccountKind, AccountList, AccountRef, AccountSummary,
    MAX_PRIVILEGE_ROWS, PrivilegeRow, PrivilegeScope, RoleGrant,
};
use crate::driver::Session;
use crate::driver::cancel::StatementCancel;
use crate::driver::query::{SqlParam, Statement};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::CellValue;

/// `NotFound` for a principal the database does not show.
pub const PRINCIPAL_NOT_FOUND: &str = "user or role not found in this database";

/// Every principal of the current database: name, type, fixed role, login disabled.
pub(crate) const LIST_SQL: &str = "SELECT TOP (100001) dp.name, dp.type, \
     CONVERT(nvarchar(1), dp.is_fixed_role), \
     CONVERT(nvarchar(1), COALESCE(sp.is_disabled, 0)), \
     CONVERT(nvarchar(11), dp.principal_id) \
     FROM sys.database_principals AS dp \
     LEFT JOIN sys.server_principals AS sp ON sp.sid = dp.sid \
     WHERE dp.type IN ('S', 'U', 'G', 'E', 'X', 'C', 'K', 'A', 'R') \
     ORDER BY dp.name";

/// The principal named `@P1` and its attributes.
pub(crate) const PRINCIPAL_SQL: &str = "SELECT CONVERT(nvarchar(11), dp.principal_id), \
     dp.name, dp.type, dp.type_desc, dp.default_schema_name, dp.authentication_type_desc, \
     CONVERT(nvarchar(30), dp.create_date, 126), CONVERT(nvarchar(30), dp.modify_date, 126), \
     sp.name, CONVERT(nvarchar(1), COALESCE(sp.is_disabled, 0)), \
     CONVERT(nvarchar(1), dp.is_fixed_role), DB_NAME() \
     FROM sys.database_principals AS dp \
     LEFT JOIN sys.server_principals AS sp ON sp.sid = dp.sid \
     WHERE dp.name = @P1 \
     AND dp.type IN ('S', 'U', 'G', 'E', 'X', 'C', 'K', 'A', 'R')";

/// The roles the principal `@P1` (id) is a member of.
pub(crate) const MEMBER_OF_SQL: &str = "SELECT TOP (100001) r.name \
     FROM sys.database_role_members AS rm \
     JOIN sys.database_principals AS r ON r.principal_id = rm.role_principal_id \
     WHERE rm.member_principal_id = CONVERT(int, @P1) \
     ORDER BY r.name";

/// The members of the role `@P1` (id).
pub(crate) const MEMBERS_SQL: &str = "SELECT TOP (100001) m.name \
     FROM sys.database_role_members AS rm \
     JOIN sys.database_principals AS m ON m.principal_id = rm.member_principal_id \
     WHERE rm.role_principal_id = CONVERT(int, @P1) \
     ORDER BY m.name";

/// The permissions of the principal `@P1` (id) on the database (class 0), its objects and
/// columns (1) and schemas (3).
pub(crate) const PRIVILEGES_SQL: &str = "SELECT TOP (5001) \
     CONVERT(nvarchar(3), p.class), p.state, p.permission_name, \
     SCHEMA_NAME(o.schema_id), o.name, o.type, c.name, s.name, DB_NAME() \
     FROM sys.database_permissions AS p \
     LEFT JOIN sys.objects AS o ON p.class = 1 AND o.object_id = p.major_id \
     LEFT JOIN sys.columns AS c ON p.class = 1 AND p.minor_id <> 0 \
     AND c.object_id = p.major_id AND c.column_id = p.minor_id \
     LEFT JOIN sys.schemas AS s ON p.class = 3 AND s.schema_id = p.major_id \
     WHERE p.grantee_principal_id = CONVERT(int, @P1) AND p.class IN (0, 1, 3) \
     ORDER BY p.class, s.name, SCHEMA_NAME(o.schema_id), o.name, c.name, p.permission_name";

/// Every statement this file sends (the manager's `AccountReads` passes on only these).
pub const ALL_SQL: &[&str] = &[LIST_SQL, PRINCIPAL_SQL, MEMBER_OF_SQL, MEMBERS_SQL, PRIVILEGES_SQL];

fn unexpected() -> AppError {
    AppError::new(ErrorKind::Query, "unexpected answer from the server catalogs")
}

fn timed_out() -> AppError {
    AppError::new(ErrorKind::Query, TIMED_OUT)
}

/// One `list` or `detail` call: its session and the instant all of it must end by.
struct Call<'a> {
    s: &'a dyn Session,
    deadline: Instant,
}

impl<'a> Call<'a> {
    fn new(s: &'a dyn Session, limit: Duration) -> Self {
        Call {
            s,
            deadline: Instant::now() + limit.min(TIME_LIMIT),
        }
    }

    /// Runs one statement of [`ALL_SQL`] with its values bound; any other text is refused.
    /// At the deadline the statement's own cancel is requested and sent; it then has
    /// `CANCEL_GRACE` to end ([`TIMED_OUT`]), else [`STILL_RUNNING`].
    async fn read(&self, sql: &'static str, params: &[&str]) -> AppResult<Vec<Vec<CellValue>>> {
        if !ALL_SQL.contains(&sql) {
            return Err(AppError::new(ErrorKind::Invalid, "statement not listed in ALL_SQL"));
        }
        if Instant::now() >= self.deadline {
            return Err(timed_out());
        }
        let stmt = Statement {
            sql: sql.to_string(),
            params: params.iter().map(|p| SqlParam::Text((*p).to_string())).collect(),
        };
        let cancel = StatementCancel::default();
        let mut call = std::pin::pin!(self.s.query_cancellable(&stmt, &cancel));
        if let Ok(done) = tokio::time::timeout_at(self.deadline, &mut call).await {
            return Ok(done?.rows);
        }
        cancel.request();
        let give_up = Instant::now() + CANCEL_GRACE;
        let _ = tokio::time::timeout_at(give_up, cancel.send()).await;
        match tokio::time::timeout_at(give_up, &mut call).await {
            Ok(Ok(done)) => Ok(done.rows),
            Ok(Err(e)) if e.kind != ErrorKind::Cancelled => Err(e),
            Ok(Err(_)) => Err(timed_out()),
            Err(_) => Err(AppError::new(ErrorKind::Connection, STILL_RUNNING)),
        }
    }
}

fn text(row: &[CellValue], i: usize) -> AppResult<Option<String>> {
    match row.get(i) {
        Some(CellValue::Null) => Ok(None),
        Some(CellValue::Text(s) | CellValue::Temporal(s)) => Ok(Some(s.clone())),
        Some(CellValue::LongText { preview, .. }) => Ok(Some(preview.clone())),
        _ => Err(unexpected()),
    }
}

fn required(row: &[CellValue], i: usize) -> AppResult<String> {
    text(row, i)?.ok_or_else(unexpected)
}

fn flag(row: &[CellValue], i: usize) -> AppResult<bool> {
    match required(row, i)?.as_str() {
        "1" => Ok(true),
        "0" => Ok(false),
        _ => Err(unexpected()),
    }
}

/// A principal id as the server wrote it, checked before it is bound again.
fn id(row: &[CellValue], i: usize) -> AppResult<String> {
    let s = required(row, i)?;
    s.parse::<i32>().map_err(|_| unexpected())?;
    Ok(s)
}

/// Database and application roles are roles; every kind of user is a user.
pub(crate) fn kind_of(principal_type: &str) -> AccountKind {
    match principal_type.trim() {
        "R" | "A" => AccountKind::Role,
        _ => AccountKind::User,
    }
}

/// The built-in principals: `dbo`, `guest`, `INFORMATION_SCHEMA`, `sys`, `public`, the
/// fixed roles and the `##…##` certificate users.
pub(crate) fn is_system(name: &str, fixed_role: bool) -> bool {
    fixed_role
        || matches!(name, "dbo" | "guest" | "INFORMATION_SCHEMA" | "sys" | "public")
        || (name.len() > 4 && name.starts_with("##") && name.ends_with("##"))
}

/// Without regard to case first, then as written.
fn name_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b))
}

/// The rows of [`LIST_SQL`] as a list.
pub(crate) fn list_of(rows: &[Vec<CellValue>]) -> AppResult<AccountList> {
    if rows.len() > MAX_ACCOUNTS {
        return Err(AppError::new(ErrorKind::Invalid, TOO_MANY));
    }
    let mut accounts = rows
        .iter()
        .map(|r| {
            let name = required(r, 0)?;
            let kind = kind_of(&required(r, 1)?);
            Ok(AccountSummary {
                system: is_system(&name, flag(r, 2)?),
                locked: kind == AccountKind::User && flag(r, 3)?,
                account: AccountRef { name, host: None },
                kind,
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    accounts.sort_by(|a, b| name_order(&a.account.name, &b.account.name));
    Ok(AccountList {
        accounts,
        limitations: Vec::new(),
    })
}

/// The principals of the current database, sorted by name.
pub async fn list(s: &dyn Session) -> AppResult<AccountList> {
    list_within(s, TIME_LIMIT).await
}

/// [`list`] with at most `limit` (never more than `TIME_LIMIT`) for the whole call.
pub async fn list_within(s: &dyn Session, limit: Duration) -> AppResult<AccountList> {
    let call = Call::new(s, limit);
    list_of(&call.read(LIST_SQL, &[]).await?)
}

fn attribute(key: &str, value: Option<String>) -> AccountAttribute {
    AccountAttribute {
        key: key.into(),
        value,
    }
}

/// One row of [`PRIVILEGES_SQL`].
pub(crate) fn privilege(row: &[CellValue]) -> AppResult<PrivilegeRow> {
    let class = required(row, 0)?;
    let state = required(row, 1)?;
    let permission = required(row, 2)?;
    let object_schema = text(row, 3)?;
    let object_name = text(row, 4)?;
    let object_type = text(row, 5)?.unwrap_or_default();
    let column = text(row, 6)?;
    let schema = text(row, 7)?;
    let database = text(row, 8)?;
    let (scope, object) = match class.as_str() {
        "0" => (PrivilegeScope::Database, database),
        "3" => (PrivilegeScope::Schema, schema),
        "1" => {
            let object = match (object_schema, object_name) {
                (Some(s), Some(n)) => Some(format!("{s}.{n}")),
                (_, n) => n,
            };
            let scope = if column.is_some() {
                PrivilegeScope::Column
            } else {
                match object_type.trim() {
                    "P" | "PC" | "FN" | "IF" | "TF" | "FS" | "FT" | "X" | "AF" => {
                        PrivilegeScope::Routine
                    }
                    "SO" => PrivilegeScope::Sequence,
                    _ => PrivilegeScope::Table,
                }
            };
            (scope, object)
        }
        _ => return Err(unexpected()),
    };
    let (privilege, grantable) = match state.trim() {
        "G" => (permission, false),
        "W" => (permission, true),
        "D" => (format!("DENY {permission}"), false),
        _ => return Err(unexpected()),
    };
    Ok(PrivilegeRow {
        scope,
        object,
        column,
        privilege,
        grantable,
        via: None,
    })
}

fn names(rows: &[Vec<CellValue>]) -> AppResult<Vec<RoleGrant>> {
    rows.iter()
        .map(|r| {
            Ok(RoleGrant {
                role: AccountRef {
                    name: required(r, 0)?,
                    host: None,
                },
                admin: false,
            })
        })
        .collect()
}

/// Attributes, memberships and permissions of the principal `a` (`NotFound` when the
/// current database does not show it, or `a` names a host).
pub async fn detail(s: &dyn Session, a: &AccountRef) -> AppResult<AccountDetail> {
    detail_within(s, a, TIME_LIMIT).await
}

/// [`detail`] with at most `limit` for the whole call.
pub async fn detail_within(
    s: &dyn Session,
    a: &AccountRef,
    limit: Duration,
) -> AppResult<AccountDetail> {
    let not_found = || AppError::new(ErrorKind::NotFound, PRINCIPAL_NOT_FOUND);
    if a.host.is_some() {
        return Err(not_found());
    }
    let call = Call::new(s, limit);
    let rows = call.read(PRINCIPAL_SQL, &[&a.name]).await?;
    let row = rows.first().ok_or_else(not_found)?;
    let principal = id(row, 0)?;
    let name = required(row, 1)?;
    let kind = kind_of(&required(row, 2)?);
    let attributes = vec![
        attribute("type", text(row, 3)?),
        attribute("defaultSchema", text(row, 4)?),
        attribute("authentication", text(row, 5)?),
        attribute("login", text(row, 8)?),
        attribute("loginDisabled", Some(flag(row, 9)?.to_string())),
        attribute("fixedRole", Some(flag(row, 10)?.to_string())),
        attribute("created", text(row, 6)?),
        attribute("modified", text(row, 7)?),
    ];
    let database = text(row, 11)?;
    let member_of = names(&call.read(MEMBER_OF_SQL, &[&principal]).await?)?;
    let members = if kind == AccountKind::Role {
        names(&call.read(MEMBERS_SQL, &[&principal]).await?)?
    } else {
        Vec::new()
    };
    let rows = call.read(PRIVILEGES_SQL, &[&principal]).await?;
    let truncated = rows.len() > MAX_PRIVILEGE_ROWS;
    let privileges = rows
        .iter()
        .take(MAX_PRIVILEGE_ROWS)
        .map(|r| privilege(r))
        .collect::<AppResult<Vec<_>>>()?;
    Ok(AccountDetail {
        account: AccountRef { name, host: None },
        kind,
        attributes,
        member_of,
        members,
        privileges,
        truncated,
        database,
        limitations: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> CellValue {
        CellValue::Text(s.into())
    }

    #[test]
    fn statements_are_bounded_and_bind_their_values() {
        for sql in ALL_SQL {
            assert!(sql.contains(" FROM sys."), "{sql}");
            assert!(!sql.contains("STRING_AGG"), "{sql}");
            assert!(sql.starts_with("SELECT "), "{sql}");
        }
        for sql in [LIST_SQL, MEMBER_OF_SQL, MEMBERS_SQL] {
            assert!(sql.contains("TOP (100001)"), "{sql}");
        }
        assert!(PRIVILEGES_SQL.contains(&format!("TOP ({})", MAX_PRIVILEGE_ROWS + 1)));
        assert_eq!(MAX_ACCOUNTS + 1, 100_001);
        assert!(PRINCIPAL_SQL.contains("dp.name = @P1"));
        for sql in [MEMBER_OF_SQL, MEMBERS_SQL, PRIVILEGES_SQL] {
            assert!(sql.contains("CONVERT(int, @P1)"), "{sql}");
        }
        // The SID joins, it is never read.
        for sql in ALL_SQL {
            assert!(!sql.contains("sid,") && !sql.contains(".sid FROM"), "{sql}");
        }
    }

    #[test]
    fn list_mapping() {
        let rows = vec![
            vec![t("reader"), t("S "), t("0"), t("1"), t("5")],
            vec![t("db_datareader"), t("R "), t("1"), t("0"), t("16390")],
            vec![t("App_role"), t("A "), t("0"), t("0"), t("7")],
            vec![t("dbo"), t("S "), t("0"), t("0"), t("1")],
            vec![t("##MS_AgentSigningCertificate##"), t("C "), t("0"), t("0"), t("6")],
        ];
        let list = list_of(&rows).unwrap();
        let names: Vec<&str> = list.accounts.iter().map(|a| a.account.name.as_str()).collect();
        assert_eq!(
            names,
            ["##MS_AgentSigningCertificate##", "App_role", "db_datareader", "dbo", "reader"]
        );
        let by = |n: &str| list.accounts.iter().find(|a| a.account.name == n).unwrap();
        assert_eq!(by("reader").kind, AccountKind::User);
        assert!(by("reader").locked && !by("reader").system);
        assert_eq!(by("db_datareader").kind, AccountKind::Role);
        assert!(by("db_datareader").system && !by("db_datareader").locked);
        assert_eq!(by("App_role").kind, AccountKind::Role);
        assert!(by("dbo").system);
        assert!(by("##MS_AgentSigningCertificate##").system);
        assert!(list.accounts.iter().all(|a| a.account.host.is_none()));
        assert!(list_of(&[vec![t("x"), t("S"), t("2"), t("0"), t("1")]]).is_err());
    }

    #[test]
    fn privilege_mapping() {
        let n = CellValue::Null;
        let p = privilege(&[t("0"), t("G "), t("CONNECT"), n.clone(), n.clone(), n.clone(), n.clone(), n.clone(), t("shop")]).unwrap();
        assert_eq!((p.scope, p.object.as_deref(), p.privilege.as_str(), p.grantable), (PrivilegeScope::Database, Some("shop"), "CONNECT", false));
        let p = privilege(&[t("3"), t("W"), t("SELECT"), n.clone(), n.clone(), n.clone(), n.clone(), t("fixture"), t("shop")]).unwrap();
        assert_eq!((p.scope, p.object.as_deref(), p.grantable), (PrivilegeScope::Schema, Some("fixture"), true));
        let p = privilege(&[t("1"), t("D"), t("UPDATE"), t("fixture"), t("orders"), t("U "), t("total"), n.clone(), t("shop")]).unwrap();
        assert_eq!((p.scope, p.object.as_deref(), p.column.as_deref(), p.privilege.as_str()), (PrivilegeScope::Column, Some("fixture.orders"), Some("total"), "DENY UPDATE"));
        let p = privilege(&[t("1"), t("G"), t("EXECUTE"), t("fixture"), t("p_orders"), t("P "), n.clone(), n.clone(), t("shop")]).unwrap();
        assert_eq!(p.scope, PrivilegeScope::Routine);
        let p = privilege(&[t("1"), t("G"), t("UPDATE"), t("dbo"), t("seq"), t("SO"), n.clone(), n.clone(), t("shop")]).unwrap();
        assert_eq!(p.scope, PrivilegeScope::Sequence);
        let p = privilege(&[t("1"), t("G"), t("SELECT"), t("dbo"), t("v"), t("V "), n.clone(), n.clone(), t("shop")]).unwrap();
        assert_eq!((p.scope, p.via), (PrivilegeScope::Table, None));
        assert!(privilege(&[t("4"), t("G"), t("X"), n.clone(), n.clone(), n.clone(), n.clone(), n.clone(), n.clone()]).is_err());
        assert!(privilege(&[t("0"), t("R"), t("X"), n.clone(), n.clone(), n.clone(), n.clone(), n.clone(), n]).is_err());
    }

    #[test]
    fn kinds_and_system_names() {
        for user in ["S", "U", "G", "E", "X", "C", "K"] {
            assert_eq!(kind_of(user), AccountKind::User);
        }
        assert_eq!(kind_of("R "), AccountKind::Role);
        assert!(!is_system("##", false));
        assert!(!is_system("app", false));
        assert!(is_system("app", true));
    }
}
