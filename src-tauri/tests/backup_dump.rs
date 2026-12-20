//! The backup job (backup plan Task 7) against the test servers, with the pinned test tools
//! (`TABLEMAX_TEST_TOOLS_DIR`: pg_dump 16, mysqldump 8.0, mariadb-dump 10.11) as the only
//! tools. Each test creates its own account `tmx_bk_<n>` (the documented, deliberately
//! hostile fake password below) and database, fills it, backs it up through
//! `backup::job::start` into a temporary folder, and restores the file with the test
//! clients (`pg_restore`, `psql`, `mysql`, `mariadb`) into `tmx_bk_restore_<n>`, never with
//! the app's code. Everything is dropped at the end.

mod backup_support;
mod common;

use backup_support::*;
use std::io::Read;
use std::time::{Duration, Instant};
use common::params_from_url;
use tablemax_lib::backup::job::start;
use tablemax_lib::backup::BackupFormat;
use tablemax_lib::driver::DriverKind;
use tablemax_lib::driver::tls::{SslConfig, TlsState};
use tablemax_lib::error::ErrorKind;
use tablemax_lib::secrets::{SecretKey, SecretKind, SecretStore};
use tablemax_lib::store::PasswordMode;
use tablemax_lib::transfer::TransferEvent;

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
