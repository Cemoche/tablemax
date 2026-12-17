//! Accounts, roles and privileges of MySQL 8.4 and MariaDB 11.4 (`driver::accounts`), read
//! with the stack's `root` and with accounts the tests create: `tmx_acc_<random>…`,
//! password `tablemax` (the documented test password), dropped at the end of each test,
//! also when it fails. The servers are shared with the other tests running at the same
//! time: every assertion looks at the test's own accounts only.

mod common;

use std::future::Future;
use std::sync::{Arc, Mutex};

use common::{mysql_urls, params_from_url, unique_schema};
use tablemax_lib::driver::accounts::mysql::{ALL_SQL, NO_ACCOUNT, NUL_IN_NAME};
use tablemax_lib::driver::accounts::{
    AccountDetail, AccountKind, AccountList, AccountRef, Limitation, PrivilegeScope, RoleGrant,
    account_detail, list_accounts,
};
use tablemax_lib::driver::mysql::connect_mysql;
use tablemax_lib::driver::query::{SqlParam, Statement};
use tablemax_lib::driver::{ConnectParams, DriverKind, ResultSet, Session};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::value::CellValue;

/// The documented password of the test accounts.
const PASSWORD: &str = "tablemax";

/// URL order from `scripts/test-dbs.sh env`: MySQL 8 first, MariaDB 11 second.
fn targets() -> Vec<(String, DriverKind)> {
    mysql_urls()
        .into_iter()
        .enumerate()
        .map(|(i, url)| {
            let kind = if i == 0 {
                DriverKind::MySql
            } else {
                DriverKind::MariaDb
            };
            (url, kind)
        })
        .collect()
}

/// Runs `test` on both servers at once and fails once both ended, so one run shows what
/// each server does (the panic of each is in the test's output).
async fn on_all_targets<F, Fut>(test: F)
where
    F: Fn(String, DriverKind) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let runs: Vec<_> = targets()
        .into_iter()
        .map(|(url, kind)| (kind, tokio::spawn(test(url, kind))))
        .collect();
    let mut failed = Vec::new();
    for (kind, run) in runs {
        if run.await.is_err() {
            failed.push(kind);
        }
    }
    assert!(failed.is_empty(), "failed on {failed:?}");
}

/// A string literal under the servers' default `sql_mode` (backslash escapes on).
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

/// `'name'@'host'` for a statement.
fn account_sql(name: &str, host: &str) -> String {
    format!("{}@{}", lit(name), lit(host))
}

fn acc(name: &str, host: Option<&str>) -> AccountRef {
    AccountRef {
        name: name.to_string(),
        host: host.map(str::to_string),
    }
}

/// One server, its `root` session, and what the test created on it.
struct Server {
    params: ConnectParams,
    root: Arc<dyn Session>,
    mariadb: bool,
    /// `tmx_acc_<12 hex digits>`: 20 characters of the 32 a MySQL account name may have.
    base: String,
    /// Statements that undo the test, run in reverse order.
    cleanup: Mutex<Vec<String>>,
}

impl Server {
    async fn open(url: &str, kind: DriverKind) -> Server {
        let params = params_from_url(url, kind);
        let root = connect_mysql(&params).await.unwrap();
        let mariadb = root.server_version().contains("MariaDB");
        assert_eq!(mariadb, kind == DriverKind::MariaDb);
        Server {
            params,
            root,
            mariadb,
            base: format!("tmx_acc_{}", &unique_schema()[2..14]),
            cleanup: Mutex::new(Vec::new()),
        }
    }

    fn name(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.base)
    }

    fn undo(&self, sql: String) {
        self.cleanup.lock().unwrap().push(sql);
    }

    /// Runs a statement as `root`.
    async fn sql(&self, sql: &str) -> Option<ResultSet> {
        match self.root.execute(sql).await {
            Ok(out) => out.result,
            Err(e) => panic!("{sql}: {}", e.message),
        }
    }

    /// The first column of a query run as `root`, as text.
    async fn column(&self, sql: &str) -> Vec<String> {
        let rs = self.sql(sql).await.expect("rows");
        rs.rows
            .iter()
            .map(|row| match &row[0] {
                CellValue::Text(s) => s.clone(),
                other => panic!("{sql}: {other:?}"),
            })
            .collect()
    }

    async fn user(&self, name: &str, host: &str) {
        let account = account_sql(name, host);
        self.undo(format!("DROP USER IF EXISTS {account}"));
        self.sql(&format!(
            "CREATE USER {account} IDENTIFIED BY {}",
            lit(PASSWORD)
        ))
        .await;
    }

    /// A role, as the list names it: `name@%` on MySQL, no host on MariaDB.
    async fn role(&self, name: &str) -> AccountRef {
        self.undo(format!("DROP ROLE IF EXISTS {}", lit(name)));
        self.sql(&format!("CREATE ROLE {}", lit(name))).await;
        acc(name, (!self.mariadb).then_some("%"))
    }

    async fn database(&self) -> String {
        let db = unique_schema();
        self.undo(format!("DROP DATABASE IF EXISTS `{db}`"));
        self.sql(&format!("CREATE DATABASE `{db}`")).await;
        db
    }

    /// A session of the test account `name@%`.
    async fn login(&self, name: &str) -> Arc<dyn Session> {
        let mut params = self.params.clone();
        params.user = name.to_string();
        params.password = Some(PASSWORD.to_string());
        params.database = None;
        match connect_mysql(&params).await {
            Ok(s) => s,
            Err(e) => panic!("login of {name:?}: {}", e.message),
        }
    }

    async fn list(&self) -> AccountList {
        list_accounts(self.root.as_ref()).await.unwrap()
    }

    async fn detail(&self, account: &AccountRef) -> AccountDetail {
        match account_detail(self.root.as_ref(), account).await {
            Ok(detail) => detail,
            Err(e) => panic!("detail of {account:?}: {:?} {}", e.kind, e.message),
        }
    }

    /// Drops what the test created and closes the session.
    async fn finish(self) {
        let cleanup: Vec<String> = std::mem::take(&mut *self.cleanup.lock().unwrap());
        for sql in cleanup.iter().rev() {
            self.sql(sql).await;
        }
        self.root.close().await.unwrap();
    }
}

/// After a failed assertion: the same cleanup, on a new connection.
impl Drop for Server {
    fn drop(&mut self) {
        let cleanup: Vec<String> = std::mem::take(&mut *self.cleanup.lock().unwrap());
        if cleanup.is_empty() {
            return;
        }
        let params = self.params.clone();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_mysql(&params).await {
                    for sql in cleanup.iter().rev() {
                        let _ = s.execute(sql).await;
                    }
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

type Summary<'a> = (&'a str, Option<&'a str>, AccountKind, bool, bool);

/// `(name, host, kind, system, locked)` of the accounts whose name starts with `prefix`.
fn named<'a>(list: &'a AccountList, prefix: &str) -> Vec<Summary<'a>> {
    list.accounts
        .iter()
        .filter(|a| a.account.name.starts_with(prefix))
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

fn attribute<'a>(detail: &'a AccountDetail, key: &str) -> Option<&'a str> {
    let found: Vec<_> = detail.attributes.iter().filter(|a| a.key == key).collect();
    assert_eq!(found.len(), 1, "{key} in {:?}", detail.attributes);
    found[0].value.as_deref()
}

fn keys(detail: &AccountDetail) -> Vec<&str> {
    detail.attributes.iter().map(|a| a.key.as_str()).collect()
}

type Privilege<'a> = (
    PrivilegeScope,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    bool,
);

/// `(scope, object, column, privilege, grantable)`; MySQL and MariaDB have no `via`.
fn privileges(detail: &AccountDetail) -> Vec<Privilege<'_>> {
    detail
        .privileges
        .iter()
        .map(|p| {
            assert_eq!(p.via, None, "{p:?}");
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

const COMMON_KEYS: [&str; 10] = [
    "authPlugin",
    "locked",
    "passwordExpired",
    "passwordLastChanged",
    "passwordLifetime",
    "maxQueriesPerHour",
    "maxUpdatesPerHour",
    "maxConnectionsPerHour",
    "maxUserConnections",
    "ssl",
];

/// The attribute keys of a server, in order: `defaultRole` on both (another table on
/// MySQL), `maxStatementTime` on MariaDB only.
/// What the account itself is told it cannot see on the grant tables it may not read: on
/// MySQL also who is a member of it (`information_schema` lists only the roles it holds).
fn own_account_limitations(mariadb: bool) -> Vec<Limitation> {
    let mut limitations = vec![Limitation::OwnAccountOnly];
    if !mariadb {
        limitations.push(Limitation::RolesHidden);
    }
    limitations.push(Limitation::RoutinesHidden);
    limitations
}

fn all_keys(mariadb: bool) -> Vec<&'static str> {
    let mut keys = COMMON_KEYS.to_vec();
    keys.push("defaultRole");
    if mariadb {
        keys.push("maxStatementTime");
    }
    keys
}

#[tokio::test]
async fn lists_accounts_with_hosts() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        server.user(&name, "%").await;
        server.user(&name, "localhost").await;

        let list = server.list().await;
        use AccountKind::User;
        assert_eq!(
            named(&list, &server.base),
            [
                (name.as_str(), Some("%"), User, false, false),
                (name.as_str(), Some("localhost"), User, false, false),
            ]
        );
        assert!(list.limitations.is_empty(), "{:?}", list.limitations);
        // Sorted by name (without regard to case first), then host; the stack's own
        // account is there, as a user.
        let order: Vec<_> = list
            .accounts
            .iter()
            .map(|a| {
                (
                    a.account.name.to_lowercase(),
                    &a.account.name,
                    &a.account.host,
                )
            })
            .collect();
        let mut sorted = order.clone();
        sorted.sort();
        assert_eq!(order, sorted);
        assert_eq!(
            named(&list, "root").into_iter().find(|a| a.1 == Some("%")),
            Some(("root", Some("%"), User, false, false))
        );

        // Each of the two is its own account.
        for host in ["%", "localhost"] {
            let detail = server.detail(&acc(&name, Some(host))).await;
            assert_eq!(detail.account, acc(&name, Some(host)));
            assert_eq!(detail.kind, User);
            assert_eq!(detail.database, None);
        }
        server.finish().await;
    })
    .await;
}

#[tokio::test]
async fn detail_attributes() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let (strict, plain) = (server.name("_s"), server.name("_p"));
        server.user(&strict, "%").await;
        server.user(&plain, "%").await;
        let account = account_sql(&strict, "%");
        server
            .sql(&format!(
                "ALTER USER {account} REQUIRE SSL WITH MAX_QUERIES_PER_HOUR 10"
            ))
            .await;
        server
            .sql(&format!("ALTER USER {account} ACCOUNT LOCK"))
            .await;
        server
            .sql(&format!("ALTER USER {account} PASSWORD EXPIRE"))
            .await;
        let account = account_sql(&plain, "%");
        server
            .sql(&format!(
                "ALTER USER {account} PASSWORD EXPIRE INTERVAL 30 DAY"
            ))
            .await;
        if server.mariadb {
            server
                .sql(&format!("ALTER USER {account} WITH MAX_STATEMENT_TIME 2.5"))
                .await;
        }

        let detail = server.detail(&acc(&strict, Some("%"))).await;
        assert_eq!(keys(&detail), all_keys(server.mariadb), "{detail:?}");
        assert_eq!(attribute(&detail, "locked"), Some("true"), "{detail:?}");
        assert_eq!(attribute(&detail, "passwordExpired"), Some("true"));
        assert_eq!(attribute(&detail, "maxQueriesPerHour"), Some("10"));
        assert_eq!(attribute(&detail, "maxUpdatesPerHour"), None);
        assert_eq!(attribute(&detail, "maxConnectionsPerHour"), None);
        assert_eq!(attribute(&detail, "maxUserConnections"), None);
        assert_eq!(attribute(&detail, "ssl"), Some("ANY"));
        assert_eq!(attribute(&detail, "defaultRole"), None);
        assert!(
            attribute(&detail, "authPlugin").is_some_and(|plugin| !plugin.is_empty()),
            "{detail:?}"
        );

        let detail = server.detail(&acc(&plain, Some("%"))).await;
        assert_eq!(attribute(&detail, "locked"), Some("false"), "{detail:?}");
        assert_eq!(attribute(&detail, "passwordExpired"), Some("false"));
        assert_eq!(attribute(&detail, "passwordLifetime"), Some("30"));
        assert_eq!(attribute(&detail, "maxQueriesPerHour"), None);
        assert_eq!(attribute(&detail, "ssl"), None);
        // A date and a time, as the server writes them (`2026-12-08 17:00:00`).
        let changed = attribute(&detail, "passwordLastChanged").expect("a date");
        assert!(
            changed.len() >= 19 && changed.starts_with("20") && changed.contains(' '),
            "{changed}"
        );
        if server.mariadb {
            let seconds: f64 = attribute(&detail, "maxStatementTime")
                .expect("a limit")
                .parse()
                .unwrap();
            assert_eq!(seconds, 2.5);
        }

        // The list has the lock. MySQL has no role flag: an account that is both locked
        // and expired is as `CREATE ROLE` makes one, and is listed as a role (it cannot
        // log in either); MariaDB knows it is a user.
        let locked_and_expired = if server.mariadb {
            AccountKind::User
        } else {
            AccountKind::Role
        };
        let list = server.list().await;
        assert_eq!(
            named(&list, &server.base),
            [
                (plain.as_str(), Some("%"), AccountKind::User, false, false),
                (strict.as_str(), Some("%"), locked_and_expired, false, true),
            ]
        );
        let detail = server.detail(&acc(&strict, Some("%"))).await;
        assert_eq!(detail.kind, locked_and_expired);
        assert_eq!(detail.account, acc(&strict, Some("%")));
        server.finish().await;
    })
    .await;
}

#[tokio::test]
async fn privileges_by_scope() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        let db = server.database().await;
        server.user(&name, "%").await;
        let account = account_sql(&name, "%");
        server
            .sql(&format!(
                "CREATE TABLE `{db}`.t (id INT PRIMARY KEY, c INT)"
            ))
            .await;
        // A procedure and a function of one name: two routines.
        server
            .sql(&format!("CREATE PROCEDURE `{db}`.p() SELECT 1"))
            .await;
        server
            .sql(&format!(
                "CREATE FUNCTION `{db}`.p() RETURNS INT DETERMINISTIC RETURN 1"
            ))
            .await;
        for grant in [
            format!("GRANT PROCESS ON *.* TO {account}"),
            format!("GRANT SELECT ON `{db}`.* TO {account} WITH GRANT OPTION"),
            format!("GRANT INSERT ON `{db}`.t TO {account}"),
            format!("GRANT UPDATE (c) ON `{db}`.t TO {account}"),
            format!("GRANT EXECUTE ON PROCEDURE `{db}`.p TO {account}"),
            format!("GRANT EXECUTE ON FUNCTION `{db}`.p TO {account}"),
        ] {
            server.sql(&grant).await;
        }

        let detail = server.detail(&acc(&name, Some("%"))).await;
        let table = format!("{db}.t");
        let (function, procedure) = (format!("{db}.p (function)"), format!("{db}.p (procedure)"));
        use PrivilegeScope::*;
        assert_eq!(
            privileges(&detail),
            [
                (Global, None, None, "PROCESS", false),
                (Database, Some(db.as_str()), None, "SELECT", true),
                (Table, Some(table.as_str()), None, "INSERT", false),
                (Column, Some(table.as_str()), Some("c"), "UPDATE", false),
                (Routine, Some(function.as_str()), None, "EXECUTE", false),
                (Routine, Some(procedure.as_str()), None, "EXECUTE", false),
            ]
        );
        assert!(!detail.truncated);
        assert!(detail.limitations.is_empty(), "{:?}", detail.limitations);
        assert!(detail.member_of.is_empty() && detail.members.is_empty());

        // An account with nothing: no row at all (`USAGE` is not a privilege).
        let bare = server.name("_bare");
        server.user(&bare, "%").await;
        let detail = server.detail(&acc(&bare, Some("%"))).await;
        assert!(detail.privileges.is_empty(), "{:?}", detail.privileges);
        server.finish().await;
    })
    .await;
}

#[tokio::test]
async fn roles_on_mysql_and_mariadb() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        let db = server.database().await;
        server.user(&name, "%").await;
        let user = acc(&name, Some("%"));
        let role = server.role(&server.name("_r")).await;
        let nested = server.role(&server.name("_n")).await;
        let account = account_sql(&name, "%");
        let (r, n) = (lit(&role.name), lit(&nested.name));
        for sql in [
            format!("GRANT {r} TO {account} WITH ADMIN OPTION"),
            format!("GRANT {r} TO {n}"),
            format!("GRANT SELECT ON `{db}`.* TO {r}"),
            format!("GRANT PROCESS ON *.* TO {r}"),
            if server.mariadb {
                format!("SET DEFAULT ROLE {r} FOR {account}")
            } else {
                format!("SET DEFAULT ROLE {r} TO {account}")
            },
        ] {
            server.sql(&sql).await;
        }

        // The list tells roles from users; a MariaDB role has no host.
        let list = server.list().await;
        let kinds: Vec<_> = named(&list, &server.base)
            .into_iter()
            .map(|(name, host, kind, ..)| (acc(name, host), kind))
            .collect();
        assert!(
            kinds.contains(&(user.clone(), AccountKind::User)),
            "{kinds:?}"
        );
        assert!(
            kinds.contains(&(role.clone(), AccountKind::Role)),
            "{kinds:?}"
        );
        // A role nobody received: MariaDB flags it; on MySQL it is known by the state
        // `CREATE ROLE` leaves it in (locked, password expired).
        assert!(
            kinds.contains(&(nested.clone(), AccountKind::Role)),
            "{kinds:?}"
        );
        assert_eq!(kinds.len(), 3, "{kinds:?}");

        let detail = server.detail(&user).await;
        assert_eq!(detail.kind, AccountKind::User);
        assert_eq!(
            detail.member_of,
            [RoleGrant {
                role: role.clone(),
                admin: true
            }]
        );
        assert!(detail.members.is_empty(), "{:?}", detail.members);
        let default_role = if server.mariadb {
            role.name.clone()
        } else {
            format!("{}@%", role.name)
        };
        assert_eq!(
            attribute(&detail, "defaultRole"),
            Some(default_role.as_str()),
            "{detail:?}"
        );

        let detail = server.detail(&role).await;
        assert_eq!(detail.account, role);
        assert_eq!(detail.kind, AccountKind::Role);
        assert!(detail.member_of.is_empty(), "{:?}", detail.member_of);
        // MariaDB also makes the role's creator a member, with the admin option.
        let mine: Vec<_> = detail
            .members
            .iter()
            .filter(|m| m.role.name.starts_with(&server.base))
            .cloned()
            .collect();
        assert_eq!(
            mine,
            [
                RoleGrant {
                    role: user.clone(),
                    admin: true
                },
                RoleGrant {
                    role: nested.clone(),
                    admin: false
                },
            ],
            "{:?}",
            detail.members
        );
        // What the role itself holds.
        let held = privileges(&detail);
        assert!(
            held.contains(&(
                PrivilegeScope::Database,
                Some(db.as_str()),
                None,
                "SELECT",
                false
            )),
            "{held:?}"
        );
        // MariaDB's `information_schema.USER_PRIVILEGES` lists accounts only: the global
        // privileges of a role are not there, and the detail says so instead of showing a
        // role that looks harmless.
        assert_eq!(
            held.contains(&(PrivilegeScope::Global, None, None, "PROCESS", false)),
            !server.mariadb,
            "{held:?}"
        );
        let expected: &[Limitation] = if server.mariadb {
            &[Limitation::GlobalPrivilegesHidden]
        } else {
            &[]
        };
        assert_eq!(detail.limitations, expected);
        // An account's global privileges are read on both: no such note for the user.
        assert!(server.detail(&user).await.limitations.is_empty());

        let detail = server.detail(&nested).await;
        assert_eq!(
            detail.member_of,
            [RoleGrant {
                role: role.clone(),
                admin: false
            }]
        );
        server.finish().await;
    })
    .await;
}

/// An ordinary account (no right on `mysql.*`) gets itself, what `information_schema`
/// shows it and a note for each part it cannot read; never an error for the whole call.
#[tokio::test]
async fn restricted_account_sees_itself_only() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        let db = server.database().await;
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));
        let role = server.role(&server.name("_r")).await;
        let account = account_sql(&name, "%");
        server
            .sql(&format!("GRANT SELECT ON `{db}`.* TO {account}"))
            .await;
        server
            .sql(&format!("GRANT {} TO {account}", lit(&role.name)))
            .await;

        let s = server.login(&name).await;
        let list = list_accounts(s.as_ref()).await.unwrap();
        assert_eq!(
            named(&list, ""),
            [(name.as_str(), Some("%"), AccountKind::User, false, false)]
        );
        assert_eq!(list.limitations, [Limitation::OwnAccountOnly]);

        let detail = account_detail(s.as_ref(), &me).await.unwrap();
        assert_eq!(detail.account, me);
        assert_eq!(detail.kind, AccountKind::User);
        assert!(detail.attributes.is_empty(), "{:?}", detail.attributes);
        assert_eq!(
            privileges(&detail),
            [(
                PrivilegeScope::Database,
                Some(db.as_str()),
                None,
                "SELECT",
                false
            )]
        );
        // The roles of the own account come from `information_schema`.
        assert_eq!(
            detail.member_of,
            [RoleGrant {
                role: role.clone(),
                admin: false
            }]
        );
        assert!(detail.members.is_empty());
        assert_eq!(
            detail.limitations,
            own_account_limitations(server.mariadb)
        );
        assert!(!detail.truncated);

        // Nobody else is shown, existing or not.
        for other in [
            acc("root", Some("%")),
            role.clone(),
            acc(&server.name("_nobody"), Some("%")),
            acc(&name, Some("localhost")),
        ] {
            let err = account_detail(s.as_ref(), &other).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{other:?}: {}", err.message);
            assert_eq!(err.message, NO_ACCOUNT);
        }
        // The session is still usable.
        s.execute("SELECT 1").await.unwrap();
        s.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

/// `SELECT` on the account table alone (`mysql.user`, `mysql.global_priv`): the accounts
/// are listed, and each part that stays unreadable is a note.
#[tokio::test]
async fn account_table_grant_alone() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));
        let role = server.role(&server.name("_r")).await;
        let account = account_sql(&name, "%");
        let table = if server.mariadb {
            "mysql.global_priv"
        } else {
            "mysql.user"
        };
        server
            .sql(&format!("GRANT SELECT ON {table} TO {account}"))
            .await;
        server
            .sql(&format!("GRANT {} TO {account}", lit(&role.name)))
            .await;

        let s = server.login(&name).await;
        let list = list_accounts(s.as_ref()).await.unwrap();
        assert!(
            named(&list, "root").contains(&("root", Some("%"), AccountKind::User, false, false)),
            "{:?}",
            named(&list, "root")
        );
        assert_eq!(named(&list, &server.base).len(), 2);
        // MySQL knows a role by its grants (`mysql.role_edges`, not readable here);
        // MariaDB by a flag of the account itself.
        let expected: &[Limitation] = if server.mariadb {
            &[]
        } else {
            &[Limitation::RolesHidden]
        };
        assert_eq!(list.limitations, expected);

        // Another account: its attributes, but neither its privileges (kept by
        // `information_schema` for accounts that may read the `mysql` database) nor its
        // roles and routines.
        let detail = account_detail(s.as_ref(), &acc("root", Some("%")))
            .await
            .unwrap();
        assert!(!detail.attributes.is_empty());
        assert!(detail.privileges.is_empty(), "{:?}", detail.privileges);
        assert_eq!(
            detail.limitations,
            [
                Limitation::OwnAccountOnly,
                Limitation::RolesHidden,
                Limitation::RoutinesHidden
            ]
        );

        // The own account: attributes, and its roles from `information_schema`.
        let detail = account_detail(s.as_ref(), &me).await.unwrap();
        assert_eq!(attribute(&detail, "locked"), Some("false"), "{detail:?}");
        assert_eq!(
            detail.member_of,
            [RoleGrant {
                role: role.clone(),
                admin: false
            }]
        );
        let expected: &[Limitation] = if server.mariadb {
            &[Limitation::RoutinesHidden]
        } else {
            &[Limitation::RolesHidden, Limitation::RoutinesHidden]
        };
        assert_eq!(detail.limitations, expected);
        s.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

/// Both parts of an account are data: a name with an apostrophe, a newline, a backslash
/// and a `%`, on two hosts, is listed, detailed and gets its own privileges.
#[tokio::test]
async fn odd_names_and_hosts() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("_o'd\n\\%x");
        assert!(name.chars().count() <= 32);
        let db = server.database().await;
        server.user(&name, "%").await;
        server.user(&name, "localhost").await;
        server
            .sql(&format!(
                "GRANT SELECT ON `{db}`.* TO {}",
                account_sql(&name, "%")
            ))
            .await;
        server
            .sql(&format!(
                "GRANT INSERT ON `{db}`.* TO {}",
                account_sql(&name, "localhost")
            ))
            .await;
        // How the server itself writes these grantees (shown when an assertion fails).
        let grantees = server
            .column(&format!(
                "SELECT GRANTEE FROM information_schema.SCHEMA_PRIVILEGES \
                 WHERE TABLE_SCHEMA = '{db}' ORDER BY GRANTEE"
            ))
            .await;

        let list = server.list().await;
        use AccountKind::User;
        assert_eq!(
            named(&list, &server.base),
            [
                (name.as_str(), Some("%"), User, false, false),
                (name.as_str(), Some("localhost"), User, false, false),
            ]
        );
        for (host, privilege) in [("%", "SELECT"), ("localhost", "INSERT")] {
            let detail = server.detail(&acc(&name, Some(host))).await;
            assert_eq!(detail.account, acc(&name, Some(host)));
            assert_eq!(
                privileges(&detail),
                [(
                    PrivilegeScope::Database,
                    Some(db.as_str()),
                    None,
                    privilege,
                    false
                )],
                "grantees: {grantees:?}"
            );
        }

        // The same account reading itself: `CURRENT_USER()` gives the name back whole.
        let s = server.login(&name).await;
        let list = list_accounts(s.as_ref()).await.unwrap();
        assert_eq!(
            named(&list, ""),
            [(name.as_str(), Some("%"), User, false, false)]
        );
        let detail = account_detail(s.as_ref(), &acc(&name, Some("%")))
            .await
            .unwrap();
        assert_eq!(
            privileges(&detail),
            [(
                PrivilegeScope::Database,
                Some(db.as_str()),
                None,
                "SELECT",
                false
            )],
            "grantees: {grantees:?}"
        );
        s.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

/// Account names are case-sensitive, the grantee column of `information_schema` is not:
/// two accounts that differ by case keep their own privileges.
#[tokio::test]
async fn names_differing_by_case_are_two_accounts() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let (upper, lower) = (server.name("_A"), server.name("_a"));
        let db = server.database().await;
        server.user(&upper, "%").await;
        server.user(&lower, "%").await;
        server
            .sql(&format!(
                "GRANT SELECT ON `{db}`.* TO {}",
                account_sql(&upper, "%")
            ))
            .await;
        server
            .sql(&format!(
                "GRANT INSERT ON `{db}`.* TO {}",
                account_sql(&lower, "%")
            ))
            .await;
        for (name, privilege) in [(&upper, "SELECT"), (&lower, "INSERT")] {
            let detail = server.detail(&acc(name, Some("%"))).await;
            assert_eq!(detail.account, acc(name, Some("%")));
            assert_eq!(
                privileges(&detail),
                [(
                    PrivilegeScope::Database,
                    Some(db.as_str()),
                    None,
                    privilege,
                    false
                )]
            );
        }
        assert_eq!(named(&server.list().await, &server.base).len(), 2);
        server.finish().await;
    })
    .await;
}

#[tokio::test]
async fn system_accounts_are_flagged() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let builtin = if server.mariadb {
            "mariadb.sys"
        } else {
            "mysql.sys"
        };
        let list = server.list().await;
        let found = named(&list, builtin);
        assert_eq!(found.len(), 1, "{found:?}");
        let (name, host, kind, system, _) = found[0];
        assert_eq!(
            (name, host, kind, system),
            (builtin, Some("localhost"), AccountKind::User, true)
        );
        // Nothing else of the stack is one.
        assert!(named(&list, "root").iter().all(|a| !a.3));
        let detail = server.detail(&acc(builtin, Some("localhost"))).await;
        assert_eq!(detail.account, acc(builtin, Some("localhost")));
        server.finish().await;
    })
    .await;
}

#[tokio::test]
async fn unknown_account_is_not_found() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        server.user(&name, "%").await;
        let mib = "x".repeat(1 << 20);
        for missing in [
            acc(&server.name("_nobody"), Some("%")),
            acc(&name, Some("localhost")),
            // No host: a MariaDB role of that name, and there is none.
            acc(&name, None),
            acc(&mib, Some("%")),
            acc(&name, Some(&mib)),
        ] {
            let err = account_detail(server.root.as_ref(), &missing)
                .await
                .unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{}", err.message);
            assert_eq!(err.message, NO_ACCOUNT);
        }
        let err = account_detail(server.root.as_ref(), &acc("a\0b", Some("%")))
            .await
            .unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Invalid, NUL_IN_NAME)
        );
        server.finish().await;
    })
    .await;
}

/// Every string of a JSON value, keys included.
fn strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|v| strings(v, out)),
        serde_json::Value::Object(map) => {
            for (key, v) in map {
                out.push(key.clone());
                strings(v, out);
            }
        }
        _ => {}
    }
}

/// Fails when `secret` is in what the interface would receive (`value` as JSON, string by
/// string so that an escaped character cannot hide it) or in its `Debug` text.
fn assert_absent(secret: &str, what: &str, value: &serde_json::Value, debug: &str) {
    assert!(secret.len() >= 20, "{what}: too short to mean anything");
    let mut all = Vec::new();
    strings(value, &mut all);
    assert!(!all.is_empty());
    for s in &all {
        assert!(!s.contains(secret), "{what} in the output");
    }
    assert!(!value.to_string().contains(secret), "{what} in the JSON");
    assert!(!debug.contains(secret), "{what} in the Debug text");
}

/// Review focus 1: the hash of the test account's password, read back as `root`, is
/// nowhere in the list or the detail, whoever reads them.
#[tokio::test]
async fn no_password_hash_in_output() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));

        // The stored hash, in hexadecimal (MySQL's has bytes that are not text).
        let source = if server.mariadb {
            format!(
                "SELECT HEX(JSON_VALUE(Priv, '$.authentication_string')) \
                 FROM mysql.global_priv WHERE User = {} AND Host = '%'",
                lit(&name)
            )
        } else {
            format!(
                "SELECT HEX(authentication_string) FROM mysql.user \
                 WHERE User = {} AND Host = '%'",
                lit(&name)
            )
        };
        let hex = server.column(&source).await.remove(0);
        let bytes: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert!(bytes.len() >= 41, "no hash was stored: {hex}");
        let hash = String::from_utf8_lossy(&bytes).into_owned();
        // Its last 30 characters are plain text on both servers (the digest).
        let tail = String::from_utf8(bytes[bytes.len() - 30..].to_vec()).expect("a text digest");
        assert!(!tail.chars().any(char::is_control), "{tail:?}");

        let own = server.login(&name).await;
        let readers: [(&str, &dyn Session); 2] =
            [("root", server.root.as_ref()), ("itself", own.as_ref())];
        for (reader, s) in readers {
            let list = list_accounts(s).await.unwrap();
            let detail = account_detail(s, &me).await.unwrap();
            assert_eq!(detail.account, me, "{reader}");
            let outputs = [
                (serde_json::to_value(&list).unwrap(), format!("{list:?}")),
                (
                    serde_json::to_value(&detail).unwrap(),
                    format!("{detail:?}"),
                ),
            ];
            for (json, debug) in &outputs {
                assert_absent(&hash, "the hash", json, debug);
                assert_absent(&tail, "the digest", json, debug);
                assert_absent(&hex, "the hash in hexadecimal", json, debug);
                // The markers of the two formats.
                for marker in ["$A$005$", "authentication_string", "IDENTIFIED"] {
                    assert!(!json.to_string().contains(marker), "{marker}");
                }
            }
        }
        // The error path names no account and holds no server text.
        let err = account_detail(own.as_ref(), &acc("root", Some("%")))
            .await
            .unwrap_err();
        assert_eq!(err.message, NO_ACCOUNT);
        own.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

/// A role whose name differs from an account's only by case or by an accent is another
/// grantee: its own roles are not the account's. (`APPLICABLE_ROLES.GRANTEE`, the source
/// for an account that may not read the grant tables, is case- and accent-insensitive.)
#[tokio::test]
async fn roles_named_like_the_account_keep_their_own_grants() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("_app");
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));
        let by_case = server.role(&server.name("_App")).await;
        let by_accent = server.role(&server.name("_äpp")).await;
        let of_case = server.role(&server.name("_adm")).await;
        let of_accent = server.role(&server.name("_bos")).await;
        let account = account_sql(&name, "%");
        for sql in [
            format!("GRANT {} TO {account}", lit(&by_case.name)),
            format!(
                "GRANT {} TO {account} WITH ADMIN OPTION",
                lit(&by_accent.name)
            ),
            format!("GRANT {} TO {}", lit(&of_case.name), lit(&by_case.name)),
            format!("GRANT {} TO {}", lit(&of_accent.name), lit(&by_accent.name)),
        ] {
            server.sql(&sql).await;
        }
        let direct = [
            RoleGrant {
                role: by_case.clone(),
                admin: false,
            },
            RoleGrant {
                role: by_accent.clone(),
                admin: true,
            },
        ];

        // From the grant tables (`root`), and from `information_schema` (the account).
        let detail = server.detail(&me).await;
        assert_eq!(detail.member_of, direct, "read by root");
        let s = server.login(&name).await;
        let detail = account_detail(s.as_ref(), &me).await.unwrap();
        assert_eq!(detail.member_of, direct, "read by the account itself");
        assert_eq!(
            detail.limitations,
            own_account_limitations(server.mariadb)
        );
        s.close().await.unwrap();

        // Each look-alike role has its own grant, and the account as its member.
        for (role, own) in [(&by_case, &of_case), (&by_accent, &of_accent)] {
            let detail = server.detail(role).await;
            assert_eq!(detail.account, *role);
            assert_eq!(
                detail.member_of,
                [RoleGrant {
                    role: own.clone(),
                    admin: false
                }]
            );
            let members: Vec<_> = detail
                .members
                .iter()
                .filter(|m| m.role.name.starts_with(&server.base))
                .map(|m| m.role.clone())
                .collect();
            assert_eq!(members, std::slice::from_ref(&me));
        }
        server.finish().await;
    })
    .await;
}

/// A refusal is known by the server's error number, not by its English text: with French
/// messages (`lc_messages`) a table that is visible but not readable is still a note.
#[tokio::test]
async fn refusals_are_notes_in_any_language() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = server.name("");
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));
        // One column of the account table: the table is visible, most of it is closed.
        let table = if server.mariadb {
            "global_priv"
        } else {
            "user"
        };
        server
            .sql(&format!(
                "GRANT SELECT (User) ON mysql.{table} TO {}",
                account_sql(&name, "%")
            ))
            .await;

        let s = server.login(&name).await;
        s.execute("SET SESSION lc_messages = 'fr_FR'")
            .await
            .unwrap();
        let refusal = s
            .execute(&format!("SELECT Host FROM mysql.{table} LIMIT 1"))
            .await
            .unwrap_err();
        assert!(
            matches!(refusal.code, Some(1142 | 1143)),
            "{:?} {}",
            refusal.code,
            refusal.message
        );
        // The message is the server's, in its language. MariaDB's image has the French
        // messages; a server without them answers in English, and the rest still holds.
        let translated = !refusal.message.to_lowercase().contains("denied");
        if server.mariadb {
            assert!(translated, "{}", refusal.message);
        } else if !translated {
            eprintln!(
                "this MySQL server has no French messages: {}",
                refusal.message
            );
        }

        let list = list_accounts(s.as_ref()).await.unwrap();
        assert_eq!(
            named(&list, ""),
            [(name.as_str(), Some("%"), AccountKind::User, false, false)]
        );
        assert_eq!(list.limitations, [Limitation::OwnAccountOnly]);
        let detail = account_detail(s.as_ref(), &me).await.unwrap();
        assert!(detail.attributes.is_empty(), "{:?}", detail.attributes);
        let object = format!("mysql.{table}");
        assert_eq!(
            privileges(&detail),
            [(
                PrivilegeScope::Column,
                Some(object.as_str()),
                Some("User"),
                "SELECT",
                false
            )]
        );
        assert_eq!(
            detail.limitations,
            own_account_limitations(server.mariadb)
        );
        s.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

const VIEW_KEYS: [&str; 9] = [
    "authPlugin",
    "passwordExpired",
    "maxQueriesPerHour",
    "maxUpdatesPerHour",
    "maxConnectionsPerHour",
    "maxUserConnections",
    "ssl",
    "defaultRole",
    "maxStatementTime",
];

/// MariaDB: `SELECT` on the `mysql.user` view only. The view lists every account (without
/// its lock state and password dates), so the list is whole.
#[tokio::test]
async fn mariadb_view_grant_alone() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        if !server.mariadb {
            return server.finish().await;
        }
        let name = server.name("");
        server.user(&name, "%").await;
        let me = acc(&name, Some("%"));
        let role = server.role(&server.name("_r")).await;
        let account = account_sql(&name, "%");
        server
            .sql(&format!("GRANT SELECT ON mysql.user TO {account}"))
            .await;
        server
            .sql(&format!("GRANT {} TO {account}", lit(&role.name)))
            .await;
        let other = server.name("_t");
        server.user(&other, "%").await;
        server
            .sql(&format!(
                "ALTER USER {} REQUIRE SSL WITH MAX_QUERIES_PER_HOUR 7",
                account_sql(&other, "%")
            ))
            .await;

        let s = server.login(&name).await;
        let list = list_accounts(s.as_ref()).await.unwrap();
        assert!(
            named(&list, "root").contains(&("root", Some("%"), AccountKind::User, false, false)),
            "{:?}",
            named(&list, "root")
        );
        let mine: Vec<_> = named(&list, &server.base)
            .into_iter()
            .map(|(name, host, kind, ..)| (acc(name, host), kind))
            .collect();
        assert_eq!(
            mine,
            [
                (me.clone(), AccountKind::User),
                (role.clone(), AccountKind::Role),
                (acc(&other, Some("%")), AccountKind::User),
            ]
        );
        assert!(list.limitations.is_empty(), "{:?}", list.limitations);

        let detail = account_detail(s.as_ref(), &acc("root", Some("%")))
            .await
            .unwrap();
        assert_eq!(keys(&detail), VIEW_KEYS, "{detail:?}");
        assert!(detail.privileges.is_empty(), "{:?}", detail.privileges);
        assert_eq!(
            detail.limitations,
            [
                Limitation::OwnAccountOnly,
                Limitation::RolesHidden,
                Limitation::RoutinesHidden
            ]
        );

        let detail = account_detail(s.as_ref(), &acc(&other, Some("%")))
            .await
            .unwrap();
        assert_eq!(keys(&detail), VIEW_KEYS, "{detail:?}");
        assert_eq!(attribute(&detail, "ssl"), Some("ANY"));
        assert_eq!(attribute(&detail, "maxQueriesPerHour"), Some("7"));
        assert_eq!(attribute(&detail, "passwordExpired"), Some("false"));

        let detail = account_detail(s.as_ref(), &me).await.unwrap();
        assert_eq!(keys(&detail), VIEW_KEYS, "{detail:?}");
        assert_eq!(attribute(&detail, "ssl"), None);
        assert_eq!(
            detail.member_of,
            [RoleGrant {
                role: role.clone(),
                admin: false
            }]
        );
        assert_eq!(detail.limitations, [Limitation::RoutinesHidden]);
        s.close().await.unwrap();
        server.finish().await;
    })
    .await;
}

/// MariaDB: `IDENTIFIED VIA a OR b`. The plugin names of the chain, in its order, and none
/// of their strings.
#[tokio::test]
async fn mariadb_authentication_chain() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        if !server.mariadb {
            return server.finish().await;
        }
        let password = format!("mysql_native_password USING PASSWORD({})", lit(PASSWORD));
        let chains = [
            (
                server.name("_a"),
                format!("unix_socket OR {password}"),
                "unix_socket OR mysql_native_password",
            ),
            (
                server.name("_b"),
                format!("{password} OR unix_socket"),
                "mysql_native_password OR unix_socket",
            ),
        ];
        for (name, via, expected) in &chains {
            let account = account_sql(name, "%");
            server.undo(format!("DROP USER IF EXISTS {account}"));
            server
                .sql(&format!("CREATE USER {account} IDENTIFIED VIA {via}"))
                .await;
            let stored = server
                .column(&format!(
                    "SELECT JSON_VALUE(Priv, '$.authentication_string') \
                     FROM mysql.global_priv WHERE User = {} AND Host = '%'",
                    lit(name)
                ))
                .await
                .remove(0);
            assert!(stored.len() >= 41, "no hash was stored: {stored}");

            let detail = server.detail(&acc(name, Some("%"))).await;
            assert_eq!(attribute(&detail, "authPlugin"), Some(*expected));
            let json = serde_json::to_value(&detail).unwrap();
            assert_absent(&stored, "the hash", &json, &format!("{detail:?}"));
            assert_absent(&stored[1..], "the digest", &json, &format!("{detail:?}"));
        }
        // One plugin: its name alone.
        let single = server.name("_c");
        server.user(&single, "%").await;
        let detail = server.detail(&acc(&single, Some("%"))).await;
        assert_eq!(
            attribute(&detail, "authPlugin"),
            Some("mysql_native_password")
        );
        server.finish().await;
    })
    .await;
}

/// The rows of `sql` (bound to `params`, read by `root`) whose first column starts with
/// the test's prefix: `(name, host)`.
async fn rows_after(server: &Server, sql: &str, params: [&str; 4]) -> Vec<(String, String)> {
    let stmt = Statement {
        sql: sql.to_string(),
        params: params
            .iter()
            .map(|p| SqlParam::Text((*p).to_string()))
            .collect(),
    };
    let rs = match server.root.query(&stmt).await {
        Ok(rs) => rs,
        Err(e) => panic!("{sql}: {}", e.message),
    };
    let text = |cell: &CellValue| match cell {
        CellValue::Text(s) => s.clone(),
        other => panic!("{sql}: {other:?}"),
    };
    rs.rows
        .iter()
        .map(|row| (text(&row[0]), text(&row[1])))
        .filter(|(name, _)| name.starts_with(&server.base))
        .collect()
}

/// The statements that page the account list, on the servers themselves: from the start
/// they give every account in byte order (`B` before `a`), and after a key only what
/// follows it. (A second page needs more than 5,000 accounts; this runs its statement.)
#[tokio::test]
async fn list_statements_page_after_a_key() {
    on_all_targets(|url, kind| async move {
        let server = Server::open(&url, kind).await;
        let name = |suffix: &str| server.name(suffix);
        let (upper, a, b, c) = (name("_B"), name("_a"), name("_b"), name("_c"));
        for (account, host) in [
            (&a, "%"),
            (&c, "%"),
            (&b, "localhost"),
            (&upper, "%"),
            (&b, "%"),
        ] {
            server.user(account, host).await;
        }
        let pair = |name: &String, host: &str| (name.clone(), host.to_string());
        let all = [
            pair(&upper, "%"),
            pair(&a, "%"),
            pair(&b, "%"),
            pair(&b, "localhost"),
            pair(&c, "%"),
        ];
        let lists: Vec<&str> = ALL_SQL
            .iter()
            .copied()
            .filter(|sql| {
                if server.mariadb {
                    (sql.contains("FROM mysql.global_priv WHERE") && sql.contains(" ORDER BY "))
                        || sql.contains("is_role FROM mysql.user WHERE")
                } else {
                    sql.contains("account_locked, password_expired FROM mysql.user WHERE")
                }
            })
            .collect();
        assert_eq!(lists.len(), if server.mariadb { 2 } else { 1 });
        for sql in lists {
            assert_eq!(
                rows_after(&server, sql, ["", "", "", ""]).await,
                all,
                "{sql}"
            );
            assert_eq!(
                rows_after(&server, sql, ["-", &b, &b, "%"]).await,
                all[3..],
                "{sql}"
            );
            assert_eq!(
                rows_after(&server, sql, ["-", &upper, &upper, "%"]).await,
                all[1..],
                "{sql}"
            );
            assert!(
                rows_after(&server, sql, ["-", &c, &c, "%"])
                    .await
                    .is_empty()
            );
        }

        // MySQL: the roles that are granted, paged the same way.
        if !server.mariadb {
            let (r1, r2) = (
                server.role(&name("_r1")).await,
                server.role(&name("_r2")).await,
            );
            for role in [&r1, &r2] {
                server
                    .sql(&format!(
                        "GRANT {} TO {}",
                        lit(&role.name),
                        account_sql(&a, "%")
                    ))
                    .await;
            }
            let granted: Vec<&str> = ALL_SQL
                .iter()
                .copied()
                .filter(|sql| {
                    sql.contains("FROM mysql.role_edges WHERE") && sql.contains("GROUP BY")
                })
                .collect();
            assert_eq!(granted.len(), 1);
            let both = [pair(&r1.name, "%"), pair(&r2.name, "%")];
            assert_eq!(
                rows_after(&server, granted[0], ["", "", "", ""]).await,
                both
            );
            assert_eq!(
                rows_after(&server, granted[0], ["-", &r1.name, &r1.name, "%"]).await,
                both[1..]
            );
        }
        server.finish().await;
    })
    .await;
}
