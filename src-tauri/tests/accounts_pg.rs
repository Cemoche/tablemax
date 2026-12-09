//! PostgreSQL roles, attributes, memberships and privileges (`driver::accounts`), against
//! the test server. Every test creates its own roles, named `tmx_acc_<unique>…` (password
//! of the login roles: the documented test password), and drops them at the end.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::accounts::postgres::{
    ALWAYS_EXPIRED, TIMED_OUT, detail_capped, detail_within, list_within,
};
use tablemax_lib::driver::accounts::{
    AccountDetail, AccountKind, AccountList, AccountRef, AccountSummary, Limitation,
    PrivilegeRow, PrivilegeScope, RoleGrant, Via, account_detail, list_accounts,
};
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::Statement;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::value::CellValue;

/// A quoted identifier.
fn q(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn role(name: &str) -> AccountRef {
    AccountRef {
        name: name.to_string(),
        host: None,
    }
}

async fn run(s: &dyn Session, sql: &str) {
    if let Err(e) = s.execute(sql).await {
        panic!("{sql}: {e:?}");
    }
}

/// What a test leaves on the server, removed when it ends, even on a failed assertion:
/// `first` (latest first), then what each role owns or was granted, then the roles.
struct Cleanup {
    params: ConnectParams,
    first: Vec<String>,
    roles: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let params = self.params.clone();
        let mut sql: Vec<String> = self.first.iter().rev().cloned().collect();
        sql.extend(self.roles.iter().map(|r| format!("DROP OWNED BY {}", q(r))));
        sql.extend(self.roles.iter().map(|r| format!("DROP ROLE IF EXISTS {}", q(r))));
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(s) = connect_postgres(&params).await {
                    for stmt in &sql {
                        let _ = s.execute(stmt).await;
                    }
                    let _ = s.close().await;
                }
            });
        })
        .join();
    }
}

/// The superuser session of one test, with its unique names.
struct Fx {
    admin: Arc<dyn Session>,
    params: ConnectParams,
    tag: String,
    cleanup: Cleanup,
}

impl Fx {
    async fn open(url: &str) -> Fx {
        let params = params_from_url(url, DriverKind::Postgres);
        let admin = connect_postgres(&params).await.unwrap();
        Fx {
            admin,
            cleanup: Cleanup {
                params: params.clone(),
                first: Vec::new(),
                roles: Vec::new(),
            },
            params,
            tag: unique_schema(),
        }
    }

    fn s(&self) -> &dyn Session {
        self.admin.as_ref()
    }

    /// `tmx_acc_<unique>_<what>`.
    fn name(&self, what: &str) -> String {
        format!("tmx_acc_{}_{what}", self.tag)
    }

    /// The database of the test URL.
    fn database(&self) -> String {
        self.params.database.clone().expect("database in the test url")
    }

    async fn run(&self, sql: &str) {
        run(self.s(), sql).await;
    }

    /// Creates the role `name` with `options`.
    async fn role_named(&mut self, name: &str, options: &str) {
        self.cleanup.roles.push(name.to_string());
        self.run(&format!("CREATE ROLE {} {options}", q(name))).await;
    }

    /// Creates the role `tmx_acc_<unique>_<what>` and returns its name.
    async fn role(&mut self, what: &str, options: &str) -> String {
        let name = self.name(what);
        self.role_named(&name, options).await;
        name
    }

    /// A schema of its own in the test database, with a table `items (id serial, note)`.
    async fn schema(&mut self) -> String {
        let schema = self.tag.clone();
        self.cleanup
            .first
            .push(format!("DROP SCHEMA IF EXISTS {} CASCADE", q(&schema)));
        self.run(&format!("CREATE SCHEMA {}", q(&schema))).await;
        self.run(&format!(
            "CREATE TABLE {}.items (id serial PRIMARY KEY, note text)",
            q(&schema)
        ))
        .await;
        schema
    }

    /// A session of `user` (a login role of the test) on `database`.
    async fn session_of(&self, user: &str, database: &str) -> Arc<dyn Session> {
        let mut params = self.params.clone();
        params.user = user.to_string();
        params.password = Some("tablemax".to_string());
        params.database = Some(database.to_string());
        connect_postgres(&params).await.unwrap()
    }
}

/// The major version of the server (`16` for `16.4`).
fn major(s: &dyn Session) -> u32 {
    let version = s.server_version();
    let digits: String = version.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().unwrap_or_else(|_| panic!("server version {version}"))
}

fn summary<'a>(list: &'a AccountList, name: &str) -> &'a AccountSummary {
    list.accounts
        .iter()
        .find(|a| a.account.name == name)
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

fn attributes(d: &AccountDetail) -> Vec<(&str, Option<&str>)> {
    d.attributes
        .iter()
        .map(|a| (a.key.as_str(), a.value.as_deref()))
        .collect()
}

fn attribute<'a>(d: &'a AccountDetail, key: &str) -> Option<&'a str> {
    d.attributes
        .iter()
        .find(|a| a.key == key)
        .unwrap_or_else(|| panic!("no attribute {key}"))
        .value
        .as_deref()
}

fn row(
    scope: PrivilegeScope,
    object: &str,
    column: Option<&str>,
    privilege: &str,
    grantable: bool,
    via: Option<Via>,
) -> PrivilegeRow {
    PrivilegeRow {
        scope,
        object: Some(object.to_string()),
        column: column.map(String::from),
        privilege: privilege.to_string(),
        grantable,
        via,
    }
}

/// The rows granted to the role itself (not through its ownership or `PUBLIC`).
fn direct(d: &AccountDetail) -> Vec<PrivilegeRow> {
    d.privileges
        .iter()
        .filter(|p| p.via.is_none())
        .cloned()
        .collect()
}

#[tokio::test]
async fn lists_roles_with_kind_and_system_flag() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let group = fx.role("group", "NOLOGIN").await;

        let list = list_accounts(fx.s()).await.unwrap();
        assert!(list.limitations.is_empty());
        assert_eq!(
            summary(&list, &login),
            &AccountSummary {
                account: role(&login),
                kind: AccountKind::User,
                system: false,
                locked: false,
            }
        );
        assert_eq!(
            summary(&list, &group),
            &AccountSummary {
                account: role(&group),
                kind: AccountKind::Role,
                system: false,
                locked: false,
            }
        );
        // A predefined role (PostgreSQL 14+).
        let predefined = summary(&list, "pg_read_all_data");
        assert_eq!((predefined.kind, predefined.system), (AccountKind::Role, true));
        // The role of the connection.
        let me = summary(&list, &fx.params.user);
        assert_eq!((me.kind, me.system), (AccountKind::User, false));
        // Sorted by name, case put aside.
        assert!(list.accounts.windows(2).all(|w| {
            w[0].account.name.to_lowercase() <= w[1].account.name.to_lowercase()
        }));
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn detail_attributes() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let app = fx
            .role(
                "app",
                "LOGIN CREATEDB CONNECTION LIMIT 3 \
                 VALID UNTIL '2031-02-03 04:05:06+00' PASSWORD 'tablemax'",
            )
            .await;
        let group = fx
            .role("group", "NOLOGIN NOINHERIT VALID UNTIL 'infinity'")
            .await;
        // The date does not follow the session's settings.
        fx.run("SET TIME ZONE 'Asia/Tokyo'").await;
        fx.run("SET datestyle = 'German, DMY'").await;

        let d = account_detail(fx.s(), &role(&app)).await.unwrap();
        assert_eq!(d.account, role(&app));
        assert_eq!(d.kind, AccountKind::User);
        assert_eq!(
            attributes(&d),
            [
                ("superuser", Some("false")),
                ("inherit", Some("true")),
                ("createRole", Some("false")),
                ("createDb", Some("true")),
                ("canLogin", Some("true")),
                ("replication", Some("false")),
                ("bypassRls", Some("false")),
                ("connectionLimit", Some("3")),
                ("validUntil", Some("2031-02-03T04:05:06Z")),
            ]
        );
        assert!(d.member_of.is_empty() && d.members.is_empty());
        assert!(!d.truncated);
        assert!(d.limitations.is_empty());

        let d = account_detail(fx.s(), &role(&group)).await.unwrap();
        assert_eq!(d.kind, AccountKind::Role);
        assert_eq!(attribute(&d, "inherit"), Some("false"));
        assert_eq!(attribute(&d, "canLogin"), Some("false"));
        // No limit, and a password that never expires: no value.
        assert_eq!(attribute(&d, "connectionLimit"), None);
        assert_eq!(attribute(&d, "validUntil"), None);

        // A password that is never valid has a name, not a date.
        let gone = fx.role("gone", "NOLOGIN VALID UNTIL '-infinity'").await;
        let d = account_detail(fx.s(), &role(&gone)).await.unwrap();
        assert_eq!(attribute(&d, "validUntil"), Some(ALWAYS_EXPIRED));

        // The superuser of the test server.
        let d = account_detail(fx.s(), &role(&fx.params.user)).await.unwrap();
        assert_eq!(attribute(&d, "superuser"), Some("true"));
        assert_eq!(attribute(&d, "bypassRls"), Some("true"));
        assert_eq!(attribute(&d, "validUntil"), None);
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn memberships_both_ways() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let group = fx.role("group", "NOLOGIN").await;
        let other = fx.role("other", "NOLOGIN").await;
        fx.run(&format!("GRANT {} TO {} WITH ADMIN OPTION", q(&group), q(&login)))
            .await;
        fx.run(&format!("GRANT {} TO {}", q(&group), q(&other))).await;
        // PostgreSQL 16 keeps one membership row per grantor: the same membership granted
        // again by `login`, this time with the admin option, is still one membership.
        let per_grantor = major(fx.s()) >= 16;
        if per_grantor {
            fx.cleanup.first.push(format!(
                "REVOKE {} FROM {} GRANTED BY {}",
                q(&group),
                q(&other),
                q(&login)
            ));
            fx.run(&format!(
                "GRANT {} TO {} WITH ADMIN OPTION GRANTED BY {}",
                q(&group),
                q(&other),
                q(&login)
            ))
            .await;
        }

        let d = account_detail(fx.s(), &role(&login)).await.unwrap();
        assert_eq!(
            d.member_of,
            [RoleGrant {
                role: role(&group),
                admin: true
            }]
        );
        assert!(d.members.is_empty());

        let d = account_detail(fx.s(), &role(&group)).await.unwrap();
        assert!(d.member_of.is_empty());
        assert_eq!(
            d.members,
            [
                RoleGrant {
                    role: role(&login),
                    admin: true
                },
                RoleGrant {
                    role: role(&other),
                    admin: per_grantor
                },
            ]
        );

        let d = account_detail(fx.s(), &role(&other)).await.unwrap();
        assert_eq!(
            d.member_of,
            [RoleGrant {
                role: role(&group),
                admin: per_grantor
            }]
        );
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn privileges_by_scope() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let schema = fx.schema().await;
        let (s, l, db) = (q(&schema), q(&login), fx.database());
        for sql in [
            format!("CREATE VIEW {s}.notes AS SELECT note FROM {s}.items"),
            format!(
                "CREATE FUNCTION {s}.twice(integer) RETURNS integer \
                 LANGUAGE sql AS 'SELECT $1 * 2'"
            ),
            format!("CREATE PROCEDURE {s}.noop() LANGUAGE sql AS 'SELECT 1'"),
            format!("GRANT SELECT ON {s}.items TO {l} WITH GRANT OPTION"),
            format!("GRANT UPDATE (note) ON {s}.items TO {l}"),
            format!("GRANT SELECT ON {s}.notes TO {l}"),
            format!("GRANT USAGE ON SCHEMA {s} TO {l}"),
            format!("GRANT CONNECT ON DATABASE {} TO {l}", q(&db)),
            format!("GRANT USAGE ON SEQUENCE {s}.items_id_seq TO {l}"),
            format!("GRANT EXECUTE ON FUNCTION {s}.twice(integer) TO {l}"),
            format!("GRANT EXECUTE ON PROCEDURE {s}.noop() TO {l}"),
        ] {
            fx.run(&sql).await;
        }

        let d = account_detail(fx.s(), &role(&login)).await.unwrap();
        use PrivilegeScope::*;
        let items = format!("{schema}.items");
        assert_eq!(
            direct(&d),
            [
                row(Database, &db, None, "CONNECT", false, None),
                row(Schema, &schema, None, "USAGE", false, None),
                row(Table, &items, None, "SELECT", true, None),
                row(Table, &format!("{schema}.notes"), None, "SELECT", false, None),
                row(Column, &items, Some("note"), "UPDATE", false, None),
                row(Routine, &format!("{schema}.noop()"), None, "EXECUTE", false, None),
                row(Routine, &format!("{schema}.twice(integer)"), None, "EXECUTE", false, None),
                row(Sequence, &format!("{schema}.items_id_seq"), None, "USAGE", false, None),
            ]
        );
        // The role owns nothing; what is left is what everyone gets, on databases and
        // schemas only.
        for p in d.privileges.iter().filter(|p| p.via.is_some()) {
            assert_eq!(p.via, Some(Via::Public), "{p:?}");
            assert!(matches!(p.scope, Database | Schema), "{p:?}");
        }
        assert!(!d.truncated);
        assert_eq!(d.database.as_deref(), Some(db.as_str()));
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn owner_and_public_rows_are_marked() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let owner = fx.role("owner", "NOLOGIN").await;
        let schema = fx.schema().await;
        let (s, o, db) = (q(&schema), q(&owner), fx.database());
        for sql in [
            format!("CREATE TABLE {s}.owned (id integer)"),
            format!("ALTER TABLE {s}.owned OWNER TO {o}"),
            format!("CREATE FUNCTION {s}.one() RETURNS integer LANGUAGE sql AS 'SELECT 1'"),
            format!("ALTER FUNCTION {s}.one() OWNER TO {o}"),
        ] {
            fx.run(&sql).await;
        }

        let d = account_detail(fx.s(), &role(&owner)).await.unwrap();
        use PrivilegeScope::*;
        // The table's ACL was never set: its owner has the built-in default.
        let owned = format!("{schema}.owned");
        let on_table: Vec<&PrivilegeRow> = d
            .privileges
            .iter()
            .filter(|p| p.scope == Table && p.object.as_deref() == Some(owned.as_str()))
            .collect();
        for privilege in [
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "TRUNCATE",
            "REFERENCES",
            "TRIGGER",
        ] {
            assert!(
                on_table.iter().any(|p| p.privilege == privilege),
                "{privilege} in {on_table:?}"
            );
        }
        assert!(on_table.iter().all(|p| p.via == Some(Via::Owner)));

        // Its function: the owner's row, and no row for the EXECUTE everyone has.
        let routines: Vec<PrivilegeRow> = d
            .privileges
            .iter()
            .filter(|p| p.scope == Routine)
            .cloned()
            .collect();
        assert_eq!(
            routines,
            [row(
                Routine,
                &format!("{schema}.one()"),
                None,
                "EXECUTE",
                false,
                Some(Via::Owner)
            )]
        );

        // What everyone gets on the database and on the `public` schema.
        let public = |scope, object: &str, privilege| {
            row(scope, object, None, privilege, false, Some(Via::Public))
        };
        assert!(d.privileges.contains(&public(Database, &db, "CONNECT")));
        assert!(d.privileges.contains(&public(Schema, "public", "USAGE")));
        for p in d.privileges.iter().filter(|p| p.via == Some(Via::Public)) {
            assert!(matches!(p.scope, Database | Schema), "{p:?}");
        }
        assert!(direct(&d).is_empty(), "{:?}", direct(&d));
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn database_is_the_current_one() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let schema = fx.schema().await;
        let db = fx.database();
        fx.run(&format!("GRANT SELECT ON {}.items TO {}", q(&schema), q(&login)))
            .await;

        let here = account_detail(fx.s(), &role(&login)).await.unwrap();
        assert_eq!(here.database.as_deref(), Some(db.as_str()));
        use PrivilegeScope::*;
        let table = row(Table, &format!("{schema}.items"), None, "SELECT", false, None);
        assert_eq!(direct(&here), [table]);

        // From another database of the same server: its own objects (none for this
        // role), and the same database privileges.
        let mut elsewhere = fx.params.clone();
        elsewhere.database = Some("postgres".to_string());
        let other = connect_postgres(&elsewhere).await.unwrap();
        let there = account_detail(other.as_ref(), &role(&login)).await.unwrap();
        assert_eq!(there.database.as_deref(), Some("postgres"));
        assert!(direct(&there).is_empty(), "{:?}", direct(&there));
        let on_db = |d: &AccountDetail| -> Vec<PrivilegeRow> {
            d.privileges
                .iter()
                .filter(|p| p.scope == Database && p.object.as_deref() == Some(db.as_str()))
                .cloned()
                .collect()
        };
        assert!(!on_db(&here).is_empty());
        assert_eq!(on_db(&here), on_db(&there));
        other.close().await.unwrap();
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn odd_role_names() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let tag = fx.tag.clone();
        let odd = [
            format!("tmx_acc_{tag} we'ird role"),
            format!("tmx_acc_{tag}_rôle_é"),
            format!("tmx_acc_{tag}\"; DROP ROLE x; --"),
            format!("tmx_acc_{tag}\nline $1 \\"),
        ];
        for name in &odd {
            fx.role_named(name, "NOLOGIN").await;
        }
        fx.run(&format!("GRANT {} TO {}", q(&odd[0]), q(&odd[1]))).await;

        let list = list_accounts(fx.s()).await.unwrap();
        for name in &odd {
            assert_eq!(summary(&list, name).kind, AccountKind::Role);
            let d = account_detail(fx.s(), &role(name)).await.unwrap();
            assert_eq!(d.account, role(name));
            assert_eq!(d.attributes.len(), 9);
        }
        let d = account_detail(fx.s(), &role(&odd[1])).await.unwrap();
        assert_eq!(
            d.member_of,
            [RoleGrant {
                role: role(&odd[0]),
                admin: false
            }]
        );
        let d = account_detail(fx.s(), &role(&odd[0])).await.unwrap();
        assert_eq!(
            d.members,
            [RoleGrant {
                role: role(&odd[1]),
                admin: false
            }]
        );

        // The longest name a role can have (63 bytes), and a longer one that starts the
        // same: the server would cut an identifier, not a bound value.
        let base = fx.name("");
        let longest = format!("{base}{}", "x".repeat(63 - base.len()));
        fx.role_named(&longest, "NOLOGIN").await;
        let d = account_detail(fx.s(), &role(&longest)).await.unwrap();
        assert_eq!(d.account, role(&longest));
        for other in [format!("{longest}yy"), longest.to_uppercase(), format!("{longest} ")] {
            let err = account_detail(fx.s(), &role(&other)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{other}");
        }
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn privileges_are_capped() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let schema = fx.schema().await;
        fx.run(&format!(
            "GRANT SELECT, INSERT, UPDATE, DELETE ON {}.items TO {}",
            q(&schema),
            q(&login)
        ))
        .await;

        let full = account_detail(fx.s(), &role(&login)).await.unwrap();
        assert!(!full.truncated);
        assert_eq!(direct(&full).len(), 4);

        let capped = detail_capped(fx.s(), &role(&login), 3).await.unwrap();
        assert_eq!(capped.privileges.len(), 3);
        assert!(capped.truncated);
        // The rest of the detail is whole.
        assert_eq!(capped.attributes, full.attributes);

        let none = detail_capped(fx.s(), &role(&login), 0).await.unwrap();
        assert!(none.privileges.is_empty());
        assert!(none.truncated);
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn unknown_role_is_not_found() {
    for url in pg_urls() {
        let fx = Fx::open(&url).await;
        let absent = fx.name("absent");
        for name in [absent.as_str(), "", "public", "PUBLIC", "0", "10"] {
            let err = account_detail(fx.s(), &role(name)).await.unwrap_err();
            assert_eq!(err.kind, ErrorKind::NotFound, "{name}");
        }
        // A PostgreSQL role has no host.
        let with_host = AccountRef {
            name: fx.params.user.clone(),
            host: Some("%".into()),
        };
        let err = account_detail(fx.s(), &with_host).await.unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);
        fx.admin.close().await.unwrap();
    }
}

#[tokio::test]
async fn no_password_hash_in_output() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        // The stored hash, read as the superuser of the test server: what must never show.
        let out = fx
            .s()
            .execute(&format!(
                "SELECT rolpassword FROM pg_authid WHERE rolname = '{login}'"
            ))
            .await
            .unwrap();
        let hash = match &out.result.unwrap().rows[0][0] {
            CellValue::Text(hash) => hash.clone(),
            other => panic!("no stored hash: {other:?}"),
        };
        assert!(hash.starts_with("SCRAM-SHA-256$") || hash.starts_with("md5"));
        let parts: Vec<&str> = hash
            .split(['$', ':'])
            .filter(|part| part.len() >= 16)
            .collect();
        assert!(!parts.is_empty());

        let list = list_accounts(fx.s()).await.unwrap();
        summary(&list, &login);
        let mut outputs = vec![serde_json::to_string(&list).unwrap()];
        for name in [login.as_str(), fx.params.user.as_str()] {
            let d = account_detail(fx.s(), &role(name)).await.unwrap();
            outputs.push(serde_json::to_string(&d).unwrap());
            outputs.push(format!("{d:?}"));
        }
        for output in &outputs {
            assert!(!output.contains(&hash));
            assert!(!output.contains("SCRAM-SHA-256"));
            assert!(!output.contains("rolpassword"));
            for part in &parts {
                assert!(!output.contains(part));
            }
        }
        fx.admin.close().await.unwrap();
    }
}

/// PostgreSQL lets every role read the role and ACL catalogs: a role with no attribute
/// and no grant reads what the superuser reads.
#[tokio::test]
async fn ordinary_role_reads_what_a_superuser_reads() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let group = fx.role("group", "NOLOGIN").await;
        let schema = fx.schema().await;
        fx.run(&format!("GRANT {} TO {}", q(&group), q(&login))).await;
        fx.run(&format!("GRANT SELECT ON {}.items TO {}", q(&schema), q(&group)))
            .await;

        let low = fx.session_of(&login, &fx.database()).await;
        let list = list_accounts(low.as_ref()).await.unwrap();
        assert!(list.limitations.is_empty());
        assert_eq!(summary(&list, &login).kind, AccountKind::User);
        assert_eq!(summary(&list, &group).kind, AccountKind::Role);
        assert!(summary(&list, "pg_read_all_data").system);
        summary(&list, &fx.params.user);

        // The roles of this test: the same detail from both sides. (Rows that everyone
        // gets are left out: other tests create databases meanwhile.)
        let granted = |mut d: AccountDetail| {
            d.privileges.retain(|p| p.via != Some(Via::Public));
            d
        };
        for name in [&login, &group] {
            let mine = granted(account_detail(low.as_ref(), &role(name)).await.unwrap());
            let theirs = granted(account_detail(fx.s(), &role(name)).await.unwrap());
            assert_eq!(mine, theirs);
            assert_eq!(mine.attributes.len(), 9);
            assert!(mine.limitations.is_empty());
        }
        let mine = account_detail(low.as_ref(), &role(&group)).await.unwrap();
        assert_eq!(
            mine.members,
            [RoleGrant {
                role: role(&login),
                admin: false
            }]
        );
        assert_eq!(
            direct(&mine),
            [row(
                PrivilegeScope::Table,
                &format!("{schema}.items"),
                None,
                "SELECT",
                false,
                None
            )]
        );
        // The superuser's attributes too.
        let admin = account_detail(low.as_ref(), &role(&fx.params.user)).await.unwrap();
        assert_eq!(attribute(&admin, "superuser"), Some("true"));
        low.close().await.unwrap();
        fx.admin.close().await.unwrap();
    }
}

/// A database whose administrator took the catalogs away from `PUBLIC`: each closed
/// catalog is a limitation, the rest is still read.
#[tokio::test]
async fn closed_catalogs_become_limitations() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        // Catalog privileges are per database: a database of its own, so that no other
        // test sees them change.
        let db = fx.name("db");
        fx.cleanup
            .first
            .push(format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", q(&db)));
        fx.run(&format!("CREATE DATABASE {}", q(&db))).await;
        let mut inside = fx.params.clone();
        inside.database = Some(db.clone());
        let root = connect_postgres(&inside).await.unwrap();
        run(root.as_ref(), "CREATE TABLE public.notes (id integer)").await;
        run(
            root.as_ref(),
            &format!("GRANT SELECT ON public.notes TO {}", q(&login)),
        )
        .await;
        for catalog in ["pg_roles", "pg_auth_members", "pg_proc"] {
            run(
                root.as_ref(),
                &format!("REVOKE SELECT ON pg_catalog.{catalog} FROM PUBLIC"),
            )
            .await;
        }

        let low = fx.session_of(&login, &db).await;
        let list = list_accounts(low.as_ref()).await.unwrap();
        assert_eq!(
            list,
            AccountList {
                accounts: vec![AccountSummary {
                    account: role(&login),
                    kind: AccountKind::User,
                    system: false,
                    locked: false,
                }],
                limitations: vec![Limitation::OwnAccountOnly],
            }
        );
        let d = account_detail(low.as_ref(), &role(&login)).await.unwrap();
        assert_eq!(d.account, role(&login));
        assert_eq!(d.kind, AccountKind::User);
        assert!(d.attributes.is_empty() && d.member_of.is_empty() && d.members.is_empty());
        assert_eq!(
            d.limitations,
            [
                Limitation::OwnAccountOnly,
                Limitation::RolesHidden,
                Limitation::RoutinesHidden
            ]
        );
        assert_eq!(d.database.as_deref(), Some(db.as_str()));
        let notes = || row(PrivilegeScope::Table, "public.notes", None, "SELECT", false, None);
        assert_eq!(direct(&d), [notes()]);
        // Another role cannot be told apart from a missing one.
        let err = account_detail(low.as_ref(), &role(&fx.params.user))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::NotFound);

        // The superuser is not restricted.
        let list = list_accounts(root.as_ref()).await.unwrap();
        assert!(list.limitations.is_empty());
        summary(&list, &login);

        // `pg_roles` open again: every role, with its attributes; the two other catalogs
        // stay closed.
        run(root.as_ref(), "GRANT SELECT ON pg_catalog.pg_roles TO PUBLIC").await;
        let list = list_accounts(low.as_ref()).await.unwrap();
        assert!(list.limitations.is_empty());
        summary(&list, &fx.params.user);
        let d = account_detail(low.as_ref(), &role(&login)).await.unwrap();
        assert_eq!(d.attributes.len(), 9);
        assert_eq!(
            d.limitations,
            [Limitation::RolesHidden, Limitation::RoutinesHidden]
        );
        assert_eq!(direct(&d), [notes()]);
        let d = account_detail(low.as_ref(), &role(&fx.params.user)).await.unwrap();
        assert_eq!(attribute(&d, "superuser"), Some("true"));

        low.close().await.unwrap();
        root.close().await.unwrap();
        fx.admin.close().await.unwrap();
    }
}

/// The bootstrap superuser owns every system catalog: those rows are left out (they would
/// fill a third of the cap), while a grant on a catalog is what the dialog is for.
#[tokio::test]
async fn system_catalogs_show_grants_not_their_owner() {
    for url in pg_urls() {
        let mut fx = Fx::open(&url).await;
        let login = fx.role("login", "LOGIN PASSWORD 'tablemax'").await;
        let schema = fx.schema().await;
        fx.cleanup.first.push(format!(
            "REVOKE SELECT ON pg_catalog.pg_statistic FROM {}",
            q(&login)
        ));
        fx.run(&format!(
            "GRANT SELECT ON pg_catalog.pg_statistic TO {}",
            q(&login)
        ))
        .await;

        use PrivilegeScope::*;
        let d = account_detail(fx.s(), &role(&login)).await.unwrap();
        assert_eq!(
            direct(&d),
            [row(Table, "pg_catalog.pg_statistic", None, "SELECT", false, None)]
        );

        let d = account_detail(fx.s(), &role(&fx.params.user)).await.unwrap();
        assert!(!d.truncated);
        let in_system = |p: &&PrivilegeRow| {
            let object = p.object.as_deref().unwrap_or_default();
            object.starts_with("pg_catalog.") || object.starts_with("information_schema.")
        };
        let system: Vec<&PrivilegeRow> = d.privileges.iter().filter(in_system).collect();
        assert!(
            !system.iter().any(|p| p.via == Some(Via::Owner)),
            "{} system rows, e.g. {:?}",
            system.len(),
            system.first()
        );
        // What it owns elsewhere is still there.
        let items = format!("{schema}.items");
        assert!(d.privileges.contains(&row(
            Table,
            &items,
            None,
            "SELECT",
            false,
            Some(Via::Owner)
        )));
        fx.admin.close().await.unwrap();
    }
}

/// The accounts are read on the connection the grid uses. When they run out of time behind
/// a read or a commit in flight there, that other statement is not cancelled: it ends on
/// its own, and the accounts statement never starts.
#[tokio::test]
async fn timeout_spares_the_other_statements() {
    for url in pg_urls() {
        let fx = Fx::open(&url).await;
        let limit = Duration::from_millis(300);
        let sleep = || Statement {
            sql: "SELECT pg_sleep(2)".to_string(),
            params: vec![],
        };
        let assert_timed_out = |err: tablemax_lib::error::AppError, start: Instant| {
            assert_eq!(
                (err.kind, err.message.as_str()),
                (ErrorKind::Query, TIMED_OUT)
            );
            let took = start.elapsed();
            assert!(took >= limit && took < Duration::from_millis(1500), "{took:?}");
        };

        // A read (a page, a count).
        let (s, stmt) = (fx.admin.clone(), sleep());
        let read = tokio::spawn(async move { s.query(&stmt).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        let err = list_within(fx.s(), limit).await.unwrap_err();
        assert_timed_out(err, start);
        let rows = read.await.unwrap().expect("the read in flight was cancelled");
        assert_eq!(rows.rows.len(), 1);

        // A commit.
        let (s, stmt) = (fx.admin.clone(), sleep());
        let commit = tokio::spawn(async move { s.apply(&[stmt], &[false]).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        let me = role(&fx.params.user);
        let err = detail_within(fx.s(), &me, 10, limit).await.unwrap_err();
        assert_timed_out(err, start);
        let outcome = commit.await.unwrap().expect("the commit in flight was cancelled");
        assert!(outcome.applied, "{outcome:?}");

        // The connection is as good as before.
        let list = list_accounts(fx.s()).await.unwrap();
        summary(&list, &fx.params.user);
        let d = account_detail(fx.s(), &me).await.unwrap();
        assert_eq!(d.account, me);
        fx.admin.close().await.unwrap();
    }
}
