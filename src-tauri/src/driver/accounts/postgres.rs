//! PostgreSQL roles, attributes, memberships and privileges, read from the catalogs that
//! hide passwords (`pg_roles`, never `pg_authid`). User management étape 1 plan, Task 2.
//!
//! Read only, and built so that it stays so:
//! - every statement is a constant of [`ALL_SQL`], and [`Call::read`] refuses any other text, so
//!   the guard tests (`accounts::tests`, and the two below) see everything that is sent;
//! - a role name from the interface is only ever a bound parameter; the role is resolved
//!   to its oid first, and that oid is bound too (`CAST($n::text AS oid)`);
//! - catalogs and functions are written with their `pg_catalog.` schema, so a
//!   `search_path` set on the role or the database cannot put another object in their place;
//! - names that come back are data: kept as text, at most `TEXT_PREVIEW_CHARS` characters
//!   each (`Session::query` cuts longer values), never put back into SQL text.
//!
//! Bounds: every statement has a `LIMIT`. Roles and memberships are read `PAGE` rows at a
//! time and refused past [`MAX_ACCOUNTS`] (the wire types have no "truncated" mark for
//! them, so a cut list would look complete); privileges stop at the cap with
//! `truncated: true`.
//!
//! Time: one `list` or `detail` call has [`TIME_LIMIT`] for all its statements. Each one
//! runs through `Session::query_cancellable` with a cancel of its own: past the limit that
//! statement alone is interrupted (never a page, a count or a commit of the same
//! connection, which the accounts dialog shares with the grid), and one still waiting for
//! the connection does not start.
//!
//! Without superuser: PostgreSQL lets every role read these catalogs, so an ordinary role
//! sees what a superuser sees. Where an administrator took that right away, the part that
//! cannot be read becomes a `Limitation` instead of an error (see [`Access`]).
//!
//! Privileges are the ACL entries the server itself explodes (`aclexplode`), on
//! `coalesce(acl, acldefault(type, owner))`: an object whose ACL was never changed has
//! the built-in default, which is how its owner's privileges show up (`via: owner`).
//! Privileges inherited through a role membership are not unfolded, and default
//! privileges (`pg_default_acl`) are not read (spec B.3, étape 4).

use std::task::Poll;
use std::time::Duration;

use tokio::time::Instant;

use super::{
    AccountAttribute, AccountDetail, AccountKind, AccountList, AccountRef, AccountSummary,
    Limitation, MAX_PRIVILEGE_ROWS, PrivilegeRow, PrivilegeScope, RoleGrant, Via,
};
use crate::driver::Session;
use crate::driver::cancel::StatementCancel;
use crate::driver::query::{SqlParam, Statement};
use crate::error::{AppError, AppResult, ErrorKind};
use crate::value::CellValue;

/// How long one `list` or `detail` call may take, all its statements together.
pub const TIME_LIMIT: Duration = Duration::from_secs(30);
/// How long the statement running at the limit gets to stop once its cancel was sent.
pub const CANCEL_GRACE: Duration = Duration::from_secs(5);
/// A cancel that lands between two protocol steps is lost: it is sent again.
const CANCEL_RESEND_INTERVAL: Duration = Duration::from_millis(100);

/// The call reached [`TIME_LIMIT`] (`Query`): its statement was cancelled or never started.
pub const TIMED_OUT: &str = "reading the accounts took too long";
/// The statement still runs [`CANCEL_GRACE`] after the limit (`Connection`, like a cancel
/// that reaches its deadline).
pub const STILL_RUNNING: &str =
    "reading the accounts took too long and the statement could not be cancelled: it is still running";

/// Roles, or memberships of one role, read at most; past it the read is refused
/// ([`TOO_MANY`]) instead of returning a list that looks complete.
pub const MAX_ACCOUNTS: usize = 100_000;
/// `Invalid`: more than [`MAX_ACCOUNTS`] roles or memberships.
pub const TOO_MANY: &str = "this server has more than 100,000 roles: the list is not shown";
/// Rows per statement of a paged read (below `MAX_RESULT_ROWS`, the driver's own cap).
const PAGE: usize = 5_000;

/// The `validUntil` of a role whose password is never valid (`VALID UNTIL '-infinity'`).
pub const ALWAYS_EXPIRED: &str = "expired";

/// `NotFound`: no role of that name (or none the connection may see).
pub const ROLE_NOT_FOUND: &str = "role not found";

/// What the connection's role may read, asked from the server before anything else
/// (`has_table_privilege`), so that a catalog an administrator closed becomes a
/// `Limitation` rather than an error text to recognize. Columns: the current role, the
/// current database, then `pg_roles`, `pg_auth_members` and `pg_proc` readable.
const ACCESS_SQL: &str = "\
SELECT current_user::text, pg_catalog.current_database()::text, \
pg_catalog.has_table_privilege('pg_catalog.pg_roles', 'SELECT'), \
pg_catalog.has_table_privilege('pg_catalog.pg_auth_members', 'SELECT'), \
pg_catalog.has_table_privilege('pg_catalog.pg_proc', 'SELECT')";

/// One page of roles by ascending oid: `$1` the last oid read, `$2` the page size.
const ROLES_SQL: &str = "\
SELECT r.oid::text, r.rolname::text, r.rolcanlogin \
FROM pg_catalog.pg_roles r \
WHERE r.oid > CAST($1::text AS oid) \
ORDER BY r.oid \
LIMIT CAST($2::text AS bigint)";

/// The role named `$1` (compared as text, byte for byte: a name longer than a role name
/// can be is not cut to fit one). `rolvaliduntil` is the date the password stops working,
/// not the password; it is written in UTC, and `infinity` stays as the server prints it.
const ROLE_SQL: &str = r#"
SELECT r.oid::text, r.rolname::text, r.rolsuper, r.rolinherit, r.rolcreaterole,
       r.rolcreatedb, r.rolcanlogin, r.rolreplication, r.rolbypassrls, r.rolconnlimit,
       CASE WHEN pg_catalog.isfinite(r.rolvaliduntil)
            THEN pg_catalog.to_char(r.rolvaliduntil AT TIME ZONE 'UTC',
                                    'YYYY-MM-DD"T"HH24:MI:SS"Z"')
            ELSE r.rolvaliduntil::text END
FROM pg_catalog.pg_roles r
WHERE r.rolname::text COLLATE "C" = $1::text
LIMIT 2"#;

/// The oid of the current role without `pg_roles` (when it cannot be read).
const OWN_OID_SQL: &str = "\
SELECT pg_catalog.to_regrole(pg_catalog.quote_ident(current_user::text))::oid::text";

/// One page of the roles `$3` is a member of, by ascending oid (`$1`, `$2` as in
/// `ROLES_SQL`). PostgreSQL 16 keeps one row per grantor: they are grouped, and the
/// membership has the admin option when any of them gives it.
const MEMBER_OF_SQL: &str = "\
SELECT m.roleid::text, pg_catalog.pg_get_userbyid(m.roleid)::text, \
pg_catalog.bool_or(m.admin_option) \
FROM pg_catalog.pg_auth_members m \
WHERE m.member = CAST($3::text AS oid) AND m.roleid > CAST($1::text AS oid) \
GROUP BY m.roleid \
ORDER BY m.roleid \
LIMIT CAST($2::text AS bigint)";

/// One page of the members of role `$3`, like `MEMBER_OF_SQL`.
const MEMBERS_SQL: &str = "\
SELECT m.member::text, pg_catalog.pg_get_userbyid(m.member)::text, \
pg_catalog.bool_or(m.admin_option) \
FROM pg_catalog.pg_auth_members m \
WHERE m.roleid = CAST($3::text AS oid) AND m.member > CAST($1::text AS oid) \
GROUP BY m.member \
ORDER BY m.member \
LIMIT CAST($2::text AS bigint)";

/// TOAST and temporary schemas hold nothing a privilege is granted on for long.
macro_rules! lasting_schema {
    () => {
        "n.nspname NOT LIKE 'pg!_toast%' ESCAPE '!' \
         AND n.nspname NOT LIKE 'pg!_temp!_%' ESCAPE '!'"
    };
}

/// `lasting_schema`, without the two system schemas.
macro_rules! user_schema {
    () => {
        concat!(
            "n.nspname <> 'pg_catalog' AND n.nspname <> 'information_schema' AND ",
            lasting_schema!()
        )
    };
}

// The privilege statements: `$1` the role's oid, `$2` the most rows to return. Columns:
// scope, object, column, privilege, grantable, granted to PUBLIC, grantee owns the object.
// No ORDER BY: the LIMIT then stops the scan as soon as it is reached (rows are sorted
// once read).

/// Every database of the server, with what `PUBLIC` gets.
const DATABASE_PRIVILEGES_SQL: &str = "\
SELECT 'database'::text, d.datname::text, NULL::text, x.privilege_type::text, \
x.is_grantable, x.grantee = 0, x.grantee = d.datdba \
FROM pg_catalog.pg_database d \
CROSS JOIN LATERAL pg_catalog.aclexplode(\
coalesce(d.datacl, pg_catalog.acldefault('d', d.datdba))) AS x \
WHERE x.grantee = CAST($1::text AS oid) OR x.grantee = 0 \
LIMIT CAST($2::text AS bigint)";

/// The schemas of the current database but the system ones, with what `PUBLIC` gets.
const SCHEMA_PRIVILEGES_SQL: &str = concat!(
    "SELECT 'schema'::text, n.nspname::text, NULL::text, x.privilege_type::text, \
     x.is_grantable, x.grantee = 0, x.grantee = n.nspowner \
     FROM pg_catalog.pg_namespace n \
     CROSS JOIN LATERAL pg_catalog.aclexplode(\
     coalesce(n.nspacl, pg_catalog.acldefault('n', n.nspowner))) AS x \
     WHERE (x.grantee = CAST($1::text AS oid) OR x.grantee = 0) AND ",
    user_schema!(),
    " LIMIT CAST($2::text AS bigint)"
);

/// Tables, views, materialized views, foreign and partitioned tables (`table`) and
/// sequences of the current database. In the two system schemas only what was granted to
/// another role than the owner (a grant on a catalog matters; the hundreds of catalogs
/// their owner has every right on do not, and would fill the cap).
const RELATION_PRIVILEGES_SQL: &str = concat!(
    r#"SELECT CASE WHEN c.relkind = 'S' THEN 'sequence'::text ELSE 'table'::text END,
       pg_catalog.format('%s.%s', n.nspname, c.relname), NULL::text,
       x.privilege_type::text, x.is_grantable, false, x.grantee = c.relowner
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
CROSS JOIN LATERAL pg_catalog.aclexplode(coalesce(c.relacl, pg_catalog.acldefault(
    CASE WHEN c.relkind = 'S' THEN 's'::"char" ELSE 'r'::"char" END, c.relowner))) AS x
WHERE x.grantee = CAST($1::text AS oid)
  AND c.relkind IN ('r', 'v', 'm', 'f', 'p', 'S')
  AND ((n.nspname <> 'pg_catalog' AND n.nspname <> 'information_schema')
       OR (c.relacl IS NOT NULL AND x.grantee <> c.relowner))
  AND "#,
    lasting_schema!(),
    " LIMIT CAST($2::text AS bigint)"
);

/// Columns that have an ACL of their own (a column has no default one).
const COLUMN_PRIVILEGES_SQL: &str = concat!(
    "SELECT 'column'::text, pg_catalog.format('%s.%s', n.nspname, c.relname), \
     a.attname::text, x.privilege_type::text, x.is_grantable, false, \
     x.grantee = c.relowner \
     FROM pg_catalog.pg_attribute a \
     JOIN pg_catalog.pg_class c ON c.oid = a.attrelid \
     JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
     CROSS JOIN LATERAL pg_catalog.aclexplode(a.attacl) AS x \
     WHERE a.attacl IS NOT NULL AND NOT a.attisdropped \
     AND x.grantee = CAST($1::text AS oid) AND ",
    lasting_schema!(),
    " LIMIT CAST($2::text AS bigint)"
);

/// Functions and procedures outside the system schemas. No `PUBLIC` row: every function
/// has one by default (`EXECUTE`).
const ROUTINE_PRIVILEGES_SQL: &str = concat!(
    "SELECT 'routine'::text, pg_catalog.format('%s.%s(%s)', n.nspname, p.proname, \
     pg_catalog.pg_get_function_identity_arguments(p.oid)), NULL::text, \
     x.privilege_type::text, x.is_grantable, false, x.grantee = p.proowner \
     FROM pg_catalog.pg_proc p \
     JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
     CROSS JOIN LATERAL pg_catalog.aclexplode(\
     coalesce(p.proacl, pg_catalog.acldefault('f', p.proowner))) AS x \
     WHERE x.grantee = CAST($1::text AS oid) AND ",
    user_schema!(),
    " LIMIT CAST($2::text AS bigint)"
);

/// Every statement this file runs (checked by `accounts::tests`); [`read`] sends nothing
/// else.
pub const ALL_SQL: &[&str] = &[
    ACCESS_SQL,
    ROLES_SQL,
    ROLE_SQL,
    OWN_OID_SQL,
    MEMBER_OF_SQL,
    MEMBERS_SQL,
    DATABASE_PRIVILEGES_SQL,
    SCHEMA_PRIVILEGES_SQL,
    RELATION_PRIVILEGES_SQL,
    COLUMN_PRIVILEGES_SQL,
    ROUTINE_PRIVILEGES_SQL,
];

fn unexpected() -> AppError {
    AppError::new(ErrorKind::Query, "unexpected answer from the server catalogs")
}

fn not_found() -> AppError {
    AppError::new(ErrorKind::NotFound, ROLE_NOT_FOUND)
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
    /// `limit` is never more than [`TIME_LIMIT`].
    fn new(s: &'a dyn Session, limit: Duration) -> Self {
        Call {
            s,
            deadline: Instant::now() + limit.min(TIME_LIMIT),
        }
    }

    /// Runs one statement of [`ALL_SQL`] with its values bound; any other text is refused
    /// before it reaches the server. A cancel from outside (`Cancelled`) and a lost
    /// connection come back as they are.
    ///
    /// At the call's deadline the statement's own cancel is requested: a statement still
    /// waiting for the connection (behind a commit or a page) will not start, and the call
    /// ends at once; a running one is interrupted, it alone (the driver arms the cancel
    /// only while the statement holds the connection, and never sends one once it
    /// returned), re-sent every [`CANCEL_RESEND_INTERVAL`] for at most [`CANCEL_GRACE`]
    /// while the statement is still awaited. Both end with [`TIMED_OUT`]; a statement that
    /// ends on its own in that time keeps its result, one that still runs at the end is
    /// [`STILL_RUNNING`].
    async fn read(&self, sql: &'static str, params: &[&str]) -> AppResult<Vec<Vec<CellValue>>> {
        if !ALL_SQL.contains(&sql) {
            return Err(AppError::new(
                ErrorKind::Invalid,
                "statement not listed in ALL_SQL",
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
        let mut call = std::pin::pin!(self.s.query_cancellable(&stmt, &cancel));
        if let Ok(done) = tokio::time::timeout_at(self.deadline, &mut call).await {
            return Ok(done?.rows);
        }
        cancel.request();
        let give_up = Instant::now() + CANCEL_GRACE;
        // Whether a cancel of ours reached the server: a `Cancelled` that follows cannot
        // be told from one asked from outside, and the limit did pass.
        let mut sent = false;
        loop {
            if !cancel.is_armed() {
                // It never got the connection, and will not start now; or it has just
                // returned, with its result.
                let polled = std::future::poll_fn(|cx| Poll::Ready(call.as_mut().poll(cx))).await;
                return match polled {
                    Poll::Ready(Ok(done)) => Ok(done.rows),
                    Poll::Ready(Err(e)) if e.kind != ErrorKind::Cancelled => Err(e),
                    _ => Err(timed_out()),
                };
            }
            let now = Instant::now();
            if now >= give_up {
                return Err(AppError::new(ErrorKind::Connection, STILL_RUNNING));
            }
            // A failed cancel request is tried again; `give_up` bounds all of them.
            if let Ok(Ok(true)) = tokio::time::timeout_at(give_up, cancel.send()).await {
                sent = true;
            }
            let next = (now + CANCEL_RESEND_INTERVAL).min(give_up);
            match tokio::time::timeout_at(next, &mut call).await {
                Ok(Ok(done)) => return Ok(done.rows),
                Ok(Err(e)) if e.kind == ErrorKind::Cancelled && sent => return Err(timed_out()),
                Ok(Err(e)) => return Err(e),
                Err(_) => {}
            }
        }
    }
}

/// A text cell; a value the driver cut (`LongText`) keeps its bounded preview.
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
    match row.get(i) {
        Some(CellValue::Bool(b)) => Ok(*b),
        _ => Err(unexpected()),
    }
}

/// An oid as the server wrote it, checked to be one before it is bound again.
fn oid(row: &[CellValue], i: usize) -> AppResult<String> {
    let s = required(row, i)?;
    match s.parse::<u32>() {
        Ok(_) => Ok(s),
        Err(_) => Err(unexpected()),
    }
}

/// What the connection's role may read. A closed catalog becomes a limitation:
/// `pg_roles` → only the current role (`OwnAccountOnly`), `pg_auth_members` →
/// `RolesHidden`, `pg_proc` → `RoutinesHidden`. The catalogs the rest of the application
/// cannot work without either (`pg_database`, `pg_namespace`, `pg_class`,
/// `pg_attribute`) have none: their error comes back as the server words it.
struct Access {
    user: String,
    database: String,
    roles: bool,
    memberships: bool,
    routines: bool,
}

async fn access(call: &Call<'_>) -> AppResult<Access> {
    let rows = call.read(ACCESS_SQL, &[]).await?;
    let row = rows.first().ok_or_else(unexpected)?;
    Ok(Access {
        user: required(row, 0)?,
        database: required(row, 1)?,
        roles: flag(row, 2)?,
        memberships: flag(row, 3)?,
        routines: flag(row, 4)?,
    })
}

/// Every row of a paged statement (first column: the oid it is ordered by; `$1` the last
/// one read, `$2` the page size, then `fixed`). More than [`MAX_ACCOUNTS`] rows is an
/// error, which also bounds the loop whatever the server answers.
async fn all_pages(
    call: &Call<'_>,
    sql: &'static str,
    fixed: &[&str],
) -> AppResult<Vec<Vec<CellValue>>> {
    let page_size = PAGE.to_string();
    let mut after = String::from("0");
    let mut out: Vec<Vec<CellValue>> = Vec::new();
    loop {
        let mut params = vec![after.as_str(), page_size.as_str()];
        params.extend_from_slice(fixed);
        let page = call.read(sql, &params).await?;
        let full = page.len() >= PAGE;
        if let Some(last) = page.last() {
            after = oid(last, 0)?;
        }
        out.extend(page);
        if out.len() > MAX_ACCOUNTS {
            return Err(AppError::new(ErrorKind::Invalid, TOO_MANY));
        }
        if !full {
            return Ok(out);
        }
    }
}

fn role_ref(name: String) -> AccountRef {
    AccountRef { name, host: None }
}

/// Without regard to case first, so `Admin` and `app` sit together.
fn name_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then(a.cmp(b))
}

/// PostgreSQL keeps the `pg_` prefix for its predefined roles (`CREATE ROLE` refuses it).
fn is_system(name: &str) -> bool {
    name.starts_with("pg_")
}

fn kind_of(can_login: bool) -> AccountKind {
    if can_login {
        AccountKind::User
    } else {
        AccountKind::Role
    }
}

/// Every role of the server, sorted by name. When `pg_roles` cannot be read: the current
/// role alone, with `OwnAccountOnly`.
pub async fn list(s: &dyn Session) -> AppResult<AccountList> {
    list_within(s, TIME_LIMIT).await
}

/// [`list`] with at most `limit` (never more than [`TIME_LIMIT`]) for the whole call;
/// public for the integration tests.
pub async fn list_within(s: &dyn Session, limit: Duration) -> AppResult<AccountList> {
    let call = &Call::new(s, limit);
    let access = access(call).await?;
    if !access.roles {
        return Ok(AccountList {
            accounts: vec![AccountSummary {
                system: is_system(&access.user),
                account: role_ref(access.user),
                // It is connected.
                kind: AccountKind::User,
                locked: false,
            }],
            limitations: vec![Limitation::OwnAccountOnly],
        });
    }
    let mut accounts = Vec::new();
    for row in all_pages(call, ROLES_SQL, &[]).await? {
        let name = required(&row, 1)?;
        accounts.push(AccountSummary {
            system: is_system(&name),
            account: role_ref(name),
            kind: kind_of(flag(&row, 2)?),
            locked: false,
        });
    }
    accounts.sort_by(|a, b| name_order(&a.account.name, &b.account.name));
    Ok(AccountList {
        accounts,
        limitations: Vec::new(),
    })
}

pub async fn detail(s: &dyn Session, a: &AccountRef) -> AppResult<AccountDetail> {
    detail_capped(s, a, MAX_PRIVILEGE_ROWS).await
}

fn attribute(key: &str, value: Option<String>) -> AccountAttribute {
    AccountAttribute {
        key: key.to_string(),
        value,
    }
}

/// The role named `a.name`: its oid, kind and attributes (`NotFound` when there is none).
async fn role(
    call: &Call<'_>,
    a: &AccountRef,
) -> AppResult<(String, AccountKind, Vec<AccountAttribute>)> {
    let rows = call.read(ROLE_SQL, &[a.name.as_str()]).await?;
    // The comparison is redone here: only the exact name is that role.
    let row = match rows.as_slice() {
        [row] if text(row, 1)?.as_deref() == Some(a.name.as_str()) => row,
        _ => return Err(not_found()),
    };
    let truth = |i: usize| Ok::<_, AppError>(Some(flag(row, i)?.to_string()));
    let can_login = flag(row, 6)?;
    let connection_limit = match row.get(9) {
        // -1: no limit.
        Some(CellValue::Int(n)) if *n >= 0 => Some(n.to_string()),
        Some(CellValue::Int(_)) => None,
        _ => return Err(unexpected()),
    };
    // No date, or `infinity`: the password never expires. `-infinity`: it never works.
    let valid_until = match text(row, 10)?.as_deref() {
        None | Some("infinity") => None,
        Some("-infinity") => Some(ALWAYS_EXPIRED.to_string()),
        Some(date) => Some(date.to_string()),
    };
    let attributes = vec![
        attribute("superuser", truth(2)?),
        attribute("inherit", truth(3)?),
        attribute("createRole", truth(4)?),
        attribute("createDb", truth(5)?),
        attribute("canLogin", Some(can_login.to_string())),
        attribute("replication", truth(7)?),
        attribute("bypassRls", truth(8)?),
        attribute("connectionLimit", connection_limit),
        attribute("validUntil", valid_until),
    ];
    Ok((oid(row, 0)?, kind_of(can_login), attributes))
}

/// The grants of a paged membership statement, sorted by role name.
async fn grants(
    call: &Call<'_>,
    sql: &'static str,
    role_oid: &str,
) -> AppResult<Vec<RoleGrant>> {
    let mut out = Vec::new();
    for row in all_pages(call, sql, &[role_oid]).await? {
        out.push(RoleGrant {
            role: role_ref(required(&row, 1)?),
            admin: flag(&row, 2)?,
        });
    }
    out.sort_by(|a, b| name_order(&a.role.name, &b.role.name));
    Ok(out)
}

fn privilege(row: &[CellValue]) -> AppResult<PrivilegeRow> {
    let scope = match required(row, 0)?.as_str() {
        "database" => PrivilegeScope::Database,
        "schema" => PrivilegeScope::Schema,
        "table" => PrivilegeScope::Table,
        "sequence" => PrivilegeScope::Sequence,
        "column" => PrivilegeScope::Column,
        "routine" => PrivilegeScope::Routine,
        _ => return Err(unexpected()),
    };
    let via = if flag(row, 5)? {
        Some(Via::Public)
    } else if flag(row, 6)? {
        Some(Via::Owner)
    } else {
        None
    };
    Ok(PrivilegeRow {
        scope,
        object: Some(required(row, 1)?),
        column: text(row, 2)?,
        privilege: required(row, 3)?,
        grantable: flag(row, 4)?,
        via,
    })
}

/// The order of the scopes in the interface (the wire type's own order).
fn scope_rank(scope: PrivilegeScope) -> u8 {
    match scope {
        PrivilegeScope::Global => 0,
        PrivilegeScope::Database => 1,
        PrivilegeScope::Schema => 2,
        PrivilegeScope::Table => 3,
        PrivilegeScope::Column => 4,
        PrivilegeScope::Routine => 5,
        PrivilegeScope::Sequence => 6,
    }
}

fn via_rank(via: Option<Via>) -> u8 {
    match via {
        None => 0,
        Some(Via::Owner) => 1,
        Some(Via::Public) => 2,
    }
}

/// [`detail`] with at most `cap` privilege rows (never more than `MAX_PRIVILEGE_ROWS`);
/// public for the cap's integration test.
pub async fn detail_capped(
    s: &dyn Session,
    a: &AccountRef,
    cap: usize,
) -> AppResult<AccountDetail> {
    detail_within(s, a, cap, TIME_LIMIT).await
}

/// [`detail_capped`] with at most `limit` (never more than [`TIME_LIMIT`]) for the whole
/// call; public for the integration tests.
pub async fn detail_within(
    s: &dyn Session,
    a: &AccountRef,
    cap: usize,
    limit: Duration,
) -> AppResult<AccountDetail> {
    // A PostgreSQL role has no host.
    if a.host.is_some() {
        return Err(not_found());
    }
    let cap = cap.min(MAX_PRIVILEGE_ROWS);
    let call = &Call::new(s, limit);
    let access = access(call).await?;
    let mut limitations = Vec::new();

    let (role_oid, kind, attributes) = if access.roles {
        role(call, a).await?
    } else {
        // Only the current role can be told apart without `pg_roles`; its attributes
        // cannot be read.
        if a.name != access.user {
            return Err(not_found());
        }
        limitations.push(Limitation::OwnAccountOnly);
        let rows = call.read(OWN_OID_SQL, &[]).await?;
        let own = match rows.first() {
            Some(row) if text(row, 0)?.is_some() => oid(row, 0)?,
            _ => return Err(not_found()),
        };
        (own, AccountKind::User, Vec::new())
    };

    let (member_of, members) = if access.memberships {
        (
            grants(call, MEMBER_OF_SQL, &role_oid).await?,
            grants(call, MEMBERS_SQL, &role_oid).await?,
        )
    } else {
        limitations.push(Limitation::RolesHidden);
        (Vec::new(), Vec::new())
    };

    let mut sources = vec![
        DATABASE_PRIVILEGES_SQL,
        SCHEMA_PRIVILEGES_SQL,
        RELATION_PRIVILEGES_SQL,
        COLUMN_PRIVILEGES_SQL,
    ];
    if access.routines {
        sources.push(ROUTINE_PRIVILEGES_SQL);
    } else {
        limitations.push(Limitation::RoutinesHidden);
    }
    let mut privileges = Vec::new();
    let mut truncated = false;
    for sql in sources {
        // One row more than the room left tells a full list from a cut one.
        let room = (cap + 1 - privileges.len()).to_string();
        for row in call.read(sql, &[role_oid.as_str(), room.as_str()]).await? {
            privileges.push(privilege(&row)?);
        }
        if privileges.len() > cap {
            privileges.truncate(cap);
            truncated = true;
            break;
        }
    }
    privileges.sort_by(|a, b| {
        scope_rank(a.scope)
            .cmp(&scope_rank(b.scope))
            .then_with(|| a.object.cmp(&b.object))
            .then_with(|| a.column.cmp(&b.column))
            .then_with(|| a.privilege.cmp(&b.privilege))
            .then_with(|| via_rank(a.via).cmp(&via_rank(b.via)))
    });

    Ok(AccountDetail {
        account: role_ref(a.name.clone()),
        kind,
        attributes,
        member_of,
        members,
        privileges,
        truncated,
        database: Some(access.database),
        limitations,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;

    use super::*;
    use crate::driver::catalog::{Catalog, DbRoutine};
    use crate::driver::dml::ApplyOutcome;
    use crate::driver::meta::TableInfo;
    use crate::driver::{
        Canceller, DbObject, Dialect, ObjectRef, ResultSet, RowCount, SessionBase,
        StatementOutcome,
    };
    use crate::safety::{StatementClass, classify};

    #[test]
    fn every_statement_is_a_read() {
        assert_eq!(ALL_SQL.len(), 11);
        for sql in ALL_SQL {
            assert_eq!(classify(Dialect::Postgres, sql), StatementClass::Read, "{sql}");
        }
    }

    #[test]
    fn sql_never_reads_secrets() {
        for sql in ALL_SQL {
            let found = crate::driver::accounts::secrets_in(Dialect::Postgres, sql);
            assert!(found.is_empty(), "{found:?} in {sql}");
            // Nothing a `search_path` could redirect: every catalog is written with its
            // schema.
            let lower = sql.to_lowercase();
            for (i, _) in lower.match_indices("pg_") {
                let qualified =
                    lower[..i].ends_with("pg_catalog.") || lower[i..].starts_with("pg_catalog");
                assert!(qualified, "unqualified name at {i} in {sql}");
            }
        }
    }

    /// What the fake server does with one statement.
    enum Reply {
        Rows(Vec<Vec<CellValue>>),
        Fail(ErrorKind),
        /// Runs until it is cancelled, then fails like a cancelled statement.
        UntilCancelled,
        /// Ignores the cancel.
        Forever,
        /// Never gets the connection (a commit holds it).
        Queued,
        /// Answers after that long, unless it is cancelled first.
        After(Duration, Vec<Vec<CellValue>>),
        /// Ignores this file's cancel and fails as cancelled after that long: someone
        /// else stopped it.
        CancelledByAnother(Duration),
    }

    /// A session that only knows `query_cancellable`, armed and disarmed as a driver does.
    struct Fake {
        answer: Box<dyn Fn(&Statement) -> Reply + Send + Sync>,
        /// The statements that got the connection.
        seen: Mutex<Vec<Statement>>,
        cancels: Arc<AtomicUsize>,
        cancelled: Arc<tokio::sync::Notify>,
        /// The cancel requests fail (the server cannot be reached for them).
        cancel_fails: Arc<AtomicBool>,
    }

    impl Fake {
        fn new(answer: impl Fn(&Statement) -> Reply + Send + Sync + 'static) -> Self {
            Fake {
                answer: Box::new(answer),
                seen: Mutex::new(Vec::new()),
                cancels: Arc::new(AtomicUsize::new(0)),
                cancelled: Arc::new(tokio::sync::Notify::new()),
                cancel_fails: Arc::new(AtomicBool::new(false)),
            }
        }

        fn seen(&self) -> Vec<Statement> {
            self.seen.lock().unwrap().clone()
        }

        fn ran(&self, sql: &str) -> usize {
            self.seen().iter().filter(|s| s.sql == sql).count()
        }

        fn cancels(&self) -> usize {
            self.cancels.load(Ordering::SeqCst)
        }
    }

    struct FakeCanceller {
        count: Arc<AtomicUsize>,
        cancelled: Arc<tokio::sync::Notify>,
        fails: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Canceller for FakeCanceller {
        async fn cancel(&self) -> AppResult<()> {
            self.count.fetch_add(1, Ordering::SeqCst);
            if self.fails.load(Ordering::SeqCst) {
                return Err(AppError::new(ErrorKind::Connection, "no route"));
            }
            self.cancelled.notify_one();
            Ok(())
        }
    }

    fn cancelled_by_server() -> AppError {
        AppError::new(ErrorKind::Cancelled, "canceling statement due to user request")
    }

    fn stub<T>() -> AppResult<T> {
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }

    #[async_trait]
    impl SessionBase for Fake {
        fn server_version(&self) -> String {
            "16.0".into()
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
                count: self.cancels.clone(),
                cancelled: self.cancelled.clone(),
                fails: self.cancel_fails.clone(),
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
            Dialect::Postgres
        }
        /// Not used: a plain query could only be stopped by a cancel of the whole session.
        async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
            stub()
        }
        async fn query_cancellable(
            &self,
            stmt: &Statement,
            cancel: &StatementCancel,
        ) -> AppResult<ResultSet> {
            let reply = (self.answer)(stmt);
            if matches!(reply, Reply::Queued) {
                return std::future::pending().await;
            }
            cancel.arm(self.canceller())?;
            self.seen.lock().unwrap().push(stmt.clone());
            let rows = match reply {
                Reply::Rows(rows) => Ok(rows),
                Reply::Fail(kind) => Err(AppError::new(kind, "from the server")),
                Reply::UntilCancelled => {
                    self.cancelled.notified().await;
                    Err(cancelled_by_server())
                }
                Reply::Forever | Reply::Queued => std::future::pending().await,
                Reply::After(wait, rows) => tokio::select! {
                    _ = tokio::time::sleep(wait) => Ok(rows),
                    _ = self.cancelled.notified() => Err(cancelled_by_server()),
                },
                Reply::CancelledByAnother(wait) => {
                    tokio::time::sleep(wait).await;
                    Err(cancelled_by_server())
                }
            };
            cancel.disarm().await;
            rows.map(|rows| ResultSet {
                columns: vec![],
                rows,
                truncated: false,
            })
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
        CellValue::Text(s.into())
    }

    fn b(v: bool) -> CellValue {
        CellValue::Bool(v)
    }

    /// The `ACCESS_SQL` row of role `me` in database `shop`.
    fn access_row(roles: bool, memberships: bool, routines: bool) -> Reply {
        Reply::Rows(vec![vec![
            t("me"),
            t("shop"),
            b(roles),
            b(memberships),
            b(routines),
        ]])
    }

    fn param(stmt: &Statement, i: usize) -> String {
        match &stmt.params[i] {
            SqlParam::Text(s) => s.clone(),
            SqlParam::Bytes(_) => panic!("bytes parameter"),
        }
    }

    fn role_row(oid: &str, name: &str) -> Vec<CellValue> {
        vec![
            t(oid),
            t(name),
            b(false),
            b(true),
            b(false),
            b(true),
            b(true),
            b(false),
            b(false),
            CellValue::Int(-1),
            CellValue::Null,
        ]
    }

    fn privilege_row(scope: &str, object: &str, privilege: &str) -> Vec<CellValue> {
        vec![
            t(scope),
            t(object),
            CellValue::Null,
            t(privilege),
            b(false),
            b(false),
            b(false),
        ]
    }

    fn account(name: &str) -> AccountRef {
        role_ref(name.to_string())
    }

    #[tokio::test]
    async fn unlisted_statement_is_refused() {
        let fake = Fake::new(|_| Reply::Rows(vec![]));
        let call = Call::new(&fake, TIME_LIMIT);
        let err = call.read("SELECT 1", &[]).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert!(fake.seen().is_empty());
    }

    fn is_timeout(err: &AppError) -> bool {
        (err.kind, err.message.as_str()) == (ErrorKind::Query, TIMED_OUT)
    }

    #[tokio::test(start_paused = true)]
    async fn slow_statement_is_cancelled_at_the_limit() {
        let fake = Fake::new(|_| Reply::UntilCancelled);
        let start = Instant::now();
        let err = list(&fake).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(fake.cancels(), 1);
        let took = start.elapsed();
        assert!(took >= TIME_LIMIT && took < TIME_LIMIT + Duration::from_secs(1), "{took:?}");
        // Nothing else was sent after the statement that timed out.
        assert_eq!(fake.seen().len(), 1);

        // The limit can be lowered (tests), never raised.
        let fake = Fake::new(|_| Reply::UntilCancelled);
        let start = Instant::now();
        let err = list_within(&fake, Duration::from_secs(2)).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert!(start.elapsed() < Duration::from_secs(3));
        let fake = Fake::new(|_| Reply::UntilCancelled);
        let start = Instant::now();
        let err = detail_within(&fake, &account("me"), 10, Duration::MAX).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert!(start.elapsed() < TIME_LIMIT + Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn statement_that_ignores_the_cancel_is_reported_as_still_running() {
        let fake = Fake::new(|_| Reply::Forever);
        let start = Instant::now();
        let err = detail(&fake, &account("me")).await.unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Connection, STILL_RUNNING)
        );
        assert!(fake.cancels() > 1, "the cancel is re-sent");
        assert_eq!(start.elapsed(), TIME_LIMIT + CANCEL_GRACE);
    }

    /// The connection is busy with something else (a commit) for longer than the limit:
    /// the statement never starts, and nothing is cancelled, since a cancel would hit
    /// that other work.
    #[tokio::test(start_paused = true)]
    async fn statement_still_queued_at_the_limit_never_starts() {
        let fake = Fake::new(|_| Reply::Queued);
        let start = Instant::now();
        let err = list(&fake).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(start.elapsed(), TIME_LIMIT);
        assert_eq!(fake.cancels(), 0);
        assert!(fake.seen().is_empty());

        // The same behind a first statement that ran.
        let fake = Fake::new(|s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, true, true),
            _ => Reply::Queued,
        });
        let err = detail(&fake, &account("me")).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(fake.cancels(), 0);
        assert_eq!(fake.seen().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_whole_call_has_one_limit() {
        // Each statement takes 12 s: the third one is running at 30 s.
        let slow = |wait: u64| {
            Fake::new(move |s| {
                let rows = match s.sql.as_str() {
                    ACCESS_SQL => vec![vec![t("me"), t("shop"), b(true), b(true), b(true)]],
                    ROLE_SQL => vec![role_row("10", "me")],
                    _ => vec![],
                };
                Reply::After(Duration::from_secs(wait), rows)
            })
        };
        let fake = slow(12);
        let start = Instant::now();
        let err = detail(&fake, &account("me")).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        let took = start.elapsed();
        assert!(took >= TIME_LIMIT && took < TIME_LIMIT + Duration::from_secs(1), "{took:?}");
        assert_eq!(fake.seen().len(), 3);
        assert_eq!(fake.cancels(), 1);

        // 15 s each: the second one ends as the limit is reached; the third is not sent.
        let fake = slow(15);
        let start = Instant::now();
        let err = detail(&fake, &account("me")).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(start.elapsed(), TIME_LIMIT);
        assert_eq!(fake.seen().len(), 2);
        assert_eq!(fake.cancels(), 0);

        // Pages of roles count against the same limit.
        let fake = Fake::new(|s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, true, true),
            _ => {
                let after: usize = param(s, 0).parse().unwrap();
                let page = (after + 1..=after + PAGE)
                    .map(|i| vec![t(&i.to_string()), t(&format!("r{i}")), b(true)])
                    .collect();
                Reply::After(Duration::from_secs(7), page)
            }
        });
        let err = list(&fake).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
        assert_eq!(fake.ran(ROLES_SQL), 5);
    }

    /// Past the limit, a `Cancelled` is the timeout when a cancel of this file was sent;
    /// when none could be sent, it came from outside and stays `Cancelled`.
    #[tokio::test(start_paused = true)]
    async fn cancel_from_outside_during_the_grace_time() {
        let late = TIME_LIMIT + Duration::from_secs(1);
        let fake = Fake::new(move |_| Reply::CancelledByAnother(late));
        fake.cancel_fails.store(true, Ordering::SeqCst);
        let err = list(&fake).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled, "{err:?}");
        assert!(fake.cancels() > 1, "a failed cancel is tried again");

        let fake = Fake::new(move |_| Reply::CancelledByAnother(late));
        let err = list(&fake).await.unwrap_err();
        assert!(is_timeout(&err), "{err:?}");
    }

    #[tokio::test]
    async fn user_cancel_and_lost_connection_pass_through() {
        for kind in [ErrorKind::Cancelled, ErrorKind::ConnectionLost] {
            let fake = Fake::new(move |_| Reply::Fail(kind));
            assert_eq!(list(&fake).await.unwrap_err().kind, kind);
            assert_eq!(detail(&fake, &account("me")).await.unwrap_err().kind, kind);
            // Later, on an optional part: still an error, never a limitation.
            let fake = Fake::new(move |s| match s.sql.as_str() {
                ACCESS_SQL => access_row(true, true, true),
                ROLE_SQL => Reply::Rows(vec![role_row("10", "me")]),
                _ => Reply::Fail(kind),
            });
            assert_eq!(detail(&fake, &account("me")).await.unwrap_err().kind, kind);
        }
    }

    /// A server with `total` roles (oids 1..=total), or one that never runs out.
    fn role_server(total: Option<usize>) -> Fake {
        Fake::new(move |s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, true, true),
            ROLES_SQL => {
                let after: usize = param(s, 0).parse().unwrap();
                let limit: usize = param(s, 1).parse().unwrap();
                let last = total.map_or(after + limit, |t| t.min(after + limit));
                Reply::Rows(
                    (after + 1..=last)
                        .map(|i| vec![t(&i.to_string()), t(&format!("r{i:06}")), b(i % 2 == 0)])
                        .collect(),
                )
            }
            _ => Reply::Fail(ErrorKind::Query),
        })
    }

    #[tokio::test]
    async fn roles_are_read_by_pages_and_bounded() {
        let fake = role_server(Some(PAGE + 7));
        let got = list(&fake).await.unwrap();
        assert_eq!(got.accounts.len(), PAGE + 7);
        assert!(got.limitations.is_empty());
        assert_eq!(got.accounts[0].account, account("r000001"));
        assert_eq!(got.accounts[0].kind, AccountKind::Role);
        assert_eq!(got.accounts[1].kind, AccountKind::User);
        assert_eq!(got.accounts[PAGE + 6].account, account(&format!("r{:06}", PAGE + 7)));
        let pages: Vec<Statement> =
            fake.seen().into_iter().filter(|s| s.sql == ROLES_SQL).collect();
        assert_eq!(pages.len(), 2);
        assert_eq!((param(&pages[0], 0), param(&pages[0], 1)), ("0".into(), PAGE.to_string()));
        assert_eq!(param(&pages[1], 0), PAGE.to_string());

        // Exactly one page: one more (empty) read tells it is the end.
        let fake = role_server(Some(PAGE));
        assert_eq!(list(&fake).await.unwrap().accounts.len(), PAGE);
        assert_eq!(fake.ran(ROLES_SQL), 2);

        // As many as allowed, then one too many: refused, not cut without a word.
        let fake = role_server(Some(MAX_ACCOUNTS));
        assert_eq!(list(&fake).await.unwrap().accounts.len(), MAX_ACCOUNTS);
        let fake = role_server(None);
        let err = list(&fake).await.unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::Invalid, TOO_MANY));
        assert_eq!(fake.ran(ROLES_SQL), MAX_ACCOUNTS / PAGE + 1);
    }

    #[tokio::test]
    async fn names_from_the_server_stay_data() {
        let odd = "we'ird \"role\"\n; DROP ROLE x; --";
        let long = "n".repeat(crate::value::TEXT_PREVIEW_CHARS);
        let cut = long.clone();
        let fake = Fake::new(move |s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, true, true),
            ROLES_SQL if param(s, 0) == "0" => Reply::Rows(vec![
                vec![t("10"), t(odd), b(true)],
                // A name of 1 MiB, as the driver hands it over: cut.
                vec![
                    t("11"),
                    CellValue::LongText {
                        preview: cut.clone(),
                        len: 1 << 20,
                    },
                    b(false),
                ],
                vec![t("12"), t("pg_monitor"), b(false)],
                vec![t("13"), t("Zed"), b(true)],
                vec![t("14"), t("alice"), b(true)],
            ]),
            _ => Reply::Rows(vec![]),
        });
        let got = list(&fake).await.unwrap();
        let names: Vec<&str> = got.accounts.iter().map(|a| a.account.name.as_str()).collect();
        assert_eq!(names, ["alice", long.as_str(), "pg_monitor", odd, "Zed"]);
        let system: Vec<bool> = got.accounts.iter().map(|a| a.system).collect();
        assert_eq!(system, [false, false, true, false, false]);
        assert!(got.accounts.iter().all(|a| a.account.host.is_none() && !a.locked));
        for stmt in fake.seen() {
            assert!(ALL_SQL.contains(&stmt.sql.as_str()));
        }

        // A row that is not what the statement asks for is an error, not a guess.
        for bad in [
            vec![t("10"), CellValue::Int(7), b(true)],
            vec![t("10"), t("a"), t("t")],
            vec![t("ten"), t("a"), b(true)],
            vec![t("10"), CellValue::Null, b(true)],
            vec![t("10")],
        ] {
            let fake = Fake::new(move |s| match s.sql.as_str() {
                ACCESS_SQL => access_row(true, true, true),
                _ => Reply::Rows(vec![bad.clone()]),
            });
            let err = list(&fake).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::Query, "{err:?}");
        }
    }

    /// A server with one role `name` (oid 16384) that is in `staff`, has `app` as a
    /// member, 2 database privileges and 5 on schemas.
    fn detail_server(name: &'static str) -> Fake {
        Fake::new(move |s| {
            let limited = |rows: Vec<Vec<CellValue>>| {
                let limit: usize = param(s, 1).parse().unwrap();
                Reply::Rows(rows.into_iter().take(limit).collect())
            };
            match s.sql.as_str() {
                ACCESS_SQL => access_row(true, true, true),
                ROLE_SQL if param(s, 0) == name => Reply::Rows(vec![role_row("16384", name)]),
                MEMBER_OF_SQL if param(s, 0) == "0" => {
                    Reply::Rows(vec![vec![t("20"), t("staff"), b(true)]])
                }
                MEMBERS_SQL if param(s, 0) == "0" => {
                    Reply::Rows(vec![vec![t("30"), t("app"), b(false)]])
                }
                DATABASE_PRIVILEGES_SQL => limited(vec![
                    privilege_row("database", "shop", "TEMPORARY"),
                    privilege_row("database", "shop", "CONNECT"),
                ]),
                SCHEMA_PRIVILEGES_SQL => limited(
                    (0..5)
                        .map(|i| privilege_row("schema", &format!("s{i}"), "USAGE"))
                        .collect(),
                ),
                ROUTINE_PRIVILEGES_SQL => {
                    limited(vec![privilege_row("routine", "public.f(integer)", "EXECUTE")])
                }
                _ => Reply::Rows(vec![]),
            }
        })
    }

    #[tokio::test]
    async fn a_role_name_is_only_ever_a_parameter() {
        let name = "x'; DROP ROLE y; --";
        let fake = detail_server(name);
        let got = detail(&fake, &account(name)).await.unwrap();
        assert_eq!(got.account, account(name));
        assert_eq!(got.kind, AccountKind::User);
        let attributes: Vec<(&str, Option<&str>)> = got
            .attributes
            .iter()
            .map(|a| (a.key.as_str(), a.value.as_deref()))
            .collect();
        assert_eq!(
            attributes,
            [
                ("superuser", Some("false")),
                ("inherit", Some("true")),
                ("createRole", Some("false")),
                ("createDb", Some("true")),
                ("canLogin", Some("true")),
                ("replication", Some("false")),
                ("bypassRls", Some("false")),
                ("connectionLimit", None),
                ("validUntil", None),
            ]
        );
        assert_eq!(got.member_of, [RoleGrant { role: account("staff"), admin: true }]);
        assert_eq!(got.members, [RoleGrant { role: account("app"), admin: false }]);
        assert_eq!(got.database.as_deref(), Some("shop"));
        assert!(!got.truncated);
        assert!(got.limitations.is_empty());
        let rows: Vec<(PrivilegeScope, &str, &str)> = got
            .privileges
            .iter()
            .map(|p| (p.scope, p.object.as_deref().unwrap(), p.privilege.as_str()))
            .collect();
        assert_eq!(rows.len(), 8);
        assert_eq!(rows[0], (PrivilegeScope::Database, "shop", "CONNECT"));
        assert_eq!(rows[1], (PrivilegeScope::Database, "shop", "TEMPORARY"));
        assert_eq!(rows[2], (PrivilegeScope::Schema, "s0", "USAGE"));
        assert_eq!(rows[7], (PrivilegeScope::Routine, "public.f(integer)", "EXECUTE"));

        let seen = fake.seen();
        assert!(seen.len() >= 9);
        for stmt in &seen {
            assert!(ALL_SQL.contains(&stmt.sql.as_str()), "{}", stmt.sql);
            assert!(!stmt.sql.contains("DROP"));
            let binds_name = stmt.params.contains(&SqlParam::Text(name.into()));
            assert_eq!(binds_name, stmt.sql == ROLE_SQL, "{}", stmt.sql);
        }
        // After the lookup, the role is its oid.
        let by_oid = seen
            .iter()
            .filter(|s| s.params.contains(&SqlParam::Text("16384".into())))
            .count();
        assert_eq!(by_oid, 7);
    }

    #[tokio::test]
    async fn privileges_stop_at_the_cap() {
        let fake = detail_server("me");
        let got = detail_capped(&fake, &account("me"), 4).await.unwrap();
        assert_eq!(got.privileges.len(), 4);
        assert!(got.truncated);
        // Each statement is asked for the room left plus one, and nothing is read once
        // the cap is passed.
        let limit_of = |sql: &str| {
            let seen = fake.seen();
            let stmt = seen.iter().find(|s| s.sql == sql).unwrap();
            param(stmt, 1)
        };
        assert_eq!(limit_of(DATABASE_PRIVILEGES_SQL), "5");
        assert_eq!(limit_of(SCHEMA_PRIVILEGES_SQL), "3");
        assert_eq!(fake.ran(RELATION_PRIVILEGES_SQL), 0);
        assert_eq!(fake.ran(ROUTINE_PRIVILEGES_SQL), 0);

        // Exactly at the cap: complete, not truncated.
        let got = detail_capped(&detail_server("me"), &account("me"), 8).await.unwrap();
        assert_eq!((got.privileges.len(), got.truncated), (8, false));
        let got = detail_capped(&detail_server("me"), &account("me"), 7).await.unwrap();
        assert_eq!((got.privileges.len(), got.truncated), (7, true));
        // A caller cannot raise the cap.
        let fake = detail_server("me");
        detail_capped(&fake, &account("me"), usize::MAX).await.unwrap();
        let seen = fake.seen();
        let first = seen.iter().find(|s| s.sql == DATABASE_PRIVILEGES_SQL).unwrap();
        assert_eq!(param(first, 1), (MAX_PRIVILEGE_ROWS + 1).to_string());
    }

    #[tokio::test]
    async fn unknown_role_host_and_other_name_are_not_found() {
        let fake = detail_server("me");
        let err = detail(&fake, &account("nobody")).await.unwrap_err();
        assert_eq!((err.kind, err.message.as_str()), (ErrorKind::NotFound, ROLE_NOT_FOUND));
        // A PostgreSQL role has no host: nothing is even asked.
        let fake = detail_server("me");
        let with_host = AccountRef {
            name: "me".into(),
            host: Some("%".into()),
        };
        assert_eq!(detail(&fake, &with_host).await.unwrap_err().kind, ErrorKind::NotFound);
        assert!(fake.seen().is_empty());
        // The server answers with another name than the one asked for.
        let fake = Fake::new(|s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, true, true),
            _ => Reply::Rows(vec![role_row("10", "Me")]),
        });
        assert_eq!(
            detail(&fake, &account("me")).await.unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    #[tokio::test]
    async fn closed_catalogs_become_limitations() {
        let closed = || {
            Fake::new(|s| match s.sql.as_str() {
                ACCESS_SQL => access_row(false, false, false),
                OWN_OID_SQL => Reply::Rows(vec![vec![t("16400")]]),
                DATABASE_PRIVILEGES_SQL => {
                    Reply::Rows(vec![privilege_row("database", "shop", "CONNECT")])
                }
                // Reading a closed catalog would fail the whole call.
                ROLES_SQL | ROLE_SQL | MEMBER_OF_SQL | MEMBERS_SQL | ROUTINE_PRIVILEGES_SQL => {
                    Reply::Fail(ErrorKind::Query)
                }
                _ => Reply::Rows(vec![]),
            })
        };
        let fake = closed();
        let got = list(&fake).await.unwrap();
        assert_eq!(
            got,
            AccountList {
                accounts: vec![AccountSummary {
                    account: account("me"),
                    kind: AccountKind::User,
                    system: false,
                    locked: false,
                }],
                limitations: vec![Limitation::OwnAccountOnly],
            }
        );
        assert_eq!(fake.seen().len(), 1);

        let fake = closed();
        let got = detail(&fake, &account("me")).await.unwrap();
        assert_eq!(got.kind, AccountKind::User);
        assert!(got.attributes.is_empty() && got.member_of.is_empty() && got.members.is_empty());
        assert_eq!(got.privileges.len(), 1);
        assert_eq!(
            got.limitations,
            [
                Limitation::OwnAccountOnly,
                Limitation::RolesHidden,
                Limitation::RoutinesHidden
            ]
        );
        // Any other role cannot be told apart from a missing one.
        let err = detail(&closed(), &account("postgres")).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);

        // Only the memberships closed: the rest is whole.
        let fake = Fake::new(|s| match s.sql.as_str() {
            ACCESS_SQL => access_row(true, false, true),
            ROLE_SQL => Reply::Rows(vec![role_row("10", "me")]),
            MEMBER_OF_SQL | MEMBERS_SQL => Reply::Fail(ErrorKind::Query),
            _ => Reply::Rows(vec![]),
        });
        let got = detail(&fake, &account("me")).await.unwrap();
        assert_eq!(got.attributes.len(), 9);
        assert_eq!(got.limitations, [Limitation::RolesHidden]);
    }

    #[tokio::test]
    async fn attributes_follow_the_catalog() {
        let with = |until: CellValue| {
            Fake::new(move |s| match s.sql.as_str() {
                ACCESS_SQL => access_row(true, true, true),
                ROLE_SQL => {
                    let mut row = role_row("10", "me");
                    row[2] = b(true);
                    row[6] = b(false);
                    row[9] = CellValue::Int(3);
                    row[10] = until.clone();
                    Reply::Rows(vec![row])
                }
                _ => Reply::Rows(vec![]),
            })
        };
        let value = |d: &AccountDetail, key: &str| {
            d.attributes.iter().find(|a| a.key == key).unwrap().value.clone()
        };
        let got = detail(&with(t("2031-02-03T04:05:06Z")), &account("me")).await.unwrap();
        assert_eq!(got.kind, AccountKind::Role);
        assert_eq!(value(&got, "superuser").as_deref(), Some("true"));
        assert_eq!(value(&got, "canLogin").as_deref(), Some("false"));
        assert_eq!(value(&got, "connectionLimit").as_deref(), Some("3"));
        assert_eq!(value(&got, "validUntil").as_deref(), Some("2031-02-03T04:05:06Z"));
        let got = detail(&with(t("infinity")), &account("me")).await.unwrap();
        assert_eq!(value(&got, "validUntil"), None);
        let got = detail(&with(t("-infinity")), &account("me")).await.unwrap();
        assert_eq!(value(&got, "validUntil").as_deref(), Some(ALWAYS_EXPIRED));
    }
}
