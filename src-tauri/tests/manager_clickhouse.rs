//! `SessionManager` with a ClickHouse connection (Task 7 of the ClickHouse plan): what a
//! workspace reports, and the sidebar reads through the manager. Requires the test
//! databases and the `clickhouse` flag (`eval "$(bash scripts/test-dbs.sh env)"` sets it).
mod common;

use std::sync::Arc;

use tablemax_lib::driver::query::FilterCombine;
use tablemax_lib::driver::tls::{SslConfig, SslMode, TlsState};
use tablemax_lib::driver::{Dialect, DriverKind, ObjectKind, ObjectRef, RowCount};
use tablemax_lib::manager::SessionManager;
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};

struct Fixture {
    _dir: tempfile::TempDir,
    mgr: SessionManager,
    id: String,
}

/// A manager with one saved ClickHouse connection to `url` (`database` as given).
async fn fixture(url: &str, database: Option<String>) -> Fixture {
    fixture_tagged(url, database, EnvTag::Local).await
}

/// [`fixture`] with the connection tagged `env_tag`.
async fn fixture_tagged(url: &str, database: Option<String>, env_tag: EnvTag) -> Fixture {
    let p = common::params_from_url(url, DriverKind::ClickHouse);
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        KnownHosts {
            system: None,
            app: dir.path().join("known_hosts"),
        },
    );
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "ch".into(),
        color: "#888".into(),
        env_tag,
        kind: DriverKind::ClickHouse,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database,
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig {
            mode: SslMode::Disable,
            ..Default::default()
        },
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let saved = mgr
        .save_connection(cfg, p.password.clone(), None)
        .await
        .unwrap_or_else(|e| panic!("save: {:?} {}", e.kind, e.message));
    Fixture {
        _dir: dir,
        mgr,
        id: saved.id,
    }
}

#[tokio::test]
async fn open_workspace_reports_clickhouse_capabilities_and_database() {
    for url in common::clickhouse_urls() {
        // Configured, and asked from the server (`currentDatabase()`) when not.
        for database in [Some("tablemax_test".to_string()), None] {
            let f = fixture(&url, database.clone()).await;
            let ws = f
                .mgr
                .open_workspace(&f.id, None, None, None)
                .await
                .unwrap_or_else(|e| panic!("open: {:?} {}", e.kind, e.message));
            assert_eq!(ws.dialect, Some(Dialect::ClickHouse));
            assert!(!ws.capabilities.grid_editing);
            assert!(ws.capabilities.sql_editor);
            assert!(ws.capabilities.throughput);
            assert!(!ws.capabilities.database_switch);
            assert!(ws.server_version.starts_with("ClickHouse "), "{}", ws.server_version);
            assert_eq!(ws.security.tls, TlsState::Off);
            assert!(!ws.security.ssh_tunnel);
            match database {
                Some(db) => assert_eq!(ws.database, Some(db)),
                None => assert!(
                    ws.database.as_deref().is_some_and(|d| !d.is_empty()),
                    "{:?}",
                    ws.database
                ),
            }
            f.mgr.close_workspace(&ws.workspace_id).await.unwrap();
        }
    }
}

/// The sidebar reads (databases, objects, catalog) and the table count. Grid pages need
/// `table_info`, which comes with Task 8 (its tests extend this one).
#[tokio::test]
async fn sidebar_and_page_through_the_manager() {
    for url in common::clickhouse_urls() {
        let f = fixture(&url, Some("tablemax_test".into())).await;
        let ws = f
            .mgr
            .open_workspace(&f.id, None, None, None)
            .await
            .unwrap()
            .workspace_id;
        let table = format!("tmx_ch_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        // Created by the test's own client (the SQL tab comes with Task 9).
        create(&url, &table).await;

        let schemas = f
            .mgr
            .on_browse_any(&ws, |b| async move { b.base().list_schemas().await })
            .await
            .unwrap();
        assert!(schemas.iter().any(|s| s == "tablemax_test"));
        let objs = f
            .mgr
            .on_browse_any(&ws, |b| async move { b.base().list_objects(None).await })
            .await
            .unwrap();
        let ours = objs.iter().find(|o| o.name == table).expect("listed");
        assert_eq!(ours.kind, ObjectKind::Table);
        let obj = ObjectRef {
            schema: Some("tablemax_test".into()),
            name: table.clone(),
        };
        let count = f
            .mgr
            .table_count(&ws, &obj, &[], FilterCombine::And, 1)
            .await
            .unwrap();
        assert_eq!(count, RowCount::Exact(3));
        let cat = f.mgr.catalog(&ws, None, true).await.unwrap();
        assert!(cat.tables.iter().any(|t| t.name == table));

        drop_table(&url, &table).await;
        f.mgr.close_workspace(&ws).await.unwrap();
    }
}

/// Runs `sql` as the test's owner through the transport.
async fn owner(url: &str, sql: &str) {
    use tablemax_lib::driver::clickhouse::http::{ChRequest, Chunk, HttpClient, HttpTarget, abort_pair};
    use tablemax_lib::relay::Route;
    let p = common::params_from_url(url, DriverKind::ClickHouse);
    let c = HttpClient::new(HttpTarget {
        route: Route {
            host: p.host.clone(),
            port: p.port,
            traffic: Arc::default(),
            tunnel: None,
        },
        tls: None,
        host: p.host,
        port: p.port,
        user: p.user,
        password: p.password,
    })
    .unwrap();
    let req = ChRequest {
        sql: sql.into(),
        params: Vec::new(),
        settings: Vec::new(),
        query_id: format!("tablemax-{}", uuid::Uuid::new_v4()),
        database: None,
        session: None,
        retry_safe: false,
    };
    let signal = abort_pair().1;
    let mut resp = c.send(&req, &signal).await.unwrap();
    while let Chunk::Data(_) = resp.next_chunk(&signal).await.unwrap() {}
}

async fn create(url: &str, table: &str) {
    owner(
        url,
        &format!("CREATE TABLE tablemax_test.{table} (id UInt64) ENGINE = MergeTree ORDER BY id"),
    )
    .await;
    owner(url, &format!("INSERT INTO tablemax_test.{table} VALUES (1), (2), (3)")).await;
}

async fn drop_table(url: &str, table: &str) {
    owner(url, &format!("DROP TABLE IF EXISTS tablemax_test.{table} SYNC")).await;
}

fn table_ref(table: &str) -> ObjectRef {
    ObjectRef {
        schema: Some("tablemax_test".into()),
        name: table.into(),
    }
}

/// A page through the manager: the structure read (`table_info`), the rows ordered by the
/// sorting key, and the identity read with them.
#[tokio::test]
async fn table_page_through_the_manager() {
    use tablemax_lib::driver::PageRequest;
    use tablemax_lib::value::CellValue;
    for url in common::clickhouse_urls() {
        let f = fixture(&url, Some("tablemax_test".into())).await;
        let ws = f.mgr.open_workspace(&f.id, None, None, None).await.unwrap().workspace_id;
        let table = format!("tmx_ch_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        create(&url, &table).await;
        let obj = table_ref(&table);
        let info = f.mgr.table_info(&ws, &obj).await.unwrap();
        assert_eq!(info.order_key, ["id"]);
        assert!(!info.editable());
        let page = f
            .mgr
            .table_page_keyed(
                &ws,
                &PageRequest {
                    object: obj.clone(),
                    limit: 2,
                    offset: 0,
                    sort: None,
                    filters: Vec::new(),
                    combine: FilterCombine::And,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.result.rows, vec![vec![CellValue::Int(1)], vec![CellValue::Int(2)]]);
        assert_eq!(page.table_identity, info.identity);
        assert!(page.table_identity.is_some());
        drop_table(&url, &table).await;
        f.mgr.close_workspace(&ws).await.unwrap();
    }
}

/// The grid's write paths are refused before anything is sent: no row changes.
#[tokio::test]
async fn changes_apply_refused_on_clickhouse() {
    use tablemax_lib::driver::dml::{EditValue, RowChange, RowKey};
    use tablemax_lib::error::ErrorKind;
    use tablemax_lib::value::CellValue;
    for url in common::clickhouse_urls() {
        let f = fixture(&url, Some("tablemax_test".into())).await;
        let ws = f.mgr.open_workspace(&f.id, None, None, None).await.unwrap().workspace_id;
        let table = format!("tmx_ch_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        create(&url, &table).await;
        let obj = table_ref(&table);
        let key = RowKey(vec![("id".into(), CellValue::Int(1))]);
        let changes = vec![
            RowChange::Insert {
                values: vec![("id".into(), EditValue::Text("9".into()))],
            },
            RowChange::Delete { key: key.clone() },
        ];
        let refused = |e: tablemax_lib::error::AppError| {
            assert_eq!(
                (e.kind, e.message.as_str()),
                (ErrorKind::Invalid, "not supported by this connection")
            );
        };
        refused(f.mgr.changes_apply(&ws, &obj, &changes, true).await.unwrap_err());
        refused(f.mgr.changes_apply(&ws, &obj, &changes, false).await.unwrap_err());
        refused(f.mgr.changes_preview(&ws, &obj, &changes).await.unwrap_err());
        refused(f.mgr.cell_value(&ws, &obj, &key, "id").await.unwrap_err());
        let count = f
            .mgr
            .table_count(&ws, &obj, &[], FilterCombine::And, 100)
            .await
            .unwrap();
        assert_eq!(count, RowCount::Exact(3), "nothing was written");
        drop_table(&url, &table).await;
        f.mgr.close_workspace(&ws).await.unwrap();
    }
}

/// Safe mode on a `prod` connection (default mode: confirm writes): a SQL tab's read runs
/// at once, a write (`ALTER … DELETE`) is refused until confirmed, before anything is sent;
/// the statements that ran are in the history.
#[tokio::test]
async fn execute_batch_on_prod_confirms_clickhouse_writes_only() {
    use std::sync::Mutex;
    use tablemax_lib::error::ErrorKind;
    use tablemax_lib::manager::ExecEvent;
    for url in common::clickhouse_urls() {
        let f = fixture_tagged(&url, Some("tablemax_test".into()), EnvTag::Prod).await;
        let ws = f.mgr.open_workspace(&f.id, None, None, None).await.unwrap().workspace_id;
        let table = format!("tmx_ch_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
        create(&url, &table).await;
        let sid = f.mgr.open_sql_session(&ws).await.unwrap();
        let batch = |sql: String, confirmed: bool| {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = {
                let events = events.clone();
                move |e: ExecEvent| {
                    let s = match &e {
                        ExecEvent::StatementStarted { index } => format!("started{index}"),
                        ExecEvent::StatementFinished { index, .. } => format!("finished{index}"),
                        ExecEvent::StatementFailed { index, error, .. } => {
                            format!("failed{index}:{:?}:{}", error.kind, error.message)
                        }
                        ExecEvent::BatchFinished { cancelled } => format!("batch:{cancelled}"),
                    };
                    events.lock().unwrap().push(s);
                }
            };
            let (mgr, sid) = (&f.mgr, sid.clone());
            async move {
                let r = mgr.execute_batch(&sid, vec![sql], confirmed, sink).await.map_err(|e| e.kind);
                let got = events.lock().unwrap().clone();
                (r, got)
            }
        };
        let select = format!("SELECT count() AS n FROM tablemax_test.{table}");
        let (r, events) = batch(select.clone(), false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        let delete = format!("ALTER TABLE tablemax_test.{table} DELETE WHERE id = 1");
        let (r, events) = batch(delete.clone(), false).await;
        assert_eq!(r, Err(ErrorKind::ConfirmationRequired));
        assert!(events.is_empty(), "nothing ran: {events:?}");
        let count = f
            .mgr
            .table_count(&ws, &table_ref(&table), &[], FilterCombine::And, 100)
            .await
            .unwrap();
        assert_eq!(count, RowCount::Exact(3), "nothing was deleted");
        let (r, events) = batch(delete.clone(), true).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        // The history keeps what ran (it is written off the response path).
        let mut sqls = Vec::new();
        for _ in 0..40 {
            sqls = f
                .mgr
                .history_list(&f.id, None, 10)
                .await
                .unwrap()
                .into_iter()
                .map(|h| h.sql)
                .collect();
            if sqls.len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(sqls.contains(&select) && sqls.contains(&delete), "{sqls:?}");
        drop_table(&url, &table).await;
        f.mgr.close_workspace(&ws).await.unwrap();
    }
}

/// #643: a `SET` in a SQL tab stays in force for the later requests of the tab's server
/// session (verified here: a later read sees the value), so on a protected connection it
/// asks for confirmation, and so does every statement of that session after it, in the
/// same batch and in later ones, until a new SQL tab session. A statement before it in the
/// batch is not concerned.
#[tokio::test]
async fn a_set_in_a_sql_tab_asks_for_every_later_statement() {
    use std::sync::Mutex;
    use tablemax_lib::error::ErrorKind;
    use tablemax_lib::manager::ExecEvent;
    for url in common::clickhouse_urls() {
        let f = fixture_tagged(&url, Some("tablemax_test".into()), EnvTag::Prod).await;
        let ws = f
            .mgr
            .open_workspace(&f.id, None, None, None)
            .await
            .unwrap()
            .workspace_id;
        let sid = f.mgr.open_sql_session(&ws).await.unwrap();
        let batch = |sid: String, sqls: &[&str], confirmed: bool| {
            let sqls: Vec<String> = sqls.iter().map(|s| s.to_string()).collect();
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = {
                let events = events.clone();
                move |e: ExecEvent| {
                    let s = match &e {
                        ExecEvent::StatementStarted { index } => format!("started{index}"),
                        ExecEvent::StatementFinished { index, outcome } => {
                            let cell = outcome
                                .result
                                .as_ref()
                                .and_then(|r| r.rows.first())
                                .and_then(|r| r.first())
                                .map(|c| format!("{c:?}"))
                                .unwrap_or_default();
                            format!("finished{index}{cell}")
                        }
                        ExecEvent::StatementFailed { index, error, .. } => {
                            format!("failed{index}:{:?}:{}", error.kind, error.message)
                        }
                        ExecEvent::BatchFinished { cancelled } => format!("batch:{cancelled}"),
                    };
                    events.lock().unwrap().push(s);
                }
            };
            let mgr = &f.mgr;
            async move {
                let r = mgr
                    .execute_batch(&sid, sqls, confirmed, sink)
                    .await
                    .map_err(|e| (e.kind, e.message));
                let got = events.lock().unwrap().clone();
                (r, got)
            }
        };
        let read =
            "SELECT toString(toUInt8(getSetting('stream_like_engine_allow_direct_select'))) AS v";
        let set = "SET stream_like_engine_allow_direct_select = 1";
        let refused = |indices: &str| Err((ErrorKind::ConfirmationRequired, indices.to_string()));
        // A read runs at once; a SET and what follows it in the batch are to confirm.
        let (r, events) = batch(sid.clone(), &[read], false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0Text(\"0\")", "batch:false"]);
        let (r, events) = batch(sid.clone(), &[read, set, read], false).await;
        assert_eq!(r, refused("1,2"));
        assert!(events.is_empty(), "nothing ran: {events:?}");
        // Nothing ran: the session is as it was, a read still runs at once.
        let (r, _) = batch(sid.clone(), &[read], false).await;
        assert_eq!(r, Ok(()));
        // Confirmed, the SET changes what the next requests of the session read.
        let (r, events) = batch(sid.clone(), &[set], true).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0", "batch:false"]);
        let (r, events) = batch(sid.clone(), &[read], false).await;
        assert_eq!(r, refused("0"), "a read after a SET is to confirm");
        assert!(events.is_empty());
        let (r, events) = batch(sid.clone(), &["SELECT 1", "SHOW TABLES"], false).await;
        assert_eq!(r, refused("0,1"));
        assert!(events.is_empty());
        let (r, events) = batch(sid.clone(), &[read], true).await;
        assert_eq!(r, Ok(()));
        assert_eq!(
            events,
            ["started0", "finished0Text(\"1\")", "batch:false"],
            "the session's setting applies to a later read"
        );
        // A new SQL tab session starts clean.
        f.mgr.close_sql_session(&sid).await.unwrap();
        let fresh = f.mgr.open_sql_session(&ws).await.unwrap();
        let (r, events) = batch(fresh.clone(), &[read], false).await;
        assert_eq!(r, Ok(()));
        assert_eq!(events, ["started0", "finished0Text(\"0\")", "batch:false"]);
        f.mgr.close_workspace(&ws).await.unwrap();
    }
}
