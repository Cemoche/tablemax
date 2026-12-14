//! Users and privileges through the session manager (`users_list`, `user_detail`,
//! `users_cancel`): read on the workspace's browse connection, on PostgreSQL, MySQL 8.4 and
//! MariaDB 11.4. Each test creates its own accounts and roles (`tmx_acc_<unique>…`,
//! password `tablemax`, the documented test password) and databases, and drops them at the
//! end, also when it fails. The servers are shared with the other tests running at the same
//! time: assertions look at the test's own accounts only.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{mysql_urls, params_from_url, pg_urls, unique_schema};
use tablemax_lib::driver::accounts::{
    AccountDetail, AccountKind, AccountList, AccountRef, Limitation, PrivilegeScope,
    account_detail, list_accounts,
};
use tablemax_lib::driver::cancel::StatementCancel;
use tablemax_lib::driver::dml::{EditValue, RowChange, RowKey};
use tablemax_lib::driver::query::Statement;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{self, ConnectParams, Dialect, DriverKind, ObjectRef, Session};
use tablemax_lib::error::{AppResult, ErrorKind};
use tablemax_lib::manager::{
    ACCOUNT_NUL, ACCOUNT_TOO_LONG, SessionManager, USERS_CONNECTION_CHANGED,
};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::CellValue;

const WAIT: Duration = Duration::from_secs(30);
const PASSWORD: &str = "tablemax";

/// Every server of the stack: PostgreSQL, then MySQL 8 and MariaDB 11 (the URL order of
/// `scripts/test-dbs.sh env`).
fn targets() -> Vec<(String, DriverKind)> {
    let pg = pg_urls().into_iter().map(|u| (u, DriverKind::Postgres));
    let my = mysql_urls().into_iter().enumerate().map(|(i, u)| {
        let kind = if i == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        (u, kind)
    });
    pg.chain(my).collect()
}

fn acc(name: &str, host: Option<&str>) -> AccountRef {
    AccountRef {
        name: name.to_string(),
        host: host.map(str::to_string),
    }
}

/// A string literal (MySQL: under the default `sql_mode`, backslash escapes on).
fn lit(d: Dialect, s: &str) -> String {
    match d {
        Dialect::Postgres => format!("'{}'", s.replace('\'', "''")),
        _ => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''")),
    }
}

/// A quoted identifier.
fn ident(d: Dialect, s: &str) -> String {
    match d {
        Dialect::Postgres => format!("\"{}\"", s.replace('"', "\"\"")),
        _ => format!("`{}`", s.replace('`', "``")),
    }
}

/// What a test leaves on a server, undone in reverse order on a new connection when the
/// test ends, also after a failed assertion. Each statement waits at most a few seconds for
/// a lock: after a failure, a session of the test (its runtime blocked by this drop) may
/// still hold one, and the cleanup must not wait for it forever.
struct Cleanup {
    params: ConnectParams,
    sql: Vec<String>,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let params = self.params.clone();
        let sql: Vec<String> = self.sql.drain(..).rev().collect();
        let _ = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async {
                if let Ok(any) = driver::connect(&params).await
                    && let Ok(s) = any.sql()
                {
                    let bound = match s.dialect() {
                        Dialect::Postgres => "SET lock_timeout = '5s'",
                        _ => "SET SESSION lock_wait_timeout = 5, innodb_lock_wait_timeout = 5",
                    };
                    let _ = s.execute(bound).await;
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

/// One server: its superuser session, a manager, and what the test created.
struct Fx {
    kind: DriverKind,
    params: ConnectParams,
    admin: Arc<dyn Session>,
    mgr: Arc<SessionManager>,
    _dir: tempfile::TempDir,
    /// 12 hex digits, unique to the test: names stay within MySQL's 32 characters.
    tag: String,
    cleanup: Cleanup,
}

impl Fx {
    async fn open(url: &str, kind: DriverKind) -> Fx {
        let params = params_from_url(url, kind);
        let admin = driver::connect(&params)
            .await
            .unwrap()
            .sql()
            .unwrap()
            .clone();
        let dir = tempfile::tempdir().unwrap();
        let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
        let known_hosts = KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        };
        let mgr = Arc::new(SessionManager::new(
            Arc::new(store),
            Arc::new(MemorySecretStore::new()),
            known_hosts,
        ));
        Fx {
            kind,
            cleanup: Cleanup {
                params: params.clone(),
                sql: Vec::new(),
            },
            params,
            admin,
            mgr,
            _dir: dir,
            tag: unique_schema()[2..14].to_string(),
        }
    }

    fn d(&self) -> Dialect {
        self.admin.dialect()
    }

    fn pg(&self) -> bool {
        self.d() == Dialect::Postgres
    }

    /// `tmx_acc_<tag><suffix>`.
    fn name(&self, suffix: &str) -> String {
        format!("tmx_acc_{}{suffix}", self.tag)
    }

    async fn run(&self, sql: &str) {
        if let Err(e) = self.admin.execute(sql).await {
            panic!("{:?} {sql}: {}", self.kind, e.message);
        }
    }

    fn undo(&mut self, sql: String) {
        self.cleanup.sql.push(sql);
    }

    /// The first column of the first row of `sql` (as the superuser), as text.
    async fn scalar(&self, sql: &str) -> String {
        let out = self.admin.execute(sql).await.unwrap();
        match out.result.unwrap().rows[0][0].clone() {
            CellValue::Text(s) | CellValue::BigInt(s) | CellValue::Decimal(s) => s,
            CellValue::Int(n) => n.to_string(),
            other => panic!("{sql}: {other:?}"),
        }
    }

    /// The account the stack's URL logs in as, as the server lists it.
    async fn me(&self) -> AccountRef {
        if self.pg() {
            return acc(&self.params.user, None);
        }
        let current = self.scalar("SELECT CURRENT_USER()").await;
        let (name, host) = current.rsplit_once('@').unwrap();
        acc(name, Some(host))
    }

    /// A login (PostgreSQL) or user `…@'%'` (MySQL, MariaDB) with the test password.
    async fn login(&mut self, name: &str) -> AccountRef {
        let d = self.d();
        if self.pg() {
            self.undo(format!("DROP ROLE IF EXISTS {}", ident(d, name)));
            self.undo(format!("DROP OWNED BY {}", ident(d, name)));
            self.run(&format!(
                "CREATE ROLE {} LOGIN PASSWORD {}",
                ident(d, name),
                lit(d, PASSWORD)
            ))
            .await;
            acc(name, None)
        } else {
            let account = format!("{}@'%'", lit(d, name));
            self.undo(format!("DROP USER IF EXISTS {account}"));
            self.run(&format!(
                "CREATE USER {account} IDENTIFIED BY {}",
                lit(d, PASSWORD)
            ))
            .await;
            acc(name, Some("%"))
        }
    }

    /// A database of its own (MySQL: a schema), dropped at the end.
    async fn database(&mut self) -> String {
        let db = unique_schema();
        let d = self.d();
        let force = if self.pg() { " WITH (FORCE)" } else { "" };
        self.undo(format!("DROP DATABASE IF EXISTS {}{force}", ident(d, &db)));
        self.run(&format!("CREATE DATABASE {}", ident(d, &db)))
            .await;
        db
    }

    /// A superuser session on `database`.
    async fn admin_on(&self, database: &str) -> Arc<dyn Session> {
        let mut params = self.params.clone();
        params.database = Some(database.to_string());
        driver::connect(&params)
            .await
            .unwrap()
            .sql()
            .unwrap()
            .clone()
    }

    /// A session of the test account `user` on `database`.
    async fn session_of(&self, user: &str, database: Option<&str>) -> Arc<dyn Session> {
        let mut params = self.params.clone();
        params.user = user.to_string();
        params.password = Some(PASSWORD.to_string());
        params.database = database.map(str::to_string);
        driver::connect(&params)
            .await
            .unwrap()
            .sql()
            .unwrap()
            .clone()
    }

    /// A workspace of the manager as the stack's user (or `user`, with the test
    /// password), on the URL's database (or `database`; `Some("")`: none).
    async fn workspace(&self, user: Option<&str>, database: Option<&str>) -> String {
        let p = &self.params;
        let cfg = ConnectionConfig {
            id: String::new(),
            name: "users".into(),
            color: "#888".into(),
            env_tag: EnvTag::Local,
            kind: self.kind,
            host: p.host.clone(),
            port: p.port,
            user: user.unwrap_or(&p.user).to_string(),
            database: match database {
                Some("") => None,
                Some(db) => Some(db.to_string()),
                None => p.database.clone(),
            },
            sqlite_path: None,
            password_mode: PasswordMode::Keyring,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        };
        let password = match user {
            Some(_) => Some(PASSWORD.to_string()),
            None => p.password.clone(),
        };
        let saved = self.mgr.save_connection(cfg, password, None).await.unwrap();
        self.mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap()
            .workspace_id
    }

    async fn list(&self, ws: &str) -> AccountList {
        match self.mgr.users_list(ws).await {
            Ok(list) => list,
            Err(e) => panic!("{:?} users_list: {:?} {}", self.kind, e.kind, e.message),
        }
    }

    async fn detail(&self, ws: &str, a: &AccountRef) -> AccountDetail {
        match self.mgr.user_detail(ws, a).await {
            Ok(d) => {
                assert_eq!(&d.account, a, "{:?}: the account asked", self.kind);
                d
            }
            Err(e) => panic!(
                "{:?} user_detail {a:?}: {:?} {}",
                self.kind, e.kind, e.message
            ),
        }
    }

    /// A server-side id of the workspace's browse connection.
    async fn browse_id(&self, ws: &str) -> String {
        let sql = if self.pg() {
            "SELECT pg_backend_pid()::text"
        } else {
            "SELECT CONNECTION_ID()"
        };
        let stmt = Statement {
            sql: sql.into(),
            params: vec![],
        };
        let browse = self.mgr.browse(ws).await.unwrap();
        match browse.query(&stmt).await.unwrap().rows[0][0].clone() {
            CellValue::Text(s) | CellValue::BigInt(s) | CellValue::Decimal(s) => s,
            CellValue::Int(n) => n.to_string(),
            other => panic!("{other:?}"),
        }
    }

    /// Whether the server-side session `id` (`browse_id`) waits for a row lock (`lock`), or
    /// runs a statement. Found by its id, not by its text: a prepared statement's text is
    /// not shown the same way everywhere.
    async fn busy(&self, id: &str, lock: bool) -> bool {
        let sql = match (self.pg(), lock) {
            (true, true) => format!(
                "SELECT count(*)::text FROM pg_catalog.pg_stat_activity \
                 WHERE pid = {id} AND wait_event_type = 'Lock'"
            ),
            (true, false) => format!(
                "SELECT count(*)::text FROM pg_catalog.pg_stat_activity \
                 WHERE pid = {id} AND state = 'active'"
            ),
            (false, true) => format!(
                "SELECT COUNT(*) FROM information_schema.INNODB_TRX \
                 WHERE trx_mysql_thread_id = {id} AND trx_state = 'LOCK WAIT'"
            ),
            (false, false) => format!(
                "SELECT COUNT(*) FROM information_schema.PROCESSLIST \
                 WHERE ID = {id} AND COMMAND <> 'Sleep'"
            ),
        };
        self.scalar(&sql).await != "0"
    }

    /// Polls [`Self::busy`] every 250 ms: InnoDB refreshes what `INNODB_TRX` shows only
    /// when it was not read for 100 ms, so reading it more often shows the same old state
    /// forever.
    async fn until_busy(&self, id: &str, lock: bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !self.busy(id, lock).await {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{:?}: session {id} never got busy (lock: {lock})",
                self.kind
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// Until a users read of `ws` is installed: on a current-thread runtime it has then run
    /// up to its first wait, which is for the connection.
    async fn until_queued(&self, ws: &str) {
        tokio::time::timeout(WAIT, async {
            while self.mgr.users_reads_running(ws) == 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the users read never started");
    }

    async fn finish(self) {
        self.admin.close().await.unwrap();
    }
}

fn has(d: &AccountDetail, scope: PrivilegeScope, object: &str, privilege: &str) -> bool {
    d.privileges.iter().any(|p| {
        p.scope == scope && p.object.as_deref() == Some(object) && p.privilege == privilege
    })
}

fn listed(list: &AccountList, a: &AccountRef) -> bool {
    list.accounts.iter().any(|s| &s.account == a)
}

fn ended_cleanly(
    kind: DriverKind,
    what: &str,
    out: Result<AppResult<AccountList>, impl std::fmt::Debug>,
) {
    let out = out.unwrap_or_else(|e| panic!("{kind:?} {what}: the read hung ({e:?})"));
    match out {
        Err(e) if matches!(e.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost) => {}
        other => panic!("{kind:?} {what}: {other:?}"),
    }
}

/// The plan's first case: the connection's own account is listed, and its detail reads.
#[tokio::test]
async fn users_through_the_browse_connection() {
    for (url, kind) in targets() {
        let fx = Fx::open(&url, kind).await;
        let ws = fx.workspace(None, None).await;
        let me = fx.me().await;
        let list = fx.list(&ws).await;
        assert!(listed(&list, &me), "{kind:?}: {me:?} not in the list");
        let d = fx.detail(&ws, &me).await;
        if fx.pg() {
            assert_eq!(d.database, fx.params.database, "{kind:?}");
        } else {
            // Accounts and their privileges are server-wide.
            assert_eq!(d.database, None, "{kind:?}");
        }
        assert_eq!(fx.mgr.users_reads_running(&ws), 0);
        // Nothing left in the way of the connection's other reads.
        fx.browse_id(&ws).await;
        fx.mgr.close_workspace(&ws).await.unwrap();
        fx.finish().await;
    }
}

/// Accounts are the server's whatever the database; the per-database part of a detail is
/// the one of the workspace's current database. PostgreSQL switches database
/// (`switch_database`): the list stays the server's, the privileges on objects follow.
/// MySQL and MariaDB do not switch (refused): their privileges are server-wide, the same
/// whatever database the workspace is on.
#[tokio::test]
async fn detail_follows_the_switched_database() {
    for (url, kind) in targets() {
        let mut fx = Fx::open(&url, kind).await;
        let d = fx.d();
        // Created first, dropped last: its grants go with the databases.
        let role = fx.name("_r");
        if fx.pg() {
            fx.undo(format!("DROP ROLE IF EXISTS {}", ident(d, &role)));
            fx.run(&format!("CREATE ROLE {} NOLOGIN", ident(d, &role)))
                .await;
        }
        let first = fx.database().await;
        let second = fx.database().await;
        if fx.pg() {
            for (db, table, privilege) in [(&first, "a", "SELECT"), (&second, "b", "INSERT")] {
                let s = fx.admin_on(db).await;
                for sql in [
                    format!("CREATE TABLE public.{table} (id int)"),
                    format!("GRANT {privilege} ON public.{table} TO {}", ident(d, &role)),
                ] {
                    s.execute(&sql).await.unwrap();
                }
                s.close().await.unwrap();
            }
            let r = acc(&role, None);
            let me = fx.me().await;
            let ws = fx.workspace(None, Some(&first)).await;
            assert!(listed(&fx.list(&ws).await, &r));
            let before = fx.detail(&ws, &r).await;
            assert_eq!(before.database.as_deref(), Some(first.as_str()));
            assert!(has(&before, PrivilegeScope::Table, "public.a", "SELECT"));
            assert!(!has(&before, PrivilegeScope::Table, "public.b", "INSERT"));

            let info = fx.mgr.switch_database(&ws, &second).await.unwrap();
            assert_eq!(info.database.as_deref(), Some(second.as_str()));
            // The list is the server's: the same accounts from the other database.
            let list = fx.list(&ws).await;
            assert!(listed(&list, &r) && listed(&list, &me), "{kind:?}");
            let after = fx.detail(&ws, &r).await;
            assert_eq!(after.database.as_deref(), Some(second.as_str()));
            assert!(has(&after, PrivilegeScope::Table, "public.b", "INSERT"));
            assert!(!has(&after, PrivilegeScope::Table, "public.a", "SELECT"));
            // Database privileges cover every database, from either one.
            for detail in [&before, &after] {
                for db in [&first, &second] {
                    assert!(
                        detail
                            .privileges
                            .iter()
                            .any(|p| p.scope == PrivilegeScope::Database
                                && p.object.as_deref() == Some(db.as_str())),
                        "{db} missing"
                    );
                }
            }
            fx.mgr.close_workspace(&ws).await.unwrap();
        } else {
            let user = fx.name("");
            let u = fx.login(&user).await;
            fx.run(&format!("CREATE TABLE {}.t (id INT)", ident(d, &second)))
                .await;
            for sql in [
                format!(
                    "GRANT SELECT ON {}.* TO {}@'%'",
                    ident(d, &first),
                    lit(d, &user)
                ),
                format!(
                    "GRANT INSERT ON {}.t TO {}@'%'",
                    ident(d, &second),
                    lit(d, &user)
                ),
            ] {
                fx.run(&sql).await;
            }
            let table = format!("{second}.t");
            let check = |detail: &AccountDetail| {
                assert_eq!(detail.database, None, "{kind:?}");
                assert!(
                    has(detail, PrivilegeScope::Database, &first, "SELECT"),
                    "{kind:?}"
                );
                assert!(
                    has(detail, PrivilegeScope::Table, &table, "INSERT"),
                    "{kind:?}"
                );
            };
            let mut seen = Vec::new();
            for db in [&first, &second] {
                let ws = fx.workspace(None, Some(db)).await;
                let e = fx.mgr.switch_database(&ws, &second).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::Invalid, "{kind:?}");
                assert!(listed(&fx.list(&ws).await, &u), "{kind:?}");
                let detail = fx.detail(&ws, &u).await;
                check(&detail);
                seen.push(detail);
                fx.mgr.close_workspace(&ws).await.unwrap();
            }
            assert_eq!(
                seen[0], seen[1],
                "{kind:?}: depends on the workspace's database"
            );
        }
        fx.finish().await;
    }
}

/// An account without any administrative right gets a list and a detail; what it cannot
/// read comes back as the driver's limitations, exactly as the driver reads them; errors
/// keep their kinds.
#[tokio::test]
async fn unprivileged_accounts_read_through_the_manager() {
    for (url, kind) in targets() {
        let mut fx = Fx::open(&url, kind).await;
        let d = fx.d();
        let name = fx.name("_low");
        let low = fx.login(&name).await;
        let me = fx.me().await;
        if fx.pg() {
            // PostgreSQL lets every role read `pg_roles` (never `pg_authid`): a full list.
            let ws = fx.workspace(Some(&name), None).await;
            let list = fx.list(&ws).await;
            assert!(listed(&list, &low) && listed(&list, &me));
            assert!(list.limitations.is_empty());
            let detail = fx.detail(&ws, &low).await;
            assert!(detail.limitations.is_empty());
            fx.mgr.close_workspace(&ws).await.unwrap();

            // A database whose administrator closed the catalogs (only there).
            let db = fx.database().await;
            let s = fx.admin_on(&db).await;
            for catalog in ["pg_roles", "pg_auth_members", "pg_proc"] {
                s.execute(&format!(
                    "REVOKE SELECT ON pg_catalog.{catalog} FROM PUBLIC"
                ))
                .await
                .unwrap();
            }
            s.close().await.unwrap();
            let direct = fx.session_of(&name, Some(&db)).await;
            let ws = fx.workspace(Some(&name), Some(&db)).await;
            let list = fx.list(&ws).await;
            assert_eq!(list, list_accounts(direct.as_ref()).await.unwrap());
            assert_eq!(list.limitations, [Limitation::OwnAccountOnly]);
            let detail = fx.detail(&ws, &low).await;
            assert_eq!(detail, account_detail(direct.as_ref(), &low).await.unwrap());
            assert_eq!(
                detail.limitations,
                [
                    Limitation::OwnAccountOnly,
                    Limitation::RolesHidden,
                    Limitation::RoutinesHidden
                ]
            );
            let e = fx.mgr.user_detail(&ws, &me).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound);
            direct.close().await.unwrap();
            fx.mgr.close_workspace(&ws).await.unwrap();
        } else {
            // Without `SELECT` on `mysql.*`: its own account only, with the note.
            let direct = fx.session_of(&name, None).await;
            let ws = fx.workspace(Some(&name), Some("")).await;
            let list = fx.list(&ws).await;
            assert_eq!(
                list,
                list_accounts(direct.as_ref()).await.unwrap(),
                "{kind:?}"
            );
            assert!(listed(&list, &low), "{kind:?}");
            assert!(
                list.limitations.contains(&Limitation::OwnAccountOnly),
                "{kind:?}"
            );
            let detail = fx.detail(&ws, &low).await;
            assert_eq!(
                detail,
                account_detail(direct.as_ref(), &low).await.unwrap(),
                "{kind:?}"
            );
            assert!(
                detail.limitations.contains(&Limitation::OwnAccountOnly),
                "{kind:?}"
            );
            let e = fx.mgr.user_detail(&ws, &me).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound, "{kind:?}");
            direct.close().await.unwrap();
            fx.mgr.close_workspace(&ws).await.unwrap();
            if kind == DriverKind::MariaDb {
                // A MariaDB role: its global privileges are not shown, and it says so.
                let role = fx.name("_r");
                fx.undo(format!("DROP ROLE IF EXISTS {}", lit(d, &role)));
                fx.run(&format!("CREATE ROLE {}", lit(d, &role))).await;
                let ws = fx.workspace(None, None).await;
                let r = acc(&role, None);
                let detail = fx.detail(&ws, &r).await;
                assert_eq!(detail.kind, AccountKind::Role);
                assert!(
                    detail
                        .limitations
                        .contains(&Limitation::GlobalPrivilegesHidden),
                    "{:?}",
                    detail.limitations
                );
                assert_eq!(detail, account_detail(fx.admin.as_ref(), &r).await.unwrap());
                fx.mgr.close_workspace(&ws).await.unwrap();
            }
        }
        fx.finish().await;
    }
}

/// An account from the interface reaches SQL only as a bound parameter: odd names are
/// looked up (and found when they exist), impossible ones are refused before anything is
/// sent; no error repeats them.
#[tokio::test]
async fn odd_accounts_are_bound_or_refused() {
    for (url, kind) in targets() {
        let mut fx = Fx::open(&url, kind).await;
        // A real account with an odd name: listed and read back as it is.
        // PostgreSQL: quotes, `%`, a newline; MySQL and MariaDB: an apostrophe, a space, `%`.
        let odd = fx.name(if fx.pg() { "' %\n\"" } else { "' %" });
        let created = fx.login(&odd).await;
        let ws = fx.workspace(None, None).await;
        assert!(listed(&fx.list(&ws).await, &created), "{kind:?}");
        fx.detail(&ws, &created).await;

        let host = (!fx.pg()).then_some("%");
        for name in [
            "a'b",
            "a\"b",
            "%",
            "_",
            "a\nb",
            "x'; DROP USER root; --",
            "$1",
            "a\\'b",
            "ab\u{202e}cd",
        ] {
            let e = fx.mgr.user_detail(&ws, &acc(name, host)).await.unwrap_err();
            assert_eq!(e.kind, ErrorKind::NotFound, "{kind:?} {name:?}: {e:?}");
            assert!(!e.message.contains(name) && e.message.len() < 200, "{e:?}");
        }
        let huge = "x".repeat(1 << 20);
        for (a, text) in [
            (acc("a\0b", host), ACCOUNT_NUL),
            (acc("a", Some("local\0host")), ACCOUNT_NUL),
            (acc(&huge, host), ACCOUNT_TOO_LONG),
            (acc("a", Some(&huge)), ACCOUNT_TOO_LONG),
        ] {
            let e = fx.mgr.user_detail(&ws, &a).await.unwrap_err();
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, text),
                "{kind:?}"
            );
        }
        // The connection was never disturbed.
        assert!(listed(&fx.list(&ws).await, &created), "{kind:?}");
        fx.mgr.close_workspace(&ws).await.unwrap();
        fx.finish().await;
    }
}

/// The #498 finding at the manager's level: a users read waits for the user's commit in
/// progress on the same connection, and `users_cancel` stops the read without touching the
/// commit (no session-wide cancel): the commit is applied.
#[tokio::test]
async fn a_users_cancel_never_reaches_the_commit_it_waits_behind() {
    for (url, kind) in targets() {
        let mut fx = Fx::open(&url, kind).await;
        let d = fx.d();
        let (schema, table) = if fx.pg() {
            let schema = format!("t_{}", fx.tag);
            fx.undo(format!(
                "DROP SCHEMA IF EXISTS {} CASCADE",
                ident(d, &schema)
            ));
            fx.run(&format!("CREATE SCHEMA {}", ident(d, &schema)))
                .await;
            (schema, format!("lk_{}", fx.tag))
        } else {
            (fx.database().await, format!("lk_{}", fx.tag))
        };
        let t = format!("{}.{}", ident(d, &schema), ident(d, &table));
        fx.run(&format!("CREATE TABLE {t} (id int PRIMARY KEY, v int)"))
            .await;
        fx.run(&format!("INSERT INTO {t} VALUES (1, 1)")).await;
        let ws = fx.workspace(None, None).await;
        let obj = ObjectRef {
            schema: Some(schema.clone()),
            name: table.clone(),
        };
        let browse = fx.browse_id(&ws).await;
        // Someone else holds row 1: the commit waits for it, holding the connection.
        fx.run(if fx.pg() {
            "BEGIN"
        } else {
            "START TRANSACTION"
        })
        .await;
        fx.run(&format!("UPDATE {t} SET v = 10 WHERE id = 1")).await;
        let commit = tokio::spawn({
            let (mgr, ws, obj) = (fx.mgr.clone(), ws.clone(), obj.clone());
            async move {
                let change = RowChange::Update {
                    key: RowKey(vec![("id".into(), CellValue::Int(1))]),
                    set: vec![("v".into(), EditValue::Text("99".into()))],
                };
                mgr.changes_apply(&ws, &obj, &[change], false).await
            }
        });
        fx.until_busy(&browse, true).await;

        let list = tokio::spawn({
            let (mgr, ws) = (fx.mgr.clone(), ws.clone());
            async move { mgr.users_list(&ws).await }
        });
        fx.until_queued(&ws).await;
        let cancel = tokio::spawn({
            let (mgr, ws) = (fx.mgr.clone(), ws.clone());
            async move { mgr.users_cancel(&ws).await }
        });
        // Long enough for the cancel to be requested; the read cannot end before the commit.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !list.is_finished(),
            "{kind:?}: the read must wait for the commit"
        );
        fx.run("ROLLBACK").await;

        let applied = tokio::time::timeout(WAIT, commit)
            .await
            .expect("the commit must end")
            .unwrap()
            .unwrap();
        assert!(applied.applied, "{kind:?}: {:?}", applied.error);
        let e = tokio::time::timeout(WAIT, list)
            .await
            .expect("the read must end")
            .unwrap()
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::Cancelled, "{kind:?}: {e:?}");
        tokio::time::timeout(WAIT, cancel)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            fx.scalar(&format!("SELECT v FROM {t} WHERE id = 1")).await,
            "99"
        );
        // The next read is not cancelled.
        assert!(!fx.list(&ws).await.accounts.is_empty());
        fx.mgr.close_workspace(&ws).await.unwrap();
        fx.finish().await;
    }
}

/// A browse connection killed on the server: the read is run once more on a rebuilt one.
#[tokio::test]
async fn a_lost_browse_connection_is_read_again_once() {
    for (url, kind) in targets() {
        let fx = Fx::open(&url, kind).await;
        let ws = fx.workspace(None, None).await;
        let me = fx.me().await;
        let before = fx.browse_id(&ws).await;
        fx.run(&if fx.pg() {
            format!("SELECT pg_terminate_backend({before})")
        } else {
            format!("KILL {before}")
        })
        .await;
        assert!(listed(&fx.list(&ws).await, &me), "{kind:?}");
        assert_ne!(fx.browse_id(&ws).await, before, "{kind:?}: not rebuilt");
        fx.mgr.close_workspace(&ws).await.unwrap();
        fx.finish().await;
    }
}

/// A read waiting for the connection when the workspace is reconnected in place, or
/// closed: it ends with `Cancelled` or `ConnectionLost`, never with an answer of the old
/// connection, never hangs; after the reconnect the workspace reads again.
#[tokio::test]
async fn closing_or_reconnecting_ends_a_read_in_flight() {
    for (url, kind) in targets() {
        let fx = Fx::open(&url, kind).await;
        let ws = fx.workspace(None, None).await;
        for close in [false, true] {
            // Something long holds the browse connection (a page, a count…).
            let id = fx.browse_id(&ws).await;
            let sleep = if fx.pg() { "pg_sleep(20)" } else { "SLEEP(20)" };
            let hold = tokio::spawn({
                let browse = fx.mgr.browse(&ws).await.unwrap();
                let stmt = Statement {
                    sql: format!("SELECT {sleep}"),
                    params: vec![],
                };
                async move {
                    let _ = browse
                        .query_cancellable(&stmt, &StatementCancel::default())
                        .await;
                }
            });
            fx.until_busy(&id, false).await;
            let list = tokio::spawn({
                let (mgr, ws) = (fx.mgr.clone(), ws.clone());
                async move { mgr.users_list(&ws).await }
            });
            fx.until_queued(&ws).await;
            if close {
                fx.mgr.close_workspace(&ws).await.unwrap();
                ended_cleanly(
                    kind,
                    "close",
                    tokio::time::timeout(WAIT, list).await.map(|r| r.unwrap()),
                );
                let e = fx.mgr.users_list(&ws).await.unwrap_err();
                assert_eq!(e.kind, ErrorKind::NotFound);
                assert!(!e.message.contains(USERS_CONNECTION_CHANGED));
            } else {
                fx.mgr.reconnect_workspace(&ws).await.unwrap();
                ended_cleanly(
                    kind,
                    "reconnect",
                    tokio::time::timeout(WAIT, list).await.map(|r| r.unwrap()),
                );
                assert!(!fx.list(&ws).await.accounts.is_empty(), "{kind:?}");
            }
            let _ = tokio::time::timeout(WAIT, hold).await;
        }
        fx.finish().await;
    }
}
