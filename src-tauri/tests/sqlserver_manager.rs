//! SQL Server through the `SessionManager` (plan Task 13): the workspace flow end to end
//! (connect, database switch, a table page, a grid commit, safe mode, the SQL tab's cancel),
//! secrets in an in-memory keyring.
//!
//! Against the test SQL Server only (`TABLEMAX_TEST_MSSQL_URLS`; the experimental flag is
//! switched on for the manager, `SessionManager::with_flags`): each
//! test starts with `let Some(urls) = common::mssql_urls() else { return };`.
mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tablemax_lib::driver::dml::{EditValue, RowChange, RowKey};
use tablemax_lib::driver::sql::quote_ident;
use tablemax_lib::driver::tls::{SslConfig, SslMode};
use tablemax_lib::driver::{Dialect, DriverKind, ObjectRef, PageRequest};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::flags::AppFlags;
use tablemax_lib::manager::{ExecEvent, SessionManager};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::CellValue;
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

type Raw = tiberius::Client<Compat<TcpStream>>;

async fn raw(url: &str) -> Raw {
    let p = common::params_from_url(url, DriverKind::SqlServer);
    let mut config = tiberius::Config::new();
    config.host(&p.host);
    config.port(p.port);
    config.database("tablemax_test");
    config.authentication(tiberius::AuthMethod::sql_server(
        &p.user,
        p.password.as_deref().unwrap_or_default(),
    ));
    config.encryption(tiberius::EncryptionLevel::Required);
    config.trust_cert();
    let tcp = TcpStream::connect((p.host.as_str(), p.port)).await.unwrap();
    tcp.set_nodelay(true).unwrap();
    tiberius::Client::connect(config, tcp.compat_write())
        .await
        .unwrap()
}

async fn run(c: &mut Raw, sql: &str) {
    c.simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_results()
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
}

/// A manager with one saved SQL Server connection on `tablemax_test`, tagged `env`, and its
/// open workspace.
async fn workspace(url: &str, env: EnvTag) -> (tempfile::TempDir, Arc<SessionManager>, String) {
    let p = common::params_from_url(url, DriverKind::SqlServer);
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = Arc::new(
        SessionManager::new(
            Arc::new(store),
            Arc::new(MemorySecretStore::new()),
            KnownHosts {
                system: None,
                app: dir.path().join("known_hosts"),
            },
        )
        .with_flags(AppFlags {
            sqlserver: true,
            ..AppFlags::default()
        }),
    );
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "mssql".into(),
        color: "#888".into(),
        env_tag: env,
        kind: DriverKind::SqlServer,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database: Some("tablemax_test".into()),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig {
            mode: SslMode::Require,
            ..SslConfig::default()
        },
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let saved = mgr.save_connection(cfg, p.password.clone(), None).await.unwrap();
    let ws = mgr.open_workspace(&saved.id, None, None, None).await.unwrap();
    assert_eq!(ws.dialect, Some(Dialect::SqlServer));
    assert!(ws.capabilities.grid_editing);
    (dir, mgr, ws.workspace_id)
}

/// A schema of the test's own with a table `orders` (`id` identity, `note`).
async fn orders(url: &str) -> (Raw, String, String) {
    let mut admin = raw(url).await;
    let name = format!("t_{}", uuid::Uuid::new_v4().simple());
    let q = quote_ident(Dialect::SqlServer, &name);
    // CREATE SCHEMA must be alone in its batch.
    run(&mut admin, &format!("CREATE SCHEMA {q}")).await;
    run(
        &mut admin,
        &format!(
            "CREATE TABLE {q}.orders (id int IDENTITY PRIMARY KEY, note nvarchar(50) NULL); \
             INSERT INTO {q}.orders (note) VALUES (N'a'), (N'b');"
        ),
    )
    .await;
    (admin, name, q)
}

async fn drop_orders(mut admin: Raw, q: &str) {
    run(&mut admin, &format!("DROP TABLE {q}.orders; DROP SCHEMA {q}")).await;
}

fn page(obj: ObjectRef) -> PageRequest {
    PageRequest {
        object: obj,
        limit: 100,
        offset: 0,
        sort: None,
        filters: vec![],
        combine: Default::default(),
    }
}

fn update(id: i64, note: &str) -> RowChange {
    RowChange::Update {
        key: RowKey(vec![("id".into(), CellValue::Int(id))]),
        set: vec![("note".into(), EditValue::Text(note.into()))],
    }
}

/// The events of a batch as short strings.
async fn batch(mgr: &SessionManager, sid: &str, sql: &str, confirmed: bool) -> (Result<(), ErrorKind>, Vec<String>) {
    let events: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let events = events.clone();
        move |e: ExecEvent| {
            let s = match &e {
                ExecEvent::StatementStarted { index } => format!("started{index}"),
                ExecEvent::StatementFinished { index, .. } => format!("finished{index}"),
                ExecEvent::StatementFailed { index, error, .. } => format!("failed{index}:{:?}", error.kind),
                ExecEvent::BatchFinished { cancelled } => format!("batch:{cancelled}"),
            };
            events.lock().unwrap().push(s);
        }
    };
    let r = mgr
        .execute_batch(sid, vec![sql.to_string()], confirmed, sink)
        .await
        .map_err(|e| e.kind);
    let got = events.lock().unwrap().clone();
    (r, got)
}

#[tokio::test]
async fn workspace_opens_pages_commits_and_switches_database() {
    let Some(urls) = common::mssql_urls() else { return };
    for url in &urls {
        let (admin, name, q) = orders(url).await;
        let (_dir, mgr, ws) = workspace(url, EnvTag::Local).await;
        let obj = ObjectRef {
            schema: Some(name.clone()),
            name: "orders".into(),
        };
        let rows = mgr.table_page(&ws, &page(obj.clone())).await.unwrap().rows;
        assert_eq!(rows.len(), 2);
        let preview = mgr.changes_preview(&ws, &obj, &[update(1, "it's")]).await.unwrap();
        assert!(preview[0].contains("N'it''s'"), "{preview:?}");
        assert!(preview[0].starts_with(&format!("UPDATE {q}.[orders]")), "{preview:?}");
        let out = mgr.changes_apply(&ws, &obj, &[update(1, "edited")], false).await.unwrap();
        assert!(out.applied, "{out:?}");
        let rows = mgr.table_page(&ws, &page(obj.clone())).await.unwrap().rows;
        assert!(rows.iter().any(|r| r.contains(&CellValue::Text("edited".into()))));

        // A SQL tab opened before the switch keeps its database.
        let sid = mgr.open_sql_session(&ws).await.unwrap();
        let info = mgr.switch_database(&ws, "master").await.unwrap();
        assert_eq!(info.database.as_deref(), Some("master"));
        // The table is not in master: its metadata was not kept from tablemax_test.
        let e = mgr.table_page(&ws, &page(obj.clone())).await.unwrap_err();
        assert!(matches!(e.kind, ErrorKind::NotFound | ErrorKind::Query | ErrorKind::Invalid), "{e:?}");
        let (r, events) = batch(&mgr, &sid, &format!("SELECT note FROM {q}.orders"), false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        let info = mgr.switch_database(&ws, "tablemax_test").await.unwrap();
        assert_eq!(info.database.as_deref(), Some("tablemax_test"));
        assert_eq!(mgr.table_page(&ws, &page(obj)).await.unwrap().rows.len(), 2);
        mgr.close_workspace(&ws).await.unwrap();
        drop_orders(admin, &q).await;
    }
}

#[tokio::test]
async fn prod_grid_commit_needs_confirmation() {
    let Some(urls) = common::mssql_urls() else { return };
    for url in &urls {
        let (mut admin, name, q) = orders(url).await;
        let (_dir, mgr, ws) = workspace(url, EnvTag::Prod).await;
        let obj = ObjectRef {
            schema: Some(name.clone()),
            name: "orders".into(),
        };
        mgr.table_page(&ws, &page(obj.clone())).await.unwrap();
        let e = mgr.changes_apply(&ws, &obj, &[update(2, "unconfirmed")], false).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::ConfirmationRequired);
        let out = mgr.changes_apply(&ws, &obj, &[update(2, "confirmed")], true).await.unwrap();
        assert!(out.applied, "{out:?}");
        let row = admin
            .simple_query(format!("SELECT COUNT(*) FROM {q}.orders WHERE note = N'confirmed'"))
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.get::<i32, _>(0), Some(1));
        mgr.close_workspace(&ws).await.unwrap();
        drop_orders(admin, &q).await;
    }
}

#[tokio::test]
async fn sql_tab_declare_batch_needs_confirmation_on_prod() {
    let Some(urls) = common::mssql_urls() else { return };
    for url in &urls {
        let (_dir, mgr, ws) = workspace(url, EnvTag::Prod).await;
        let sid = mgr.open_sql_session(&ws).await.unwrap();
        let (r, events) = batch(&mgr, &sid, "DECLARE @n int = 1\nSELECT @n AS n", false).await;
        assert_eq!(r, Err(ErrorKind::ConfirmationRequired));
        assert!(events.is_empty(), "nothing ran: {events:?}");
        let (r, events) = batch(&mgr, &sid, "DECLARE @n int = 1\nSELECT @n AS n", true).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        mgr.close_workspace(&ws).await.unwrap();
    }
}

#[tokio::test]
async fn sql_tab_select_runs_without_confirmation_on_prod() {
    let Some(urls) = common::mssql_urls() else { return };
    for url in &urls {
        let (_dir, mgr, ws) = workspace(url, EnvTag::Prod).await;
        let sid = mgr.open_sql_session(&ws).await.unwrap();
        let (r, events) = batch(&mgr, &sid, "SELECT 1 AS a; SELECT 2 AS b", false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        mgr.close_workspace(&ws).await.unwrap();
    }
}

#[tokio::test]
async fn cancel_through_the_manager_stops_a_batch() {
    let Some(urls) = common::mssql_urls() else { return };
    for url in &urls {
        let (_dir, mgr, ws) = workspace(url, EnvTag::Local).await;
        let sid = mgr.open_sql_session(&ws).await.unwrap();
        let started = Instant::now();
        let running = {
            let (mgr, sid) = (mgr.clone(), sid.clone());
            tokio::spawn(async move { batch(&mgr, &sid, "WAITFOR DELAY '00:00:20'", true).await })
        };
        tokio::time::sleep(Duration::from_millis(500)).await;
        mgr.cancel(&sid).await.unwrap();
        let (_, events) = tokio::time::timeout(Duration::from_secs(12), running)
            .await
            .expect("the cancel returns")
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!(events.last().map(String::as_str), Some("batch:true"), "{events:?}");
        // The session is usable after.
        let (r, events) = batch(&mgr, &sid, "SELECT 1 AS a", false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        mgr.close_workspace(&ws).await.unwrap();
    }
}
