//! The SQLite backup (backup plan Task 9): a real SQLite file opened as a workspace, copied
//! by `backup::job::start` (`VACUUM INTO` a private scratch file, then through the part
//! file's held handle) into a temporary folder. No server needed.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use common::CountingSecrets;
use rusqlite::Connection;
use tablemax_lib::backup::job::start;
use tablemax_lib::backup::tools::ToolRegistry;
use tablemax_lib::backup::{BackupFormat, BackupRequest, BackupState, Platform, ScanEnv};
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::error::ErrorKind;
use tablemax_lib::manager::SessionManager;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::transfer::{EventSink, TransferEvent};
use tokio::sync::mpsc;

const STAMP: &str = "20261220-101500";

struct Fx {
    mgr: SessionManager,
    secrets: Arc<CountingSecrets>,
    state: BackupState,
    dir: tempfile::TempDir,
}

fn no_var(_: &str) -> Option<String> {
    None
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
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
            root: dir.path().join("root"),
            path_var: None,
            var: no_var,
        },
    );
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
    fn db(&self) -> PathBuf {
        self.dir.path().join("shop.db")
    }

    fn out(&self, name: &str) -> PathBuf {
        self.dir.path().join("out").join(name)
    }

    fn out_files(&self) -> Vec<String> {
        names(&self.dir.path().join("out"))
    }

    fn scratch_files(&self) -> Vec<String> {
        names(self.state.scratch_dir().unwrap())
    }

    /// Opens the SQLite file as a workspace.
    async fn open(&self) -> String {
        let cfg = ConnectionConfig {
            id: String::new(),
            name: "backup sqlite".into(),
            color: "#888".into(),
            env_tag: EnvTag::Local,
            kind: DriverKind::Sqlite,
            host: String::new(),
            port: 0,
            user: String::new(),
            database: None,
            sqlite_path: Some(self.db().to_string_lossy().into_owned()),
            password_mode: PasswordMode::None,
            group: None,
            ssl: SslConfig::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        };
        let saved = self.mgr.save_connection(cfg, None, None).await.unwrap();
        self.mgr
            .open_workspace(&saved.id, None, None, None)
            .await
            .unwrap()
            .workspace_id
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

fn request() -> BackupRequest {
    serde_json::from_value(serde_json::json!({
        "database": null,
        "content": "full",
        "format": BackupFormat::SqliteFile,
        "toolId": null,
        "stamp": STAMP,
    }))
    .unwrap()
}

/// Tables, an index, a trigger, a view and `rows` rows (text with a 4-byte emoji, blobs).
fn seed(path: &Path, rows: u32) {
    let c = Connection::open(path).unwrap();
    c.execute_batch(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, data BLOB, price REAL);
         CREATE INDEX items_name ON items(name);
         CREATE TABLE audit (n INTEGER);
         CREATE TRIGGER items_ai AFTER INSERT ON items BEGIN INSERT INTO audit VALUES (new.id); END;
         CREATE VIEW cheap AS SELECT id, name FROM items WHERE price < 10;",
    )
    .unwrap();
    let tx = c.unchecked_transaction().unwrap();
    {
        let mut st = tx
            .prepare("INSERT INTO items (name, data, price) VALUES (?1, randomblob(64), ?2)")
            .unwrap();
        for i in 0..rows {
            st.execute(rusqlite::params![format!("item {i} 🦀"), f64::from(i) / 7.0]).unwrap();
        }
    }
    tx.commit().unwrap();
}

/// The schema (`sqlite_schema` rows) and the content of every table, in a stable order.
fn dump(path: &Path) -> (Vec<(String, String, String)>, Vec<String>) {
    let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let schema: Vec<(String, String, String)> = c
        .prepare("SELECT type, name, coalesce(sql, '') FROM sqlite_schema ORDER BY type, name")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut rows: Vec<String> = c
        .prepare("SELECT id || '|' || name || '|' || hex(data) || '|' || price FROM items ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let audit: Vec<String> = c
        .prepare("SELECT 'audit ' || n FROM audit ORDER BY n")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    rows.extend(audit);
    (schema, rows)
}

fn integrity(path: &Path) -> String {
    let c = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    c.query_row("PRAGMA integrity_check", [], |r| r.get(0)).unwrap()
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

fn finished_bytes(e: &TransferEvent) -> u64 {
    match e {
        TransferEvent::Finished { bytes, .. } => *bytes,
        other => panic!("not finished: {other:?}"),
    }
}

/// The copy has the same schema (tables, index, trigger, view) and rows, passes
/// `integrity_check`, is owner-only, and nothing is left in the scratch folder.
#[tokio::test]
async fn vacuum_into_copy_is_identical() {
    let fx = fixture();
    seed(&fx.db(), 2_000);
    let ws = fx.open().await;
    let target = fx.out("shop.sqlite");
    let (sink, mut events) = sink();
    let started = start(&fx.mgr, &fx.state, &ws, request(), "", target.clone(), sink).await.unwrap();
    assert_eq!(started.file_name, "shop.sqlite");
    let bytes = finished_bytes(&events.last().await);
    assert_eq!(bytes, std::fs::metadata(&target).unwrap().len());
    assert_eq!(dump(&target), dump(&fx.db()));
    assert_eq!(integrity(&target), "ok");
    assert_eq!(fx.out_files(), vec!["shop.sqlite"]);
    assert!(fx.scratch_files().is_empty(), "{:?}", fx.scratch_files());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    // No keyring read for a SQLite file.
    assert_eq!(fx.secrets.gets(), 0);
}

/// The source file is not written: same bytes and modification time.
#[tokio::test]
async fn source_untouched() {
    let fx = fixture();
    seed(&fx.db(), 500);
    let before = std::fs::read(fx.db()).unwrap();
    let mtime = std::fs::metadata(fx.db()).unwrap().modified().unwrap();
    let ws = fx.open().await;
    let (sink, mut events) = sink();
    start(&fx.mgr, &fx.state, &ws, request(), "", fx.out("a.sqlite"), sink).await.unwrap();
    finished_bytes(&events.last().await);
    assert_eq!(std::fs::read(fx.db()).unwrap(), before);
    assert_eq!(std::fs::metadata(fx.db()).unwrap().modified().unwrap(), mtime);
}

/// A WAL-mode source whose last changes are still in its `-wal` file (another connection
/// keeps it open and never checkpoints): the copy has them.
#[tokio::test]
async fn wal_database_is_copied() {
    let fx = fixture();
    seed(&fx.db(), 100);
    let holder = Connection::open(fx.db()).unwrap();
    holder
        .execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    holder
        .execute("INSERT INTO items (name, price) VALUES ('only in the wal', 1.5)", [])
        .unwrap();
    let wal = PathBuf::from(format!("{}-wal", fx.db().display()));
    assert!(std::fs::metadata(&wal).unwrap().len() > 0, "the change is in the -wal file");
    let ws = fx.open().await;
    let target = fx.out("wal.sqlite");
    let (sink, mut events) = sink();
    start(&fx.mgr, &fx.state, &ws, request(), "", target.clone(), sink).await.unwrap();
    finished_bytes(&events.last().await);
    let copy = Connection::open(&target).unwrap();
    let n: i64 = copy
        .query_row("SELECT count(*) FROM items WHERE name = 'only in the wal'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(integrity(&target), "ok");
    // The copy is a single file: rollback journal mode, no -wal next to it.
    let mode: String = copy.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "delete");
    drop(holder);
}

/// Another connection writes during the copy (WAL: writers do not wait for readers), each
/// transaction adding one row to two tables: the copy is one snapshot (both tables have the
/// same count) and is sound.
#[tokio::test]
async fn copy_is_a_snapshot() {
    let fx = fixture();
    seed(&fx.db(), 60_000);
    Connection::open(fx.db())
        .unwrap()
        .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE a (n INTEGER); CREATE TABLE b (n INTEGER);")
        .unwrap();
    let ws = fx.open().await;
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writer = {
        let (db, stop) = (fx.db(), stop.clone());
        std::thread::spawn(move || {
            let c = Connection::open(db).unwrap();
            c.busy_timeout(Duration::from_secs(10)).unwrap();
            let mut n = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = c.execute_batch(&format!(
                    "BEGIN IMMEDIATE; INSERT INTO a VALUES ({n}); INSERT INTO b VALUES ({n}); COMMIT;"
                ));
                n += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            n
        })
    };
    let target = fx.out("snap.sqlite");
    let (sink, mut events) = sink();
    start(&fx.mgr, &fx.state, &ws, request(), "", target.clone(), sink).await.unwrap();
    finished_bytes(&events.last().await);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let written = writer.join().unwrap();
    let c = Connection::open(&target).unwrap();
    let a: i64 = c.query_row("SELECT count(*) FROM a", [], |r| r.get(0)).unwrap();
    let b: i64 = c.query_row("SELECT count(*) FROM b", [], |r| r.get(0)).unwrap();
    assert_eq!(a, b);
    assert!(a < written, "the writer went on during the copy: {a} of {written}");
    assert_eq!(integrity(&target), "ok");
}

/// A large database cancelled at its first progress: `Cancelled`, no part file, no target,
/// nothing left in the scratch folder, and a file already at the target is kept.
#[tokio::test]
async fn cancel_interrupts_and_leaves_no_file() {
    let fx = fixture();
    seed(&fx.db(), 500_000);
    let ws = fx.open().await;
    let target = fx.out("big.sqlite");
    std::fs::write(&target, "old").unwrap();
    let (sink, mut events) = sink();
    let started = start(&fx.mgr, &fx.state, &ws, request(), "", target.clone(), sink).await.unwrap();
    loop {
        let e = events.next().await;
        assert!(!is_final(&e), "finished before a progress: {e:?}");
        if matches!(e, TransferEvent::Progress { .. }) {
            break;
        }
    }
    let asked = std::time::Instant::now();
    fx.mgr.transfers().cancel(&started.job_id).await.unwrap();
    let last = events.last().await;
    assert!(matches!(last, TransferEvent::Cancelled { .. }), "{last:?}");
    assert!(asked.elapsed() < Duration::from_secs(5), "{:?}", asked.elapsed());
    assert_eq!(fx.out_files(), vec!["big.sqlite"]);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
    assert!(fx.scratch_files().is_empty(), "{:?}", fx.scratch_files());
}

/// Every progress has a known total, and `bytes` never passes it.
#[tokio::test]
async fn progress_estimate_bounded() {
    let fx = fixture();
    seed(&fx.db(), 300_000);
    let ws = fx.open().await;
    let (sink, mut events) = sink();
    start(&fx.mgr, &fx.state, &ws, request(), "", fx.out("p.sqlite"), sink).await.unwrap();
    finished_bytes(&events.last().await);
    let progress: Vec<(u64, Option<u64>)> = events
        .seen
        .iter()
        .filter_map(|e| match e {
            TransferEvent::Progress { bytes, total_bytes, .. } => Some((*bytes, *total_bytes)),
            _ => None,
        })
        .collect();
    assert!(!progress.is_empty());
    for (bytes, total) in progress {
        let total = total.expect("a total for SQLite");
        assert!(bytes <= total, "{bytes} > {total}");
    }
}

/// A SQLite backup copies the whole file: no schema or data only, no tool. Refused before
/// anything is created.
#[tokio::test]
async fn partial_content_and_tools_refused() {
    let fx = fixture();
    seed(&fx.db(), 10);
    let ws = fx.open().await;
    let (sink, _events) = sink();
    let mut schema = request();
    schema.content = tablemax_lib::backup::BackupContent::SchemaOnly;
    let e = start(&fx.mgr, &fx.state, &ws, schema, "", fx.out("a.sqlite"), sink.clone())
        .await
        .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    let mut tool = request();
    tool.tool_id = Some("0123456789abcdef".into());
    let e = start(&fx.mgr, &fx.state, &ws, tool, "", fx.out("a.sqlite"), sink).await.unwrap_err();
    assert_eq!(e.kind, ErrorKind::Invalid, "{}", e.message);
    assert!(fx.out_files().is_empty());
}
