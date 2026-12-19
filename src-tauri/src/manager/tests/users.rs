//! Users and privileges on the browse connection (user management étape 1, Task 4):
//! `users_list`, `user_detail` and `users_cancel` on stub sessions (no server needed). The
//! same on PostgreSQL, MySQL and MariaDB: `tests/manager_users.rs`.

use std::sync::atomic::AtomicUsize;

use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::driver::DocumentSession;
use crate::driver::keyvalue::KeyValueSession;
use crate::driver::query::SqlParam;
use crate::driver::tls::SslConfig;
use crate::secrets::MemorySecretStore;
use crate::store::EnvTag;
use crate::value::CellValue;

const WAIT: Duration = Duration::from_secs(10);

/// The statement cancel of the fake: counts, and stops a held statement.
#[derive(Default)]
struct Interrupt {
    sent: AtomicUsize,
    wake: Notify,
}

#[async_trait::async_trait]
impl Canceller for Interrupt {
    async fn cancel(&self) -> AppResult<()> {
        self.sent.fetch_add(1, SeqCst);
        self.wake.notify_one();
        Ok(())
    }
}

/// The session's own canceller: must never be used by a users read.
#[derive(Default)]
struct SessionCancel(AtomicUsize);

#[async_trait::async_trait]
impl Canceller for SessionCancel {
    async fn cancel(&self) -> AppResult<()> {
        self.0.fetch_add(1, SeqCst);
        Ok(())
    }
}

/// A browse connection that answers the PostgreSQL account statements like a server
/// with the roles of `roles` (name, can log in), and records everything it is sent.
struct UsersFake {
    dialect: Dialect,
    roles: Vec<(&'static str, bool)>,
    /// Every statement that reached the connection.
    sent: Mutex<Vec<Statement>>,
    /// Statements that got the connection (their cancel was armed).
    started: AtomicUsize,
    /// Calls of anything but `query_cancellable`, `dialect`, `server_version`.
    other: AtomicUsize,
    interrupt: Arc<Interrupt>,
    session_cancel: Arc<SessionCancel>,
    /// A commit ahead: a statement takes the connection once a permit is added.
    gate: Option<Arc<Semaphore>>,
    /// The first statement holds the connection until a permit is added or it is
    /// interrupted.
    hold: Option<Arc<Semaphore>>,
    /// Every statement fails with this.
    fail: Option<ErrorKind>,
}

impl UsersFake {
    fn new(dialect: Dialect) -> Self {
        UsersFake {
            dialect,
            roles: vec![("alice", true), ("readers", false)],
            sent: Mutex::new(Vec::new()),
            started: AtomicUsize::new(0),
            other: AtomicUsize::new(0),
            interrupt: Arc::default(),
            session_cancel: Arc::default(),
            gate: None,
            hold: None,
            fail: None,
        }
    }

    fn sent(&self) -> Vec<Statement> {
        self.sent.lock().unwrap().clone()
    }

    fn touched(&self) -> bool {
        !self.sent().is_empty() || self.other.load(SeqCst) > 0
    }

    fn refuse<T>(&self) -> AppResult<T> {
        self.other.fetch_add(1, SeqCst);
        Err(AppError::new(ErrorKind::Invalid, "stub"))
    }

    fn answer(&self, stmt: &Statement) -> AppResult<ResultSet> {
        if let Some(kind) = self.fail {
            return Err(AppError::new(kind, "stub failure"));
        }
        let text = |s: &str| CellValue::Text(s.to_string());
        let param = |i: usize| match stmt.params.get(i) {
            Some(SqlParam::Text(s)) => s.clone(),
            _ => String::new(),
        };
        let sql = &stmt.sql;
        let rows = if sql.contains("has_table_privilege") {
            vec![vec![
                text("alice"),
                text("shop"),
                CellValue::Bool(true),
                CellValue::Bool(true),
                CellValue::Bool(true),
            ]]
        } else if sql.contains("r.oid > CAST") && param(0) == "0" {
            self.roles
                .iter()
                .enumerate()
                .map(|(i, (name, login))| {
                    vec![
                        text(&(10 + i).to_string()),
                        text(name),
                        CellValue::Bool(*login),
                    ]
                })
                .collect()
        } else if sql.contains("COLLATE") {
            self.roles
                .iter()
                .enumerate()
                .filter(|(_, (name, _))| *name == param(0))
                .map(|(i, (name, login))| {
                    let mut row = vec![text(&(10 + i).to_string()), text(name)];
                    row.extend(
                        [false, true, false, false, *login, false, false].map(CellValue::Bool),
                    );
                    row.extend([CellValue::Int(-1), CellValue::Null]);
                    row
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(ResultSet {
            columns: Vec::new(),
            rows,
            truncated: false,
        })
    }
}

#[async_trait::async_trait]
impl SessionBase for UsersFake {
    fn server_version(&self) -> String {
        "16.4".into()
    }
    async fn list_schemas(&self) -> AppResult<Vec<String>> {
        self.refuse()
    }
    async fn list_objects(&self, _: Option<&str>) -> AppResult<Vec<driver::DbObject>> {
        self.refuse()
    }
    async fn count_rows(&self, _: &ObjectRef, _: u64) -> AppResult<RowCount> {
        self.refuse()
    }
    fn canceller(&self) -> Arc<dyn Canceller> {
        self.session_cancel.clone()
    }
    async fn close(&self) -> AppResult<()> {
        self.refuse()
    }
    async fn catalog(&self, _: Option<&str>) -> AppResult<Catalog> {
        self.refuse()
    }
    async fn list_databases(&self) -> AppResult<Vec<String>> {
        self.refuse()
    }
}

#[async_trait::async_trait]
impl Session for UsersFake {
    fn dialect(&self) -> Dialect {
        self.dialect
    }
    async fn query(&self, _: &Statement) -> AppResult<ResultSet> {
        self.refuse()
    }
    async fn query_full(&self, _: &Statement) -> AppResult<ResultSet> {
        self.refuse()
    }
    async fn query_cancellable(
        &self,
        stmt: &Statement,
        cancel: &StatementCancel,
    ) -> AppResult<ResultSet> {
        self.sent.lock().unwrap().push(stmt.clone());
        if let Some(gate) = &self.gate {
            gate.acquire().await.unwrap().forget();
        }
        cancel.arm(self.interrupt.clone())?;
        let first = self.started.fetch_add(1, SeqCst) == 0;
        let out = match &self.hold {
            Some(hold) if first => tokio::select! {
                permit = hold.acquire() => {
                    permit.unwrap().forget();
                    self.answer(stmt)
                }
                _ = self.interrupt.wake.notified() => {
                    Err(AppError::new(ErrorKind::Cancelled, "query cancelled"))
                }
            },
            _ => self.answer(stmt),
        };
        cancel.disarm().await;
        out
    }
    async fn apply(&self, _: &[Statement], _: &[bool]) -> AppResult<ApplyOutcome> {
        self.refuse()
    }
    async fn table_info(&self, _: &ObjectRef) -> AppResult<TableInfo> {
        self.refuse()
    }
    async fn table_ddl(&self, _: &ObjectRef) -> AppResult<String> {
        self.refuse()
    }
    async fn execute(&self, _: &str) -> AppResult<StatementOutcome> {
        self.refuse()
    }
    async fn list_routines(&self, _: Option<&str>) -> AppResult<Vec<DbRoutine>> {
        self.refuse()
    }
}

impl DocumentSession for UsersFake {}
impl KeyValueSession for UsersFake {}

fn manager(dir: &tempfile::TempDir) -> Arc<SessionManager> {
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    Arc::new(
        SessionManager::new(
            Arc::new(store),
            Arc::new(MemorySecretStore::new()),
            known_hosts,
        )
        .with_ssh_config(SshConfigFile::default()),
    )
}

/// A config whose server refuses every connection (port 1): a rebuild fails at once.
fn config(kind: DriverKind) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: "users".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: "127.0.0.1".into(),
        port: 1,
        user: "u".into(),
        database: None,
        sqlite_path: None,
        password_mode: PasswordMode::None,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

fn insert(mgr: &SessionManager, id: &str, kind: DriverKind, browse: AnySession) {
    mgr.state().workspaces.insert(
        id.into(),
        Workspace {
            config: config(kind),
            held_password: None,
            held_ssh_secret: None,
            tunnel: Default::default(),
            browse,
            browse_tunnel: None,
            browse_lost: false,
            sql_sessions: Vec::new(),
            table_info: HashMap::new(),
            table_info_gen: 0,
            applying: None,
            reconnecting: false,
            switching: false,
            database_epoch: 0,
            counts: Counts::default(),
            pages: Counts::default(),
            database: None,
            opened_database: None,
            traffic: Default::default(),
            measured: false,
            rate: Default::default(),
            tls: Default::default(),
        },
    );
}

/// A workspace of `kind` on `fake` as its SQL browse connection.
fn workspace(mgr: &SessionManager, id: &str, kind: DriverKind, fake: &Arc<UsersFake>) {
    insert(mgr, id, kind, AnySession::Sql(fake.clone()));
}

fn acc(name: &str, host: Option<&str>) -> AccountRef {
    AccountRef {
        name: name.into(),
        host: host.map(Into::into),
    }
}

async fn until(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !done() {
            tokio::time::sleep(POLL).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

#[tokio::test]
async fn users_on_sqlite_are_not_supported() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.db");
    rusqlite::Connection::open(&path).unwrap();
    let mgr = manager(&dir);
    let mut c = config(DriverKind::Sqlite);
    c.sqlite_path = Some(path.to_string_lossy().into_owned());
    let saved = mgr.save_connection(c, None, None).await.unwrap();
    let ws = mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id;
    let e = mgr.users_list(&ws).await.unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, accounts::NO_USERS)
    );
    let e = mgr.user_detail(&ws, &acc("main", None)).await.unwrap_err();
    assert_eq!(
        (e.kind, e.message.as_str()),
        (ErrorKind::Invalid, accounts::NO_USERS)
    );
    assert_eq!(mgr.users_reads_running(&ws), 0);
    mgr.close_workspace(&ws).await.unwrap();
}

/// The allowlist, decided from the workspace's engine before its connection is used:
/// the browse connection is marked lost, so any use of it would try to rebuild it.
#[tokio::test]
async fn users_are_refused_by_engine_before_the_connection_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let all = [
        DriverKind::Postgres,
        DriverKind::MySql,
        DriverKind::MariaDb,
        DriverKind::Sqlite,
        DriverKind::SqlServer,
        DriverKind::ClickHouse,
        DriverKind::MongoDb,
        DriverKind::Redis,
    ];
    for kind in all {
        // A new engine fails to compile here until it is placed on one side.
        let refused = match kind {
            DriverKind::Postgres
            | DriverKind::MySql
            | DriverKind::MariaDb
            | DriverKind::SqlServer => None,
            DriverKind::Sqlite => Some(accounts::NO_USERS),
            DriverKind::ClickHouse
            | DriverKind::MongoDb
            | DriverKind::Redis => Some(USERS_NOT_SUPPORTED),
        };
        let Some(text) = refused else {
            continue;
        };
        let fake = Arc::new(UsersFake::new(Dialect::Postgres));
        // Documents and keys have no SQL browse connection at all.
        let browse = match kind {
            DriverKind::MongoDb => AnySession::Documents(fake.clone()),
            DriverKind::Redis => AnySession::KeyValue(fake.clone()),
            _ => AnySession::Sql(fake.clone()),
        };
        let id = format!("{kind:?}");
        insert(&mgr, &id, kind, browse);
        mgr.state().workspaces.get_mut(&id).unwrap().browse_lost = true;
        let e = mgr.users_list(&id).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, text),
            "{kind:?}"
        );
        // Refused first, whatever the account.
        let e = mgr.user_detail(&id, &acc("a\0", None)).await.unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, text),
            "{kind:?}"
        );
        assert!(!fake.touched(), "{kind:?}");
        assert!(mgr.state().workspaces[&id].browse_lost, "{kind:?}: rebuilt");
    }
    // An engine that is read, on a connection without SQL: refused, no panic.
    let fake = Arc::new(UsersFake::new(Dialect::Postgres));
    insert(
        &mgr,
        "docs",
        DriverKind::Postgres,
        AnySession::Documents(fake.clone()),
    );
    assert_eq!(
        mgr.users_list("docs").await.unwrap_err().kind,
        ErrorKind::Invalid
    );
    assert!(!fake.touched());
    // And on a SQL connection it reads.
    let fake = Arc::new(UsersFake::new(Dialect::Postgres));
    workspace(&mgr, "pg", DriverKind::Postgres, &fake);
    assert_eq!(mgr.users_list("pg").await.unwrap().accounts.len(), 2);
    let e = mgr.users_list("nope").await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert_eq!(
        mgr.users_cancel("nope").await.unwrap_err().kind,
        ErrorKind::NotFound
    );
}

#[tokio::test]
async fn impossible_accounts_are_refused_before_the_connection_is_used() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let fake = Arc::new(UsersFake::new(Dialect::Postgres));
    workspace(&mgr, "w", DriverKind::Postgres, &fake);
    let huge = "x".repeat(1 << 20);
    let long = "é".repeat(MAX_ACCOUNT_CHARS + 1);
    let cases = [
        (acc("al\0ice", None), ACCOUNT_NUL),
        (acc("alice", Some("lo\0calhost")), ACCOUNT_NUL),
        (acc(&huge, None), ACCOUNT_TOO_LONG),
        (acc("alice", Some(&huge)), ACCOUNT_TOO_LONG),
        (acc(&long, None), ACCOUNT_TOO_LONG),
        (acc("a", Some(&long)), ACCOUNT_TOO_LONG),
    ];
    for (a, text) in &cases {
        let e = mgr.user_detail("w", a).await.unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), (ErrorKind::Invalid, *text));
    }
    assert!(!fake.touched());
    // At the limit: passed on, as a parameter (no such role here).
    let at_limit = "é".repeat(MAX_ACCOUNT_CHARS);
    let e = mgr
        .user_detail("w", &acc(&at_limit, None))
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound);
    assert!(!e.message.contains('é'));
    assert!(
        fake.sent()
            .iter()
            .any(|s| s.params.contains(&SqlParam::Text(at_limit.clone())))
    );
}

/// Review focus of the plan: nothing but the statements of `ALL_SQL` reaches the
/// connection, and an account only as a bound parameter.
#[tokio::test]
async fn users_reads_send_only_the_account_catalog_statements() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let fake = Arc::new(UsersFake::new(Dialect::Postgres));
    workspace(&mgr, "w", DriverKind::Postgres, &fake);

    let list = mgr.users_list("w").await.unwrap();
    let names: Vec<&str> = list
        .accounts
        .iter()
        .map(|a| a.account.name.as_str())
        .collect();
    assert_eq!(names, ["alice", "readers"]);
    let d = mgr.user_detail("w", &acc("alice", None)).await.unwrap();
    assert_eq!(d.account, acc("alice", None));
    assert_eq!(d.database.as_deref(), Some("shop"));

    let odd = [
        "a'b",
        "a\"b",
        "%",
        "_",
        "a\nb\r\tc",
        "x'; DROP ROLE alice; --",
        "$1",
        "a\\'b",
        "ab\u{202e}cd",
    ];
    for name in odd {
        let e = mgr.user_detail("w", &acc(name, None)).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{name:?}");
        assert!(!e.message.contains(name) && e.message.len() < 100, "{e:?}");
        let e = mgr
            .user_detail("w", &acc("alice", Some(name)))
            .await
            .unwrap_err();
        assert_eq!(e.kind, ErrorKind::NotFound, "{name:?}");
        assert!(!e.message.contains(name), "{e:?}");
    }
    let sent = fake.sent();
    assert!(sent.len() > 10);
    // Constants only: nothing of an account can be in the text.
    for stmt in &sent {
        assert!(
            accounts::postgres::ALL_SQL.contains(&stmt.sql.as_str()),
            "{}",
            stmt.sql
        );
    }
    for name in odd {
        let bound = SqlParam::Text(name.to_string());
        assert!(
            sent.iter().any(|s| s.params.contains(&bound)),
            "{name:?} never bound"
        );
    }
    assert_eq!(fake.other.load(SeqCst), 0, "only query_cancellable is used");
    assert_eq!(fake.session_cancel.0.load(SeqCst), 0);

    // MySQL and MariaDB: the statements of their own list.
    let my = Arc::new(UsersFake::new(Dialect::MySql));
    workspace(&mgr, "my", DriverKind::MariaDb, &my);
    let _ = mgr.users_list("my").await;
    let _ = mgr.user_detail("my", &acc("x'@'%", Some("%"))).await;
    let sent = my.sent();
    assert!(!sent.is_empty());
    for stmt in &sent {
        assert!(
            accounts::mysql::ALL_SQL.contains(&stmt.sql.as_str()),
            "{}",
            stmt.sql
        );
    }
    assert_eq!(my.other.load(SeqCst), 0);
}

/// `AccountReads` passes on the listed reads of its engine and nothing else.
#[tokio::test]
async fn account_reads_pass_on_only_the_listed_reads() {
    let fake = Arc::new(UsersFake::new(Dialect::Postgres));
    let reads = AccountReads {
        browse: fake.clone(),
        read: Arc::default(),
    };
    let stmt = |sql: &str| Statement {
        sql: sql.into(),
        params: Vec::new(),
    };
    let listed = accounts::postgres::ALL_SQL[0];
    let refused = [
        "SELECT 1".to_string(),
        "DROP ROLE alice".to_string(),
        format!("{listed} "),
        format!("{listed}; DROP ROLE alice"),
        accounts::mysql::ALL_SQL[0].to_string(),
    ];
    for sql in &refused {
        let cancel = StatementCancel::default();
        let e = reads
            .query_cancellable(&stmt(sql), &cancel)
            .await
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::Invalid, "not a read of the account catalogs")
        );
        assert_eq!(
            reads.query(&stmt(sql)).await.unwrap_err().kind,
            ErrorKind::Invalid
        );
    }
    let obj = ObjectRef {
        schema: None,
        name: "t".into(),
    };
    assert!(reads.query_full(&stmt(listed)).await.is_err());
    assert!(reads.apply(&[stmt(listed)], &[false]).await.is_err());
    assert!(reads.execute(listed).await.is_err());
    assert!(reads.table_info(&obj).await.is_err());
    assert!(reads.table_ddl(&obj).await.is_err());
    assert!(reads.list_routines(None).await.is_err());
    assert!(reads.list_schemas().await.is_err());
    assert!(reads.list_objects(None).await.is_err());
    assert!(reads.count_rows(&obj, 1).await.is_err());
    assert!(reads.catalog(None).await.is_err());
    assert!(reads.list_databases().await.is_err());
    assert!(reads.close().await.is_err());
    assert!(!fake.touched());
    // Its canceller is the read's: the session's is never reached.
    reads.canceller().cancel().await.unwrap();
    assert_eq!(fake.session_cancel.0.load(SeqCst), 0);
    // A listed read goes through, and after that cancel it does not start.
    let e = reads.query(&stmt(listed)).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert_eq!(fake.sent().len(), 1);
    assert_eq!(fake.started.load(SeqCst), 0);
    // The same statement on a MySQL connection is not one of its reads.
    let my = Arc::new(UsersFake::new(Dialect::MySql));
    let reads = AccountReads {
        browse: my.clone(),
        read: Arc::default(),
    };
    assert!(reads.query(&stmt(listed)).await.is_err());
    assert!(!my.touched());
    assert_eq!(reads.server_version(), "16.4");
    assert_eq!(reads.dialect(), Dialect::MySql);
}

#[tokio::test]
async fn users_cancel_interrupts_the_users_statement_only() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    // Nothing runs: nothing to do.
    let idle = Arc::new(UsersFake::new(Dialect::Postgres));
    workspace(&mgr, "idle", DriverKind::Postgres, &idle);
    mgr.users_cancel("idle").await.unwrap();

    let mut fake = UsersFake::new(Dialect::Postgres);
    let hold = Arc::new(Semaphore::new(0));
    fake.hold = Some(hold.clone());
    let fake = Arc::new(fake);
    workspace(&mgr, "w", DriverKind::Postgres, &fake);
    let list = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.users_list("w").await }
    });
    until("the statement to run", || fake.started.load(SeqCst) == 1).await;
    assert_eq!(mgr.users_reads_running("w"), 1);
    tokio::time::timeout(WAIT, mgr.users_cancel("w"))
        .await
        .unwrap()
        .unwrap();
    let e = tokio::time::timeout(WAIT, list)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert!(fake.interrupt.sent.load(SeqCst) >= 1);
    assert_eq!(
        fake.session_cancel.0.load(SeqCst),
        0,
        "the session's cancel hits everything"
    );
    assert_eq!(fake.started.load(SeqCst), 1, "nothing ran after the cancel");
    assert_eq!(mgr.users_reads_running("w"), 0);
    // The next read is not affected.
    hold.add_permits(1);
    assert_eq!(mgr.users_list("w").await.unwrap().accounts.len(), 2);
}

/// A statement still waiting for the connection (behind a commit) does not start, and
/// the commit is never interrupted.
#[tokio::test]
async fn users_cancel_behind_a_commit_keeps_the_statement_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let mut fake = UsersFake::new(Dialect::Postgres);
    let gate = Arc::new(Semaphore::new(0));
    fake.gate = Some(gate.clone());
    let fake = Arc::new(fake);
    workspace(&mgr, "w", DriverKind::Postgres, &fake);
    let detail = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.user_detail("w", &acc("alice", None)).await }
    });
    until("the statement to queue", || fake.sent().len() == 1).await;
    let cancel = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.users_cancel("w").await }
    });
    until("the cancel to be requested", || {
        mgr.users_reads
            .of("w")
            .iter()
            .all(|r| r.slot().cancel_requested)
    })
    .await;
    assert!(!cancel.is_finished(), "the read has not returned yet");
    // The commit ends: the statement gets the connection, and does not run.
    gate.add_permits(1);
    let e = tokio::time::timeout(WAIT, detail)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    tokio::time::timeout(WAIT, cancel)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(fake.started.load(SeqCst), 0);
    assert_eq!(fake.interrupt.sent.load(SeqCst), 0, "nothing to interrupt");
    assert_eq!(fake.session_cancel.0.load(SeqCst), 0);
}

/// #605: the cancel of a read still queued behind a long commit is not a failure: it is
/// recorded, and the read stops by itself once it gets the connection.
#[tokio::test(start_paused = true)]
async fn users_cancel_of_a_read_queued_behind_a_commit_is_ok_at_the_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let mut fake = UsersFake::new(Dialect::Postgres);
    let gate = Arc::new(Semaphore::new(0));
    fake.gate = Some(gate.clone());
    let fake = Arc::new(fake);
    workspace(&mgr, "w", DriverKind::Postgres, &fake);
    let list = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.users_list("w").await }
    });
    until("the statement to queue", || fake.sent().len() == 1).await;
    // The commit outlasts CANCEL_TIMEOUT.
    mgr.users_cancel("w")
        .await
        .expect("a queued read is not a failed cancel");
    assert_eq!(mgr.users_reads_running("w"), 1, "the read still waits");
    gate.add_permits(1);
    let e = list.await.unwrap().unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled);
    assert_eq!(fake.started.load(SeqCst), 0, "its statement never ran");
}

/// #605: the one retry after a lost connection answers only for the database and the
/// server the read started on.
#[tokio::test]
async fn the_retry_after_a_lost_connection_stays_on_its_database_and_target() {
    enum Move {
        Database,
        Target,
    }
    for moved in [Move::Database, Move::Target] {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut fake = UsersFake::new(Dialect::Postgres);
        let hold = Arc::new(Semaphore::new(0));
        fake.hold = Some(hold.clone());
        fake.fail = Some(ErrorKind::ConnectionLost);
        let fake = Arc::new(fake);
        workspace(&mgr, "w", DriverKind::Postgres, &fake);
        let list = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.users_list("w").await }
        });
        until("the statement to run", || fake.started.load(SeqCst) == 1).await;
        {
            let mut st = mgr.state();
            let ws = st.workspaces.get_mut("w").unwrap();
            match moved {
                Move::Database => {
                    ws.database = Some("other".into());
                    ws.database_epoch += 1;
                }
                Move::Target => ws.config.host = "db2.example.test".into(),
            }
        }
        // The first attempt fails as lost, still on the workspace's browse connection.
        hold.add_permits(1);
        let e = tokio::time::timeout(WAIT, list)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(
            (e.kind, e.message.as_str()),
            (ErrorKind::ConnectionLost, USERS_CONNECTION_CHANGED)
        );
        assert_eq!(fake.sent().len(), 1, "nothing was sent again");
    }
}

/// Closed, reconnected in place, switched: the answer of the old connection is not
/// returned, and the read does not move to the new one.
#[tokio::test]
async fn a_read_whose_connection_changed_is_not_returned() {
    enum Change {
        Swap,
        Close,
        Reconnect,
        CancelAndSwap,
    }
    for change in [
        Change::Swap,
        Change::Close,
        Change::Reconnect,
        Change::CancelAndSwap,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mgr = manager(&dir);
        let mut fake = UsersFake::new(Dialect::Postgres);
        let hold = Arc::new(Semaphore::new(0));
        fake.hold = Some(hold.clone());
        let fake = Arc::new(fake);
        workspace(&mgr, "w", DriverKind::Postgres, &fake);
        let list = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.users_list("w").await }
        });
        until("the statement to run", || fake.started.load(SeqCst) == 1).await;
        let fresh = Arc::new(UsersFake::new(Dialect::Postgres));
        match change {
            Change::Swap | Change::CancelAndSwap => {
                mgr.state().workspaces.get_mut("w").unwrap().browse =
                    AnySession::Sql(fresh.clone());
            }
            Change::Close => {
                mgr.state().workspaces.remove("w");
            }
            Change::Reconnect => {
                mgr.state().workspaces.get_mut("w").unwrap().reconnecting = true;
            }
        }
        let expected = if let Change::CancelAndSwap = change {
            fake.interrupt.cancel().await.unwrap();
            (ErrorKind::Cancelled, "query cancelled")
        } else {
            hold.add_permits(1);
            (ErrorKind::ConnectionLost, USERS_CONNECTION_CHANGED)
        };
        let e = tokio::time::timeout(WAIT, list)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!((e.kind, e.message.as_str()), expected);
        assert!(!fresh.touched(), "not read again on the new connection");
    }
}

/// A lost connection that is still the workspace's: marked lost and rebuilt (the
/// rebuild fails here: nothing listens), and the read is not run on the lost one again.
#[tokio::test]
async fn a_lost_connection_is_marked_and_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = manager(&dir);
    let mut fake = UsersFake::new(Dialect::Postgres);
    fake.fail = Some(ErrorKind::ConnectionLost);
    let fake = Arc::new(fake);
    workspace(&mgr, "w", DriverKind::Postgres, &fake);
    let e = tokio::time::timeout(WAIT, mgr.users_list("w"))
        .await
        .unwrap()
        .unwrap_err();
    assert_ne!(
        e.kind,
        ErrorKind::ConnectionLost,
        "the rebuild was tried: {e:?}"
    );
    assert!(mgr.state().workspaces["w"].browse_lost);
    assert_eq!(fake.sent().len(), 1);
    // Any other error is the answer.
    let mut fake = UsersFake::new(Dialect::Postgres);
    fake.fail = Some(ErrorKind::Query);
    let fake = Arc::new(fake);
    workspace(&mgr, "q", DriverKind::Postgres, &fake);
    assert_eq!(
        mgr.users_list("q").await.unwrap_err().kind,
        ErrorKind::Query
    );
    assert!(!mgr.state().workspaces["q"].browse_lost);
}
