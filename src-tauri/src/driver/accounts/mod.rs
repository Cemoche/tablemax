//! Accounts, roles and privileges of a server, read only (users and privileges, étape 1).
//!
//! Functions on `&dyn Session`, like `catalog` and `dml`: `list_accounts` and
//! `account_detail` dispatch on the session's dialect to `postgres`, `sqlserver` or `mysql` (MySQL and
//! MariaDB, told apart by `server_version()`); SQLite has no users. Each engine file only
//! reads catalogs, binds every account, role or host name as a parameter, and lists each
//! statement it runs in its `ALL_SQL`: the tests below check that every one is a read and
//! names nothing that holds or prints a password or its hash (spec §B.3), so no password
//! or hash can reach the interface.

use serde::{Deserialize, Serialize};

use super::{Dialect, Session};
use crate::error::{AppError, AppResult, ErrorKind};

pub mod mysql;
pub mod postgres;
pub mod sqlserver;

/// Privilege rows kept in one `AccountDetail`; past it, `truncated` is set.
pub const MAX_PRIVILEGE_ROWS: usize = 5000;

/// The `Invalid` message for a SQLite session.
pub const NO_USERS: &str = "SQLite has no users";

/// A PostgreSQL role (`host: None`), a MySQL / MariaDB account `name@host`, or a MariaDB
/// role (`host: None`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountRef {
    pub name: String,
    pub host: Option<String>,
}

/// `User`: can log in; `Role`: cannot (a group of privileges).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum AccountKind {
    User,
    Role,
}

/// A catalog the connection's account cannot read; the interface writes a note for each
/// instead of failing.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Limitation {
    /// No read access to the account list (`mysql.user`): only the current account.
    OwnAccountOnly,
    /// Role grants cannot be read.
    RolesHidden,
    /// Routine privileges (`mysql.procs_priv`) cannot be read.
    RoutinesHidden,
    /// The global privileges are not read: the list has no `Global` row whatever the
    /// account holds (a MariaDB role: `information_schema` lists the global privileges of
    /// accounts only).
    GlobalPrivilegesHidden,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PrivilegeScope {
    Global,
    Database,
    Schema,
    Table,
    Column,
    Routine,
    Sequence,
}

/// Why a privilege applies other than by a direct grant.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Via {
    /// The account owns the object.
    Owner,
    /// Granted to `PUBLIC`, so to everyone.
    Public,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountSummary {
    pub account: AccountRef,
    pub kind: AccountKind,
    /// A built-in account (`pg_*` roles, `mysql.sys`…), hidden by default.
    pub system: bool,
    pub locked: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountList {
    /// Sorted by name, then host.
    pub accounts: Vec<AccountSummary>,
    pub limitations: Vec<Limitation>,
}

/// One attribute under a stable key (labelled by the interface); booleans are `"true"` /
/// `"false"`, `None` means not applicable or unlimited.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountAttribute {
    pub key: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoleGrant {
    pub role: AccountRef,
    /// Granted with the admin option.
    pub admin: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrivilegeRow {
    pub scope: PrivilegeScope,
    /// `None` for `Global`; else `"db"`, `"schema"`, `"schema.table"`, `"db.table"` or
    /// `"schema.func(args)"`.
    pub object: Option<String>,
    pub column: Option<String>,
    pub privilege: String,
    pub grantable: bool,
    /// `None` for a direct grant.
    pub via: Option<Via>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountDetail {
    pub account: AccountRef,
    pub kind: AccountKind,
    pub attributes: Vec<AccountAttribute>,
    /// Roles the account is a member of.
    pub member_of: Vec<RoleGrant>,
    /// Accounts that are members of this one (a role).
    pub members: Vec<RoleGrant>,
    /// At most `MAX_PRIVILEGE_ROWS`.
    pub privileges: Vec<PrivilegeRow>,
    pub truncated: bool,
    /// PostgreSQL: the database whose objects were read (the current one).
    pub database: Option<String>,
    pub limitations: Vec<Limitation>,
}

fn no_users() -> AppError {
    AppError::new(ErrorKind::Invalid, NO_USERS)
}

/// The accounts and roles of the server `s` is connected to.
pub async fn list_accounts(s: &dyn Session) -> AppResult<AccountList> {
    match s.dialect() {
        Dialect::Postgres => postgres::list(s).await,
        Dialect::MySql => mysql::list(s).await,
        Dialect::SqlServer => sqlserver::list(s).await,
        Dialect::Sqlite => Err(no_users()),
        Dialect::ClickHouse => Err(super::not_supported()),
    }
}

/// Attributes, role memberships and privileges of `a` (`NotFound` when the server does not
/// show it).
pub async fn account_detail(s: &dyn Session, a: &AccountRef) -> AppResult<AccountDetail> {
    match s.dialect() {
        Dialect::Postgres => postgres::detail(s, a).await,
        Dialect::MySql => mysql::detail(s, a).await,
        Dialect::SqlServer => sqlserver::detail(s, a).await,
        Dialect::Sqlite => Err(no_users()),
        Dialect::ClickHouse => Err(super::not_supported()),
    }
}

/// Where a password or its hash lives or is printed (spec §B.3): no statement of
/// `postgres::ALL_SQL` may name one.
#[cfg(test)]
pub(crate) const PG_SECRET_WORDS: &[&str] =
    &["pg_authid", "rolpassword", "pg_shadow", "pg_user", "passwd"];

/// The same for `mysql::ALL_SQL`. `priv` is the whole `mysql.global_priv` JSON (MariaDB):
/// only one named key of it may be read, written `JSON_VALUE(Priv, '$.<key>')`.
#[cfg(test)]
pub(crate) const MYSQL_SECRET_WORDS: &[&str] = &[
    "authentication_string",
    "password",
    "priv",
    "show grants",
    "show create user",
];

/// The same for `sqlserver::ALL_SQL`: `sys.sql_logins` holds `password_hash`, the old
/// compatibility views `syslogins` / `sysxlogins` a `password` column, `LOGINPROPERTY` reads
/// `PasswordHash`, and the password functions compare or hash one.
#[cfg(test)]
pub(crate) const SQLSERVER_SECRET_WORDS: &[&str] = &[
    "password_hash",
    "password",
    "sql_logins",
    "syslogins",
    "sysxlogins",
    "loginproperty",
    "pwdcompare",
    "pwdencrypt",
];

/// What in `sql` could read or print a password or its hash: the secret words of its
/// dialect (whole words, any case, a run of whitespace read as one space, wherever they
/// are: code, strings, comments), then `"*"` for any `*` but `count(*)`
/// (`safety::star_outside_count`): account statements name every column they read.
#[cfg(test)]
pub(crate) fn secrets_in(dialect: Dialect, sql: &str) -> Vec<&'static str> {
    let words = match dialect {
        Dialect::Postgres => PG_SECRET_WORDS,
        Dialect::MySql => MYSQL_SECRET_WORDS,
        Dialect::SqlServer => SQLSERVER_SECRET_WORDS,
        Dialect::Sqlite | Dialect::ClickHouse => &[],
    };
    let text = sql
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let text = without_one_key_reads(&text);
    let mut found: Vec<&'static str> = words
        .iter()
        .copied()
        .filter(|w| contains_word(&text, w))
        .collect();
    // The shared lexer has no T-SQL reading (it fails closed): a SQL Server statement has
    // no `*` at all, `COUNT(*)` included.
    let star = match dialect {
        Dialect::SqlServer => sql.contains('*'),
        _ => crate::safety::star_outside_count(dialect, sql),
    };
    if star {
        found.push("*");
    }
    found
}

/// `text` (lowercase) without the `priv` of each `json_value(priv, '$.<key>')` whose key
/// is one plain name, or the plugin name of one alternative authentication
/// (`auth_or[<n>].plugin`): one value of `mysql.global_priv`, not the whole document
/// (`'$'`) or a wildcard path. The key stays, so a secret key is still found.
#[cfg(test)]
fn without_one_key_reads(text: &str) -> String {
    const HEAD: &str = "json_value(priv,";
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(HEAD) {
        let after = &rest[i + HEAD.len()..];
        let path = after.strip_prefix(' ').unwrap_or(after);
        let one_key = path
            .strip_prefix("'$.")
            .and_then(|p| p.split_once("')"))
            .is_some_and(|(key, _)| {
                let plain = |k: &str| {
                    !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                };
                let alternative_plugin = key
                    .strip_prefix("auth_or[")
                    .and_then(|k| k.strip_suffix("].plugin"))
                    .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
                plain(key) || alternative_plugin
            });
        out.push_str(&rest[..i]);
        out.push_str(if one_key { "json_value(," } else { HEAD });
        rest = after;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
fn contains_word(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    // An edge of `word` that is a word character must not touch another one.
    let bounded = |edge: char, next: Option<char>| !is_word(edge) || !next.is_some_and(is_word);
    let (Some(first), Some(last)) = (word.chars().next(), word.chars().next_back()) else {
        return false;
    };
    text.match_indices(word).any(|(i, _)| {
        bounded(first, text[..i].chars().next_back())
            && bounded(last, text[i + word.len()..].chars().next())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::sqlite::connect_sqlite;
    use crate::safety::{StatementClass, classify};
    use serde_json::json;

    fn account(name: &str, host: Option<&str>) -> AccountRef {
        AccountRef {
            name: name.into(),
            host: host.map(Into::into),
        }
    }

    #[test]
    fn account_types_wire_shape() {
        let list = AccountList {
            accounts: vec![AccountSummary {
                account: account("app", Some("%")),
                kind: AccountKind::User,
                system: false,
                locked: true,
            }],
            limitations: vec![Limitation::OwnAccountOnly],
        };
        assert_eq!(
            serde_json::to_value(&list).unwrap(),
            json!({
                "accounts": [{
                    "account": {"name": "app", "host": "%"},
                    "kind": "user", "system": false, "locked": true
                }],
                "limitations": ["ownAccountOnly"]
            })
        );

        let detail = AccountDetail {
            account: account("readers", None),
            kind: AccountKind::Role,
            attributes: vec![
                AccountAttribute {
                    key: "connectionLimit".into(),
                    value: None,
                },
                AccountAttribute {
                    key: "createDb".into(),
                    value: Some("true".into()),
                },
            ],
            member_of: vec![RoleGrant {
                role: account("staff", None),
                admin: true,
            }],
            members: vec![RoleGrant {
                role: account("app", None),
                admin: false,
            }],
            privileges: vec![
                PrivilegeRow {
                    scope: PrivilegeScope::Column,
                    object: Some("public.orders".into()),
                    column: Some("total".into()),
                    privilege: "UPDATE".into(),
                    grantable: true,
                    via: None,
                },
                PrivilegeRow {
                    scope: PrivilegeScope::Database,
                    object: Some("shop".into()),
                    column: None,
                    privilege: "CONNECT".into(),
                    grantable: false,
                    via: Some(Via::Public),
                },
            ],
            truncated: true,
            database: Some("shop".into()),
            limitations: vec![Limitation::RolesHidden, Limitation::RoutinesHidden],
        };
        assert_eq!(
            serde_json::to_value(&detail).unwrap(),
            json!({
                "account": {"name": "readers", "host": null},
                "kind": "role",
                "attributes": [
                    {"key": "connectionLimit", "value": null},
                    {"key": "createDb", "value": "true"}
                ],
                "memberOf": [{"role": {"name": "staff", "host": null}, "admin": true}],
                "members": [{"role": {"name": "app", "host": null}, "admin": false}],
                "privileges": [
                    {"scope": "column", "object": "public.orders", "column": "total",
                     "privilege": "UPDATE", "grantable": true, "via": null},
                    {"scope": "database", "object": "shop", "column": null,
                     "privilege": "CONNECT", "grantable": false, "via": "public"}
                ],
                "truncated": true,
                "database": "shop",
                "limitations": ["rolesHidden", "routinesHidden"]
            })
        );

        // Every variant, as `src/lib/types.shape.test.ts` pins them.
        use PrivilegeScope::*;
        assert_eq!(
            serde_json::to_value([Global, Database, Schema, Table, Column, Routine, Sequence])
                .unwrap(),
            json!([
                "global", "database", "schema", "table", "column", "routine", "sequence"
            ])
        );
        assert_eq!(
            serde_json::to_value([AccountKind::User, AccountKind::Role]).unwrap(),
            json!(["user", "role"])
        );
        assert_eq!(
            serde_json::to_value([Via::Owner, Via::Public]).unwrap(),
            json!(["owner", "public"])
        );
        assert_eq!(
            serde_json::to_value([
                Limitation::OwnAccountOnly,
                Limitation::RolesHidden,
                Limitation::RoutinesHidden,
                Limitation::GlobalPrivilegesHidden
            ])
            .unwrap(),
            json!([
                "ownAccountOnly",
                "rolesHidden",
                "routinesHidden",
                "globalPrivilegesHidden"
            ])
        );

        // The frontend sends the account back (`user_detail`).
        let back: AccountRef = serde_json::from_str(r#"{"name":"a","host":null}"#).unwrap();
        assert_eq!(back, account("a", None));
        let back: AccountRef = serde_json::from_str(r#"{"name":"a@b","host":"%"}"#).unwrap();
        assert_eq!(back, account("a@b", Some("%")));
    }

    #[tokio::test]
    async fn sqlite_has_no_users() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        std::fs::File::create(&path).unwrap();
        let s = connect_sqlite(&path).await.unwrap();

        let err = list_accounts(s.as_ref()).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, NO_USERS);
        let err = account_detail(s.as_ref(), &account("main", None))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Invalid);
        assert_eq!(err.message, NO_USERS);
        s.close().await.unwrap();
    }

    #[test]
    fn secret_words_are_caught() {
        let pg = |sql| secrets_in(Dialect::Postgres, sql);
        assert_eq!(
            pg("SELECT rolname, rolpassword FROM pg_catalog.pg_authid"),
            ["pg_authid", "rolpassword"]
        );
        assert_eq!(
            pg("select usename, PASSWD from pg_user"),
            ["pg_user", "passwd"]
        );
        assert_eq!(
            pg(r#"SELECT "passwd" FROM pg_shadow"#),
            ["pg_shadow", "passwd"]
        );
        // Whole words only: other catalogs that merely start the same way are fine.
        assert!(pg("SELECT rolname FROM pg_roles, pg_user_mappings").is_empty());
        // Every column of a row, however it is spelt.
        assert_eq!(pg("SELECT * FROM pg_shadow"), ["pg_shadow", "*"]);
        assert_eq!(pg("SELECT pg_authid.* FROM pg_authid"), ["pg_authid", "*"]);
        assert_eq!(pg("SELECT a.* FROM pg_roles a"), ["*"]);
        assert_eq!(
            pg("SELECT r.rolname FROM (SELECT * FROM pg_roles) r"),
            ["*"]
        );
        assert_eq!(pg("SELECT/**/*FROM pg_roles"), ["*"]);
        assert_eq!(pg("SELECT (aclexplode(datacl)).* FROM pg_database"), ["*"]);
        // A count, and a `*` in a string, a dollar-quoted string, a quoted name or a
        // comment, are fine.
        assert!(pg(r#"SELECT count(*), '*', $$*$$, "a*" /* * */ FROM pg_roles -- *"#).is_empty());

        let my = |sql| secrets_in(Dialect::MySql, sql);
        assert_eq!(
            my("SELECT User, authentication_string FROM mysql.user"),
            ["authentication_string"]
        );
        assert_eq!(my("SELECT User, `Password` FROM mysql.user"), ["password"]);
        assert_eq!(my("show\n  GRANTS for current_user"), ["show grants"]);
        assert_eq!(my("SHOW CREATE USER ?"), ["show create user"]);
        assert_eq!(my("SELECT Priv FROM mysql.global_priv"), ["priv"]);
        // Every column of a row, however it is spelt.
        assert_eq!(my("select  * from mysql.user"), ["*"]);
        assert_eq!(my("SELECT u.* FROM mysql.user u"), ["*"]);
        assert_eq!(my("SELECT*FROM mysql.user"), ["*"]);
        assert_eq!(my("SELECT DISTINCT * FROM mysql.user"), ["*"]);
        assert_eq!(my("SELECT ALL * FROM mysql.user"), ["*"]);
        assert_eq!(my("SELECT User FROM (SELECT * FROM mysql.user) t"), ["*"]);
        // An executable comment is code; a backslash cannot hide a `*` (strings are read
        // with and without backslash escapes).
        assert_eq!(my("SELECT User /*!50700 , u.* */ FROM mysql.user u"), ["*"]);
        assert_eq!(my(r"SELECT 'a\' , * FROM mysql.user -- '"), ["*"]);
        assert!(my("SELECT COUNT(*), '*.*', \"*\", `a*` /* * */ FROM mysql.user # *").is_empty());
        assert!(my("SELECT User -- *\nFROM mysql.user").is_empty());
        // `Priv`: one named key, never the whole document or a wildcard path.
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$') FROM mysql.global_priv"),
            ["priv"]
        );
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$.*') FROM mysql.global_priv"),
            ["priv"]
        );
        assert_eq!(
            my("SELECT JSON_EXTRACT(Priv, '$.plugin') FROM mysql.global_priv"),
            ["priv"]
        );
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$.authentication_string') FROM mysql.global_priv"),
            ["authentication_string"]
        );
        // The plugin name of one alternative authentication, and nothing else of it.
        assert!(
            my("SELECT JSON_VALUE(Priv, '$.auth_or[0].plugin') FROM mysql.global_priv").is_empty()
        );
        assert_eq!(
            my(
                "SELECT JSON_VALUE(Priv, '$.auth_or[0].authentication_string') FROM mysql.global_priv"
            ),
            ["authentication_string", "priv"]
        );
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$.auth_or[*].plugin') FROM mysql.global_priv"),
            ["priv"]
        );
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$.auth_or[0]') FROM mysql.global_priv"),
            ["priv"]
        );
        assert_eq!(
            my("SELECT JSON_VALUE(Priv, '$.auth_or[0].plugin.x') FROM mysql.global_priv"),
            ["priv"]
        );
        let ms = |sql| secrets_in(Dialect::SqlServer, sql);
        assert_eq!(
            ms("SELECT name, password_hash FROM sys.sql_logins"),
            ["password_hash", "sql_logins"]
        );
        assert_eq!(ms("SELECT LOGINPROPERTY(name, 'PasswordHash') FROM sys.server_principals"), ["loginproperty"]);
        assert_eq!(ms("SELECT name, password FROM master.dbo.syslogins"), ["password", "syslogins"]);
        assert_eq!(ms("SELECT PWDCOMPARE(N'x', 0x01)"), ["pwdcompare"]);
        assert_eq!(ms("SELECT * FROM sys.database_principals"), ["*"]);
        assert_eq!(ms("SELECT COUNT(*) FROM sys.database_principals"), ["*"]);
        assert!(ms("SELECT dp.name, sp.is_disabled FROM sys.database_principals AS dp \
                    JOIN sys.server_principals AS sp ON sp.sid = dp.sid")
            .is_empty());
        // Columns about the password (not the password), one key of `Priv`, privilege
        // tables and a count are fine.
        assert!(
            my("SELECT User, Host, password_expired, password_lifetime, \
                JSON_VALUE(Priv, '$.max_statement_time'), COUNT(*) \
                FROM mysql.global_priv JOIN mysql.procs_priv")
            .is_empty()
        );
    }

    /// Review focus 1 and 2 of the plan: whatever Tasks 2 and 3 add to `ALL_SQL`, every
    /// statement stays a read and never names where a password or its hash lives.
    #[test]
    fn every_statement_is_a_secret_free_read() {
        let engines = [
            (Dialect::Postgres, postgres::ALL_SQL),
            (Dialect::MySql, mysql::ALL_SQL),
            (Dialect::SqlServer, sqlserver::ALL_SQL),
        ];
        for (dialect, all_sql) in engines {
            for sql in all_sql {
                assert_eq!(classify(dialect, sql), StatementClass::Read, "{sql}");
                let found = secrets_in(dialect, sql);
                assert!(found.is_empty(), "{found:?} in {sql}");
            }
        }
    }
}
