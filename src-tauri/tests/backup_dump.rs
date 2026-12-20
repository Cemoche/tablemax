//! The backup job (backup plan Task 7) against the test servers, with the pinned test tools
//! (`TABLEMAX_TEST_TOOLS_DIR`: pg_dump 16, mysqldump 8.0, mariadb-dump 10.11) as the only
//! tools. Each test creates its own account `tmx_bk_<n>` (the documented, deliberately
//! hostile fake password below) and database, fills it, backs it up through
//! `backup::job::start` into a temporary folder, and restores the file with the test
//! clients (`pg_restore`, `psql`, `mysql`, `mariadb`) into `tmx_bk_restore_<n>`, never with
//! the app's code. Everything is dropped at the end.

mod common;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{CountingSecrets, params_from_url};
use tablemax_lib::backup::job::start;
use tablemax_lib::backup::tools::ToolRegistry;
use tablemax_lib::backup::{BackupFormat, BackupRequest, BackupState, Platform, ScanEnv};
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::{SslConfig, SslMode, TlsState};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::{SecretKey, SecretKind, SecretStore};
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::transfer::{EventSink, TransferEvent};
use tokio::sync::mpsc;

const STAMP: &str = "20261220-101500";
/// Fake and documented (plan, Global Constraints): every character a password file or a
/// shell could mistreat.
const PASSWORD: &str = "p:a\\ss\"w'o#rd ;$x";

struct Fx {
    mgr: SessionManager,
    secrets: Arc<CountingSecrets>,
    state: BackupState,
    dir: tempfile::TempDir,
}

fn no_var(_: &str) -> Option<String> {
    None
}

async fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let run = dir.path().join("run");
    std::fs::create_dir_all(&run).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let state = BackupState::new(
        ToolRegistry::new(dir.path().join("backup-tools.json")),
        Some(run),
        ScanEnv {
            platform: Platform::current(),
            root,
            path_var: None,
            var: no_var,
        },
    );
    for folder in common::tool_folders() {
        state.add_folder(folder).await.unwrap();
    }
    let secrets = Arc::new(CountingSecrets::default());
    let mgr = SessionManager::new(
        Arc::new(ConnectionStore::open(&dir.path().join("app.db")).unwrap()),
        secrets.clone(),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    );
    std::fs::create_dir_all(dir.path().join("out")).unwrap();
    Fx {
        mgr,
        secrets,
        state,
        dir,
    }
}

impl Fx {
    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join("out").join(name)
    }

    fn out_files(&self) -> Vec<String> {
        names(&self.dir.path().join("out"))
    }

    fn no_cred_left(&self) {
        let creds: Vec<String> = names(self.state.run_dir().unwrap())
            .into_iter()
            .filter(|n| n.ends_with(".cred"))
            .collect();
        assert!(creds.is_empty(), "{creds:?}");
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn unique() -> String {
    format!("tmx_bk_{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

// ---------------------------------------------------------------------------------------
// Test clients
// ---------------------------------------------------------------------------------------

fn tool(family: usize, name: &str) -> PathBuf {
    common::tool_folders()[family].join(name)
}

/// Runs a test client with a clean environment plus `env`, `input` on stdin; panics with
/// its stderr when it fails. Returns stdout.
fn client(program: &Path, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> String {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("{}: {e}", program.display()));
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{} {args:?} failed: {}",
        program.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The admin side of a PostgreSQL test server.
struct Pg {
    host: String,
    port: String,
    user: String,
    password: String,
}

impl Pg {
    fn new(url: &str) -> Pg {
        let p = params_from_url(url, DriverKind::Postgres);
        Pg {
            host: p.host,
            port: p.port.to_string(),
            user: p.user,
            password: p.password.unwrap(),
        }
    }

    fn env(&self) -> Vec<(&str, &str)> {
        vec![("PGPASSWORD", self.password.as_str()), ("PGCLIENTENCODING", "UTF8"), ("PGCONNECT_TIMEOUT", "10")]
    }

    fn conn<'a>(&'a self, db: &'a str) -> Vec<&'a str> {
        vec!["-h", &self.host, "-p", &self.port, "-U", &self.user, "-d", db]
    }

    /// Runs SQL (stdin) as the admin in `db`.
    fn sql(&self, db: &str, sql: &str) -> String {
        let mut args = vec!["-X", "-q", "-At", "-v", "ON_ERROR_STOP=1"];
        args.extend(self.conn(db));
        client(&tool(0, "psql"), &args, &self.env(), sql.as_bytes())
    }

    fn restore_custom(&self, db: &str, file: &Path) {
        let mut args = vec!["--no-owner", "--exit-on-error"];
        args.extend(self.conn(db));
        args.push(file.to_str().unwrap());
        client(&tool(0, "pg_restore"), &args, &self.env(), b"");
    }

    /// An account with the hostile password owning a new database filled by
    /// [`PG_FILL`]; dropped (with the restore database) when the guard goes.
    fn account(&self, extra: &str) -> PgAccount<'_> {
        let name = unique();
        let password = PASSWORD.replace('\'', "''");
        self.sql(
            "postgres",
            &format!("CREATE ROLE {name} LOGIN PASSWORD '{password}';\nCREATE DATABASE {name} OWNER {name};\nCREATE DATABASE {name}_restore;\n"),
        );
        let account = PgAccount { pg: self, name };
        self.sql(&account.name, &format!("SET ROLE {};\n{PG_FILL}\n{extra}", account.name));
        account
    }
}

struct PgAccount<'a> {
    pg: &'a Pg,
    name: String,
}

impl PgAccount<'_> {
    fn restore_db(&self) -> String {
        format!("{}_restore", self.name)
    }
}

impl Drop for PgAccount<'_> {
    fn drop(&mut self) {
        let n = &self.name;
        let _ = std::panic::catch_unwind(|| {
            self.pg.sql(
                "postgres",
                &format!("DROP DATABASE IF EXISTS {n} WITH (FORCE);\nDROP DATABASE IF EXISTS {n}_restore WITH (FORCE);\nDROP ROLE IF EXISTS {n};\n"),
            )
        });
    }
}

const PG_FILL: &str = r#"
CREATE TABLE items (id serial PRIMARY KEY, name text NOT NULL, data bytea, amount numeric(38,10));
INSERT INTO items (name, data, amount)
  SELECT 'row ' || g || ' 😀', decode(repeat('00ff', 500), 'hex'), g * 1.0000000001 FROM generate_series(1, 20000) g;
CREATE SEQUENCE counter;
SELECT setval('counter', 4242);
CREATE FUNCTION double_it(x int) RETURNS int LANGUAGE sql IMMUTABLE AS $$ SELECT x * 2 $$;
CREATE TABLE audit (n int);
CREATE FUNCTION audit_it() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN INSERT INTO audit VALUES (NEW.id); RETURN NEW; END $$;
CREATE TRIGGER items_audit AFTER INSERT ON items FOR EACH ROW EXECUTE FUNCTION audit_it();
CREATE VIEW item_names AS SELECT name FROM items;
CREATE SCHEMA a;
CREATE TABLE a.b (x int);
CREATE TABLE "a.b" (y int);
CREATE TABLE "x*" (z int);
CREATE TABLE xy (w int);
"#;

/// What a restored PostgreSQL copy must hold.
fn check_pg_copy(pg: &Pg, db: &str) {
    let got = pg.sql(
        db,
        "SELECT count(*), sum(length(data)), sum(amount) FROM items;\n\
         SELECT name FROM items WHERE id = 1;\n\
         SELECT last_value FROM counter;\n\
         SELECT double_it(21);\n\
         SELECT count(*) FROM pg_trigger WHERE tgname = 'items_audit';\n\
         SELECT count(*) FROM item_names;\n\
         INSERT INTO items (name) VALUES ('new');\n\
         SELECT count(*) FROM audit;\n",
    );
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(
        lines,
        [
            "20000|20000000|200010000.0200010000",
            "row 1 😀",
            "4242",
            "42",
            "1",
            "20000",
            "1",
        ],
        "{got}"
    );
}

/// The admin side of a MySQL or MariaDB test server.
struct My {
    host: String,
    port: String,
    password: String,
    user: String,
    mariadb: bool,
}

impl My {
    fn new(url: &str) -> My {
        let p = params_from_url(url, DriverKind::MySql);
        let mut my = My {
            host: p.host,
            port: p.port.to_string(),
            password: p.password.unwrap(),
            user: p.user,
            mariadb: false,
        };
        my.mariadb = my.sql("", "SELECT VERSION();").contains("MariaDB");
        my
    }

    fn sql(&self, db: &str, sql: &str) -> String {
        let program = if self.mariadb {
            tool(2, "mariadb")
        } else {
            tool(1, "mysql")
        };
        let mut args = vec![
            "--protocol=TCP",
            "-h",
            &self.host,
            "-P",
            &self.port,
            "-u",
            &self.user,
            "-N",
            "-B",
            "--default-character-set=utf8mb4",
        ];
        if !db.is_empty() {
            args.extend(["-D", db]);
        }
        client(&program, &args, &[("MYSQL_PWD", self.password.as_str())], sql.as_bytes())
    }

    fn fill(&self) -> String {
        let depth = if self.mariadb {
            "SET SESSION max_recursive_iterations = 1000000;"
        } else {
            "SET SESSION cte_max_recursion_depth = 1000000;"
        };
        MY_FILL.replace("@DEPTH@", depth)
    }

    fn account(&self, extra: &str) -> MyAccount<'_> {
        let name = unique();
        let password = PASSWORD.replace('\\', "\\\\").replace('\'', "\\'");
        self.sql(
            "",
            &format!(
                "CREATE DATABASE {name} CHARACTER SET utf8mb4;\n\
                 CREATE DATABASE {name}_restore CHARACTER SET utf8mb4;\n\
                 CREATE USER '{name}'@'%' IDENTIFIED BY '{password}';\n\
                 GRANT ALL ON {name}.* TO '{name}'@'%';\n\
                 GRANT SELECT, PROCESS ON *.* TO '{name}'@'%';\n"
            ),
        );
        let account = MyAccount { my: self, name };
        self.sql(&account.name, &format!("{}\n{extra}", self.fill()));
        account
    }

    /// The app's connection: MySQL 8.4 needs TLS for a `caching_sha2_password` account the
    /// server has not cached yet; MariaDB in clear text (`mariadb-dump` keeps `Require`
    /// only with a CA and the server's name, `backup::args`).
    fn ssl(&self) -> SslConfig {
        SslConfig {
            mode: if self.mariadb {
                SslMode::Disable
            } else {
                SslMode::Require
            },
            ..SslConfig::default()
        }
    }
}

struct MyAccount<'a> {
    my: &'a My,
    name: String,
}

impl MyAccount<'_> {
    fn restore_db(&self) -> String {
        format!("{}_restore", self.name)
    }
}

impl Drop for MyAccount<'_> {
    fn drop(&mut self) {
        let n = &self.name;
        let _ = std::panic::catch_unwind(|| {
            self.my.sql(
                "",
                &format!("DROP DATABASE IF EXISTS {n};\nDROP DATABASE IF EXISTS {n}_restore;\nDROP USER IF EXISTS '{n}'@'%';\n"),
            )
        });
    }
}

const MY_FILL: &str = r#"
@DEPTH@
CREATE TABLE items (id INT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(100) CHARACTER SET utf8mb4 NOT NULL,
  data BLOB, amount DECIMAL(38,10)) ENGINE=InnoDB;
INSERT INTO items (name, data, amount)
  SELECT CONCAT('row ', n, ' 😀'), UNHEX(REPEAT('00FF', 500)), n * 1.0000000001
  FROM (WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 20000) SELECT n FROM s) AS q;
CREATE TABLE audit (n INT) ENGINE=InnoDB;
CREATE PROCEDURE double_it(IN x INT, OUT y INT) SET y = x * 2;
CREATE TRIGGER items_audit AFTER INSERT ON items FOR EACH ROW INSERT INTO audit VALUES (NEW.id);
CREATE VIEW item_names AS SELECT name FROM items;
CREATE TABLE `-x` (v INT);
CREATE TABLE other (v INT);
"#;

fn check_my_copy(my: &My, db: &str) {
    let got = my.sql(
        db,
        "SELECT COUNT(*), SUM(LENGTH(data)), SUM(amount) FROM items;\n\
         SELECT name FROM items WHERE id = 1;\n\
         CALL double_it(21, @y);\n\
         SELECT @y;\n\
         SELECT COUNT(*) FROM item_names;\n\
         INSERT INTO items (name) VALUES ('new');\n\
         SELECT COUNT(*) FROM audit;\n",
    );
    let lines: Vec<&str> = got.lines().collect();
    assert_eq!(
        lines,
        ["20000\t20000000\t200010000.0200010000", "row 1 😀", "42", "20000", "1"],
        "{got}"
    );
}

// ---------------------------------------------------------------------------------------
// The app side
// ---------------------------------------------------------------------------------------

fn config(kind: DriverKind, host: &str, port: &str, name: &str, ssl: SslConfig) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: "backup dump".into(),
        color: "#888".into(),
        env_tag: EnvTag::Local,
        kind,
        host: host.into(),
        port: port.parse().unwrap(),
        user: name.into(),
        database: Some(name.into()),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl,
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    }
}

/// Saves the connection with the hostile password and opens it. Returns the workspace and
/// the connection id.
async fn open(fx: &Fx, cfg: ConnectionConfig) -> (String, String) {
    let saved = fx
        .mgr
        .save_connection(cfg, Some(PASSWORD.into()), None)
        .await
        .unwrap();
    let ws = fx
        .mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id;
    fx.secrets.reset();
    (ws, saved.id)
}

fn request(format: BackupFormat) -> BackupRequest {
    serde_json::from_value(serde_json::json!({
        "database": null,
        "content": "full",
        "format": format,
        "toolId": null,
        "stamp": STAMP,
    }))
    .unwrap()
}

struct Events {
    rx: mpsc::UnboundedReceiver<TransferEvent>,
    seen: Vec<TransferEvent>,
}

fn sink() -> (EventSink, Events) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    (sink, Events { rx, seen: Vec::new() })
}

fn is_final(e: &TransferEvent) -> bool {
    !matches!(e, TransferEvent::Progress { .. })
}

impl Events {
    async fn next(&mut self) -> TransferEvent {
        let e = tokio::time::timeout(Duration::from_secs(120), self.rx.recv())
            .await
            .expect("an event in time")
            .expect("the job sends a final event");
        self.seen.push(e.clone());
        e
    }

    /// The final event; exactly one, and nothing after it.
    async fn last(&mut self) -> TransferEvent {
        loop {
            let e = self.next().await;
            if is_final(&e) {
                tokio::time::sleep(Duration::from_millis(200)).await;
                while let Ok(e) = self.rx.try_recv() {
                    self.seen.push(e);
                }
                assert_eq!(self.seen.iter().filter(|e| is_final(e)).count(), 1, "{:?}", self.seen);
                return e;
            }
        }
    }
}

/// The tool the preview shows (`backup_start` previews before the dialog).
async fn shown(fx: &Fx, ws: &str, req: &BackupRequest) -> String {
    tablemax_lib::backup::preview::preview(&fx.mgr, &fx.state, ws, req)
        .await
        .unwrap()
        .tool
        .map(|t| t.id)
        .unwrap_or_default()
}

async fn backup(fx: &Fx, ws: &str, req: BackupRequest, target: &Path) -> Events {
    let (sink, events) = sink();
    let tool = shown(fx, ws, &req).await;
    start(&fx.mgr, &fx.state, ws, req, &tool, target.to_path_buf(), sink)
        .await
        .unwrap();
    events
}

fn finished(e: TransferEvent) -> (u64, Vec<String>) {
    match e {
        TransferEvent::Finished { bytes, notes, .. } => (bytes, notes),
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
fn assert_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{}", path.display());
}

#[cfg(not(unix))]
fn assert_owner_only(_: &Path) {}

// ---------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn pg_custom_round_trips() {
    let fx = fixture().await;
    for url in common::pg_urls() {
        let pg = Pg::new(&url);
        let account = pg.account("");
        let cfg = config(DriverKind::Postgres, &pg.host, &pg.port, &account.name, SslConfig::default());
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out(&format!("{}.dump", account.name));
        let mut events = backup(&fx, &ws, request(BackupFormat::Custom), &target).await;
        let (bytes, notes) = finished(events.last().await);
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(bytes, std::fs::metadata(&target).unwrap().len());
        assert_owner_only(&target);
        // progress_reports_bytes_and_step: sizes never go back, every one has a step.
        let progress: Vec<(u64, Option<String>)> = events
            .seen
            .iter()
            .filter_map(|e| match e {
                TransferEvent::Progress { bytes, step, .. } => Some((*bytes, step.clone())),
                _ => None,
            })
            .collect();
        assert!(progress.windows(2).all(|w| w[0].0 <= w[1].0), "{progress:?}");
        assert!(progress.iter().all(|(_, s)| s.is_some()), "{progress:?}");
        assert_eq!(fx.secrets.gets(), 1, "the keyring is read once, right before the run");
        fx.no_cred_left();
        pg.restore_custom(&account.restore_db(), &target);
        check_pg_copy(&pg, &account.restore_db());
        std::fs::remove_file(&target).unwrap();
    }
}

#[tokio::test]
async fn pg_plain_gzip_round_trips() {
    let fx = fixture().await;
    for url in common::pg_urls() {
        let pg = Pg::new(&url);
        let account = pg.account("");
        let cfg = config(DriverKind::Postgres, &pg.host, &pg.port, &account.name, SslConfig::default());
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out(&format!("{}.sql.gz", account.name));
        let mut req = request(BackupFormat::Plain);
        req.gzip = true;
        req.pg.no_owner = true;
        let mut events = backup(&fx, &ws, req, &target).await;
        finished(events.last().await);
        assert!(
            events.seen.iter().any(|e| matches!(e, TransferEvent::Progress { step: Some(s), total_bytes: Some(_), .. } if s == "Compressing")),
            "{:?}",
            events.seen
        );
        assert_owner_only(&target);
        let mut sql = Vec::new();
        flate2::read::GzDecoder::new(std::fs::File::open(&target).unwrap())
            .read_to_end(&mut sql)
            .unwrap();
        let mut args = vec!["-X", "-q", "-v", "ON_ERROR_STOP=1"];
        let restore = account.restore_db();
        args.extend(pg.conn(&restore));
        client(&tool(0, "psql"), &args, &pg.env(), &sql);
        check_pg_copy(&pg, &restore);
        assert_eq!(fx.out_files(), [format!("{}.sql.gz", account.name)]);
        std::fs::remove_file(&target).unwrap();
    }
}

#[tokio::test]
async fn mysql_round_trips() {
    let fx = fixture().await;
    for url in common::mysql_urls() {
        let my = My::new(&url);
        let account = my.account("");
        let cfg = config(DriverKind::MySql, &my.host, &my.port, &account.name, my.ssl());
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out(&format!("{}.sql", account.name));
        let mut events = backup(&fx, &ws, request(BackupFormat::Plain), &target).await;
        let (_, notes) = finished(events.last().await);
        // older_tool_warning_in_notes: MySQL 8.4 with mysqldump 8.0, MariaDB 11.4 with
        // mariadb-dump 10.11.
        assert!(notes.iter().any(|n| n.contains("older than the server")), "{url}: {notes:?}");
        assert_owner_only(&target);
        fx.no_cred_left();
        let sql = std::fs::read(&target).unwrap();
        my.sql(&account.restore_db(), std::str::from_utf8(&sql).unwrap());
        check_my_copy(&my, &account.restore_db());
        std::fs::remove_file(&target).unwrap();
    }
}

#[tokio::test]
async fn schema_only_and_data_only() {
    let fx = fixture().await;
    for url in common::pg_urls() {
        let pg = Pg::new(&url);
        let account = pg.account("");
        let cfg = config(DriverKind::Postgres, &pg.host, &pg.port, &account.name, SslConfig::default());
        let (ws, _) = open(&fx, cfg).await;
        for (content, has, lacks) in [("schemaOnly", "CREATE TABLE public.items", "COPY public.items"), ("dataOnly", "COPY public.items", "CREATE TABLE")] {
            let target = fx.out(&format!("{content}.sql"));
            let mut req = request(BackupFormat::Plain);
            req.content = serde_json::from_value(serde_json::json!(content)).unwrap();
            let mut events = backup(&fx, &ws, req, &target).await;
            finished(events.last().await);
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(text.contains(has) && !text.contains(lacks), "{content}");
        }
    }
    for url in common::mysql_urls() {
        let my = My::new(&url);
        let account = my.account("");
        let cfg = config(DriverKind::MySql, &my.host, &my.port, &account.name, my.ssl());
        let (ws, _) = open(&fx, cfg).await;
        for (content, has, lacks) in [("schemaOnly", "CREATE TABLE `items`", "INSERT INTO `items`"), ("dataOnly", "INSERT INTO `items`", "CREATE TABLE")] {
            let target = fx.out(&format!("{content}-{}.sql", account.name));
            let mut req = request(BackupFormat::Plain);
            req.content = serde_json::from_value(serde_json::json!(content)).unwrap();
            let mut events = backup(&fx, &ws, req, &target).await;
            finished(events.last().await);
            let text = std::fs::read_to_string(&target).unwrap();
            assert!(text.contains(has) && !text.contains(lacks), "{url} {content}");
        }
    }
}

#[tokio::test]
async fn selected_tables_only() {
    let fx = fixture().await;
    let table = |schema: Option<&str>, name: &str| serde_json::json!({ "schema": schema, "name": name });
    for url in common::pg_urls() {
        let pg = Pg::new(&url);
        let account = pg.account("");
        let cfg = config(DriverKind::Postgres, &pg.host, &pg.port, &account.name, SslConfig::default());
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out("tables.sql");
        let mut req = request(BackupFormat::Plain);
        req.content = serde_json::from_value(serde_json::json!("schemaOnly")).unwrap();
        req.tables = serde_json::from_value(serde_json::json!([table(Some("a"), "b"), table(Some("public"), "x*")])).unwrap();
        let mut events = backup(&fx, &ws, req, &target).await;
        finished(events.last().await);
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("CREATE TABLE a.b ("), "{text}");
        assert!(text.contains("CREATE TABLE public.\"x*\" ("), "{text}");
        assert!(!text.contains("public.\"a.b\"") && !text.contains("public.xy") && !text.contains("public.items"), "{text}");
    }
    for url in common::mysql_urls() {
        let my = My::new(&url);
        let account = my.account("");
        let cfg = config(DriverKind::MySql, &my.host, &my.port, &account.name, my.ssl());
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out(&format!("tables-{}.sql", account.name));
        let mut req = request(BackupFormat::Plain);
        req.tables = serde_json::from_value(serde_json::json!([table(None, "-x")])).unwrap();
        let mut events = backup(&fx, &ws, req, &target).await;
        finished(events.last().await);
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("CREATE TABLE `-x`"), "{url}");
        assert!(!text.contains("CREATE TABLE `other`") && !text.contains("CREATE TABLE `items`"), "{url}");
    }
}

#[tokio::test]
async fn wrong_password_is_auth_and_leaves_no_file() {
    let fx = fixture().await;
    let pg_urls = common::pg_urls();
    let pg = Pg::new(&pg_urls[0]);
    let pg_account = pg.account("");
    let my_urls = common::mysql_urls();
    let my = My::new(&my_urls[0]);
    let my_account = my.account("");
    let cases = [
        (config(DriverKind::Postgres, &pg.host, &pg.port, &pg_account.name, SslConfig::default()), "x.dump", BackupFormat::Custom),
        (config(DriverKind::MySql, &my.host, &my.port, &my_account.name, my.ssl()), "x.sql", BackupFormat::Plain),
    ];
    for (cfg, file, format) in cases {
        let (ws, id) = open(&fx, cfg).await;
        // The keyring now holds another password than the server's.
        fx.secrets
            .set(&SecretKey::new(id, SecretKind::DbPassword), "not-the-password")
            .unwrap();
        let target = fx.out(file);
        std::fs::write(&target, "old").unwrap();
        let mut events = backup(&fx, &ws, request(format), &target).await;
        let TransferEvent::Failed { error, log, .. } = events.last().await else {
            panic!("{:?}", events.seen)
        };
        assert_eq!(error.kind, ErrorKind::Auth, "{}: {log:?}", error.message);
        assert!(!log.is_empty());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(fx.out_files(), [file]);
        std::fs::remove_file(&target).unwrap();
        fx.no_cred_left();
    }
}

#[tokio::test]
async fn unreachable_server_is_connection_error() {
    let fx = fixture().await;
    let url = &common::pg_urls()[0];
    let pg = Pg::new(url);
    let account = pg.account("");
    // A port nobody listens on: bound, then released.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut cfg = config(DriverKind::Postgres, &pg.host, &pg.port, &account.name, SslConfig::default());
    cfg.password_mode = PasswordMode::None;
    let mut params = params_from_url(url, DriverKind::Postgres);
    params.database = Some(account.name.clone());
    params.user = pg.user.clone();
    let browse = tablemax_lib::driver::connect(&params).await.unwrap();
    cfg.port = closed;
    fx.mgr
        .insert_workspace_for_tests("gone", cfg, browse, TlsState::Off, Some(account.name.clone()));
    let target = fx.out("gone.dump");
    let mut events = backup(&fx, "gone", request(BackupFormat::Custom), &target).await;
    let TransferEvent::Failed { error, log, .. } = events.last().await else {
        panic!("{:?}", events.seen)
    };
    assert_eq!(error.kind, ErrorKind::Connection, "{}: {log:?}", error.message);
    assert!(fx.out_files().is_empty());
    fx.no_cred_left();
}

/// Reads `/proc` for the running dump tool of `database`: its command line and environment
/// never hold the password. Returns whether it was found.
#[cfg(target_os = "linux")]
fn tool_holds_no_password(database: &str) -> bool {
    let mut found = false;
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let dir = entry.path();
        let Ok(cmdline) = std::fs::read(dir.join("cmdline")) else { continue };
        let args: Vec<String> = cmdline
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        let is_tool = args.first().is_some_and(|a| {
            ["pg_dump", "mysqldump", "mariadb-dump"].iter().any(|t| a.ends_with(t))
        });
        if !is_tool || !args.iter().any(|a| a.contains(database)) {
            continue;
        }
        found = true;
        let cmd = String::from_utf8_lossy(&cmdline);
        let environ = String::from_utf8_lossy(&std::fs::read(dir.join("environ")).unwrap_or_default()).into_owned();
        for text in [cmd.as_ref(), environ.as_str()] {
            assert!(!text.contains("w'o#rd") && !text.contains(PASSWORD), "{text}");
        }
        assert!(!environ.contains("PGPASSWORD") && !environ.contains("MYSQL_PWD"), "{environ}");
    }
    found
}

#[cfg(not(target_os = "linux"))]
fn tool_holds_no_password(_: &str) -> bool {
    true
}

/// A large database; the backup is cancelled at its first progress: `Cancelled` within a
/// second, no part, no password file, the existing file under that name intact. While it
/// runs, the tool's `/proc` command line and environment hold no password
/// (`password_never_in_cmdline_or_environ`).
#[tokio::test]
async fn cancel_kills_and_leaves_no_file() {
    let fx = fixture().await;
    let pg_big = "CREATE TABLE big (id int, pad text);\n\
                  INSERT INTO big SELECT g, repeat('x', 500) FROM generate_series(1, 200000) g;\n";
    let my_big = "CREATE TABLE big (id INT, pad TEXT) ENGINE=InnoDB;\n\
                  INSERT INTO big SELECT n, REPEAT('x', 500) FROM (WITH RECURSIVE s(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM s WHERE n < 200000) SELECT n FROM s) AS q;\n";
    let pgs: Vec<Pg> = common::pg_urls().iter().map(|u| Pg::new(u)).collect();
    let mys: Vec<My> = common::mysql_urls().iter().map(|u| My::new(u)).collect();
    let mut runs = Vec::new();
    let mut pg_accounts = Vec::new();
    let mut my_accounts = Vec::new();
    for pg in &pgs {
        let a = pg.account(pg_big);
        runs.push((config(DriverKind::Postgres, &pg.host, &pg.port, &a.name, SslConfig::default()), a.name.clone(), BackupFormat::Custom));
        pg_accounts.push(a);
    }
    for my in &mys {
        let a = my.account(my_big);
        runs.push((config(DriverKind::MySql, &my.host, &my.port, &a.name, my.ssl()), a.name.clone(), BackupFormat::Plain));
        my_accounts.push(a);
    }
    for (cfg, name, format) in runs {
        let (ws, _) = open(&fx, cfg).await;
        let target = fx.out("big.bak");
        std::fs::write(&target, "old").unwrap();
        let (sink, mut events) = sink();
        let tool = shown(&fx, &ws, &request(format)).await;
        let started = start(&fx.mgr, &fx.state, &ws, request(format), &tool, target.clone(), sink)
            .await
            .unwrap();
        let first = events.next().await;
        assert!(matches!(first, TransferEvent::Progress { .. }), "{name}: {first:?}");
        assert!(tool_holds_no_password(&name), "{name}: the tool runs at the first progress");
        let at = Instant::now();
        fx.mgr.transfers().cancel(&started.job_id).await.unwrap();
        let mut last = events.next().await;
        while !is_final(&last) {
            last = events.next().await;
        }
        let took = at.elapsed();
        assert!(matches!(last, TransferEvent::Cancelled { rows: 0 }), "{name}: {last:?}");
        assert!(took < Duration::from_secs(1), "{name}: {took:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(events.rx.try_recv().is_err(), "{name}: one final event");
        assert!(!tool_holds_no_password(&name), "{name}: the tool is gone");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(fx.out_files(), ["big.bak"]);
        fx.no_cred_left();
    }
}
