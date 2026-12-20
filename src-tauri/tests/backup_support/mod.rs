//! What the backup job tests share (`backup_dump.rs`, `backup_ssh.rs`): the fixture, the
//! test servers' admin side, their fill and check, and the app side (open, request, events).
#![allow(dead_code)]


use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use crate::common::{CountingSecrets, params_from_url};
use tablemax_lib::backup::job::start;
use tablemax_lib::backup::tools::ToolRegistry;
use tablemax_lib::backup::{BackupFormat, BackupRequest, BackupState, Platform, ScanEnv};
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::transfer::{EventSink, TransferEvent};
use tokio::sync::mpsc;

pub const STAMP: &str = "20261220-101500";
/// Fake and documented (plan, Global Constraints): every character a password file or a
/// shell could mistreat.
pub const PASSWORD: &str = "p:a\\ss\"w'o#rd ;$x";

pub struct Fx {
    pub mgr: SessionManager,
    pub secrets: Arc<CountingSecrets>,
    pub state: BackupState,
    pub dir: tempfile::TempDir,
}

pub fn no_var(_: &str) -> Option<String> {
    None
}

pub async fn fixture() -> Fx {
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
    for folder in crate::common::tool_folders() {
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
    pub fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join("out").join(name)
    }

    pub fn out_files(&self) -> Vec<String> {
        names(&self.dir.path().join("out"))
    }

    pub fn no_cred_left(&self) {
        let creds: Vec<String> = names(self.state.run_dir().unwrap())
            .into_iter()
            .filter(|n| n.ends_with(".cred"))
            .collect();
        assert!(creds.is_empty(), "{creds:?}");
    }
}

pub fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

pub fn unique() -> String {
    format!("tmx_bk_{}", &uuid::Uuid::new_v4().simple().to_string()[..10])
}

// ---------------------------------------------------------------------------------------
// Test clients
// ---------------------------------------------------------------------------------------

pub fn tool(family: usize, name: &str) -> PathBuf {
    crate::common::tool_folders()[family].join(name)
}

/// Runs a test client with a clean environment plus `env`, `input` on stdin; panics with
/// its stderr when it fails. Returns stdout.
pub fn client(program: &Path, args: &[&str], env: &[(&str, &str)], input: &[u8]) -> String {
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
pub struct Pg {
    pub host: String,
    pub port: String,
    pub user: String,
    pub password: String,
}

impl Pg {
    pub fn new(url: &str) -> Pg {
        let p = params_from_url(url, DriverKind::Postgres);
        Pg {
            host: p.host,
            port: p.port.to_string(),
            user: p.user,
            password: p.password.unwrap(),
        }
    }

    pub fn env(&self) -> Vec<(&str, &str)> {
        vec![("PGPASSWORD", self.password.as_str()), ("PGCLIENTENCODING", "UTF8"), ("PGCONNECT_TIMEOUT", "10")]
    }

    pub fn conn<'a>(&'a self, db: &'a str) -> Vec<&'a str> {
        vec!["-h", &self.host, "-p", &self.port, "-U", &self.user, "-d", db]
    }

    /// Runs SQL (stdin) as the admin in `db`.
    pub fn sql(&self, db: &str, sql: &str) -> String {
        let mut args = vec!["-X", "-q", "-At", "-v", "ON_ERROR_STOP=1"];
        args.extend(self.conn(db));
        client(&tool(0, "psql"), &args, &self.env(), sql.as_bytes())
    }

    pub fn restore_custom(&self, db: &str, file: &Path) {
        let mut args = vec!["--no-owner", "--exit-on-error"];
        args.extend(self.conn(db));
        args.push(file.to_str().unwrap());
        client(&tool(0, "pg_restore"), &args, &self.env(), b"");
    }

    /// An account with the hostile password owning a new database filled by
    /// [`PG_FILL`]; dropped (with the restore database) when the guard goes.
    pub fn account(&self, extra: &str) -> PgAccount<'_> {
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

pub struct PgAccount<'a> {
    pub pg: &'a Pg,
    pub name: String,
}

impl PgAccount<'_> {
    pub fn restore_db(&self) -> String {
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

pub const PG_FILL: &str = r#"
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
pub fn check_pg_copy(pg: &Pg, db: &str) {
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
pub struct My {
    pub host: String,
    pub port: String,
    pub password: String,
    pub user: String,
    pub mariadb: bool,
}

impl My {
    pub fn new(url: &str) -> My {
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

    pub fn sql(&self, db: &str, sql: &str) -> String {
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

    pub fn fill(&self) -> String {
        let depth = if self.mariadb {
            "SET SESSION max_recursive_iterations = 1000000;"
        } else {
            "SET SESSION cte_max_recursion_depth = 1000000;"
        };
        MY_FILL.replace("@DEPTH@", depth)
    }

    pub fn account(&self, extra: &str) -> MyAccount<'_> {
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
    pub fn ssl(&self) -> SslConfig {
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

pub struct MyAccount<'a> {
    pub my: &'a My,
    pub name: String,
}

impl MyAccount<'_> {
    pub fn restore_db(&self) -> String {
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

pub const MY_FILL: &str = r#"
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

pub fn check_my_copy(my: &My, db: &str) {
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

pub fn config(kind: DriverKind, host: &str, port: &str, name: &str, ssl: SslConfig) -> ConnectionConfig {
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
pub async fn open(fx: &Fx, cfg: ConnectionConfig) -> (String, String) {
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

pub fn request(format: BackupFormat) -> BackupRequest {
    serde_json::from_value(serde_json::json!({
        "database": null,
        "content": "full",
        "format": format,
        "toolId": null,
        "stamp": STAMP,
    }))
    .unwrap()
}

pub struct Events {
    pub rx: mpsc::UnboundedReceiver<TransferEvent>,
    pub seen: Vec<TransferEvent>,
}

pub fn sink() -> (EventSink, Events) {
    let (tx, rx) = mpsc::unbounded_channel();
    let sink: EventSink = Arc::new(move |e| {
        let _ = tx.send(e);
    });
    (sink, Events { rx, seen: Vec::new() })
}

pub fn is_final(e: &TransferEvent) -> bool {
    !matches!(e, TransferEvent::Progress { .. })
}

impl Events {
    pub async fn next(&mut self) -> TransferEvent {
        let e = tokio::time::timeout(Duration::from_secs(120), self.rx.recv())
            .await
            .expect("an event in time")
            .expect("the job sends a final event");
        self.seen.push(e.clone());
        e
    }

    /// The final event; exactly one, and nothing after it.
    pub async fn last(&mut self) -> TransferEvent {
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
pub async fn shown(fx: &Fx, ws: &str, req: &BackupRequest) -> String {
    tablemax_lib::backup::preview::preview(&fx.mgr, &fx.state, ws, req)
        .await
        .unwrap()
        .tool
        .map(|t| t.id)
        .unwrap_or_default()
}

pub async fn backup(fx: &Fx, ws: &str, req: BackupRequest, target: &Path) -> Events {
    let (sink, events) = sink();
    let tool = shown(fx, ws, &req).await;
    start(&fx.mgr, &fx.state, ws, req, &tool, target.to_path_buf(), sink)
        .await
        .unwrap();
    events
}

pub fn finished(e: TransferEvent) -> (u64, Vec<String>) {
    match e {
        TransferEvent::Finished { bytes, notes, .. } => (bytes, notes),
        other => panic!("{other:?}"),
    }
}

#[cfg(unix)]
pub fn assert_owner_only(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "{}", path.display());
}

#[cfg(not(unix))]
pub fn assert_owner_only(_: &Path) {}
