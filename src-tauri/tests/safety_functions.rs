//! Safe mode and built-in functions with side effects (#374), on the real servers: on a
//! prod-tagged connection a query calling one needs a confirmation, and does not run
//! without it. Requires the test databases: `eval "$(bash scripts/test-dbs.sh env)"`.

mod common;

use std::sync::{Arc, Mutex};

use common::{mysql_urls, params_from_url, pg_urls};
use tablemax_lib::driver::tls::SslConfig;
use tablemax_lib::driver::{Dialect, DriverKind};
use tablemax_lib::error::{AppError, ErrorKind};
use tablemax_lib::manager::{ExecEvent, SessionManager};
use tablemax_lib::safety::{StatementClass, classify};
use tablemax_lib::secrets::MemorySecretStore;
use tablemax_lib::ssh::known_hosts::KnownHosts;
use tablemax_lib::store::{ConnectionConfig, ConnectionStore, EnvTag, PasswordMode};
use tablemax_lib::value::CellValue;

struct Fx {
    _dir: tempfile::TempDir,
    mgr: SessionManager,
}

fn fixture() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let store = ConnectionStore::open(&dir.path().join("app.db")).unwrap();
    let known_hosts = KnownHosts {
        system: None,
        app: dir.path().join("known_hosts"),
    };
    let mgr = SessionManager::new(
        Arc::new(store),
        Arc::new(MemorySecretStore::new()),
        known_hosts,
    );
    Fx { _dir: dir, mgr }
}

/// Saves a prod-tagged connection without an explicit safe mode (so: confirm writes)
/// and opens a workspace on it.
async fn prod_workspace(fx: &Fx, url: &str, kind: DriverKind) -> String {
    let p = params_from_url(url, kind);
    let cfg = ConnectionConfig {
        id: String::new(),
        name: "prod".into(),
        color: "swatch-1".into(),
        env_tag: EnvTag::Prod,
        kind,
        host: p.host.clone(),
        port: p.port,
        user: p.user.clone(),
        database: p.database.clone(),
        sqlite_path: None,
        password_mode: PasswordMode::Keyring,
        group: None,
        ssl: SslConfig::default(),
        ssh: None,
        safe_mode: None,
        mongo: None,
        redis: None,
    };
    let saved = fx
        .mgr
        .save_connection(cfg, p.password.clone(), None)
        .await
        .unwrap();
    fx.mgr
        .open_workspace(&saved.id, None, None, None)
        .await
        .unwrap()
        .workspace_id
}

/// What a batch did: the rows of each statement that finished (none for a statement
/// without a result), or its error.
type Ran = Vec<Result<Vec<Vec<CellValue>>, String>>;

async fn run(fx: &Fx, sid: &str, statements: &[&str], confirmed: bool) -> Result<Ran, AppError> {
    let ran: Arc<Mutex<Ran>> = Arc::default();
    let sink = {
        let ran = ran.clone();
        move |e: ExecEvent| match e {
            ExecEvent::StatementFinished { outcome, .. } => {
                let rows = outcome.result.map(|r| r.rows).unwrap_or_default();
                ran.lock().unwrap().push(Ok(rows));
            }
            ExecEvent::StatementFailed { error, .. } => {
                ran.lock().unwrap().push(Err(error.message));
            }
            _ => {}
        }
    };
    let owned = statements.iter().map(|s| s.to_string()).collect();
    fx.mgr.execute_batch(sid, owned, confirmed, sink).await?;
    Ok(std::mem::take(&mut *ran.lock().unwrap()))
}

/// An unconfirmed batch of one statement: it must be refused before anything runs.
async fn assert_needs_confirmation(fx: &Fx, sid: &str, sql: &str) {
    let err = run(fx, sid, &[sql], false)
        .await
        .expect_err(&format!("ran without a confirmation: {sql}"));
    assert_eq!(err.kind, ErrorKind::ConfirmationRequired, "{sql}");
    assert_eq!(err.message, "0", "{sql}");
}

/// The rows of a single statement that must succeed.
fn rows_of(sql: &str, mut ran: Ran) -> Vec<Vec<CellValue>> {
    match ran.pop() {
        Some(Ok(rows)) if ran.is_empty() => rows,
        last => panic!("{sql}: {last:?} after {ran:?}"),
    }
}

fn first_cell(rows: Vec<Vec<CellValue>>) -> Option<CellValue> {
    rows.into_iter().next()?.into_iter().next()
}

/// The rows of a single read, run without a confirmation.
async fn read_rows(fx: &Fx, sid: &str, sql: &str) -> Vec<Vec<CellValue>> {
    let ran = run(fx, sid, &[sql], false)
        .await
        .unwrap_or_else(|e| panic!("a read was refused: {sql}: {e:?}"));
    rows_of(sql, ran)
}

/// The first cell of a single read, run without a confirmation.
async fn read(fx: &Fx, sid: &str, sql: &str) -> CellValue {
    first_cell(read_rows(fx, sid, sql).await).unwrap_or_else(|| panic!("no row: {sql}"))
}

/// The first cell of a single statement run with the confirmation given.
async fn confirmed(fx: &Fx, sid: &str, sql: &str) -> Option<CellValue> {
    first_cell(rows_of(sql, run(fx, sid, &[sql], true).await.unwrap()))
}

/// Characters that look like spaces, or like nothing, and are not ASCII: no-break space,
/// next line, line separator, ideographic space, byte order mark.
const NOT_SPACES: [char; 5] = ['\u{a0}', '\u{85}', '\u{2028}', '\u{3000}', '\u{feff}'];

fn int(cell: &CellValue) -> i64 {
    match cell {
        CellValue::Int(n) => *n,
        CellValue::Bool(b) => i64::from(*b),
        other => panic!("not an integer: {other:?}"),
    }
}

/// The issue's case: `SELECT pg_terminate_backend(pid)` and `pg_cancel_backend(pid)` on a
/// prod connection. The targeted session stays alive until the user confirms.
#[tokio::test]
async fn pg_terminate_and_cancel_backend_need_confirmation_on_prod() {
    for url in pg_urls() {
        let fx = fixture();
        let ws = prod_workspace(&fx, &url, DriverKind::Postgres).await;
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let victim = fx.mgr.open_sql_session(&ws).await.unwrap();
        let pid = int(&read(&fx, &victim, "select pg_backend_pid()").await);
        let alive = format!("select count(*) from pg_stat_activity where pid = {pid}");
        assert_eq!(int(&read(&fx, &sid, &alive).await), 1, "{url}");

        for sql in [
            format!("SELECT pg_terminate_backend({pid})"),
            format!("SELECT pg_cancel_backend({pid})"),
            format!("select pg_catalog.\"pg_terminate_backend\" /* now */ ({pid})"),
            format!("with k as (select pg_terminate_backend({pid}) as done) select * from k"),
            format!(
                "select * from pg_stat_activity where pid = {pid} and pg_terminate_backend(pid)"
            ),
            // Attribute notation: PostgreSQL calls f(x) for x.f, without a parenthesis.
            format!("select ({pid}).pg_terminate_backend"),
            format!("select ({pid}).\"pg_cancel_backend\""),
            format!("select (pid).pg_cancel_backend from pg_stat_activity where pid = {pid}"),
            format!("select pid.pg_terminate_backend from pg_stat_activity where pid = {pid}"),
            format!("select ({pid}) . U&\"pg\\005fterminate_backend\""),
        ] {
            assert_needs_confirmation(&fx, &sid, &sql).await;
        }
        // Nothing of the refused batches ran: the other session is still there, and works.
        assert_eq!(int(&read(&fx, &sid, &alive).await), 1, "{url}");
        assert_eq!(int(&read(&fx, &victim, "select 41 + 1").await), 42, "{url}");

        // In a batch, only the call is to confirm.
        let terminate = format!("SELECT pg_terminate_backend({pid})");
        let err = run(
            &fx,
            &sid,
            &["select 1", terminate.as_str(), "select 2"],
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConfirmationRequired);
        assert_eq!(err.message, "1");

        // Confirmed, it runs: the attribute notation is a real call.
        let done = confirmed(&fx, &sid, &format!("select ({pid}).pg_terminate_backend")).await;
        assert_eq!(done, Some(CellValue::Bool(true)), "{url}");
    }
}

/// Sequences, advisory locks and settings on a prod connection: refused calls change
/// nothing, readers of the same families run without a confirmation.
#[tokio::test]
async fn pg_sequence_lock_and_setting_calls_need_confirmation_on_prod() {
    for url in pg_urls() {
        let fx = fixture();
        let ws = prod_workspace(&fx, &url, DriverKind::Postgres).await;
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let seq = common::unique_schema();
        confirmed(&fx, &sid, &format!("create temporary sequence \"{seq}\"")).await;
        let key = i64::from(std::process::id()) * 1000 + 374;
        let held = format!(
            "select count(*) from pg_locks where locktype = 'advisory' \
             and pid = pg_backend_pid() and ((classid::bigint << 32) | objid::bigint) = {key}"
        );

        for sql in [
            format!("select nextval('{seq}')"),
            format!("select setval('{seq}', 500)"),
            format!("select pg_advisory_lock({key})"),
            format!("select pg_try_advisory_lock({key})"),
            "select set_config('application_name', 'issue-374', false)".to_string(),
            // Attribute notation.
            format!("select ('{seq}'::regclass).nextval"),
            format!("select ({key}::bigint).pg_advisory_lock"),
            format!("select ({key}::bigint).\"pg_try_advisory_lock\""),
        ] {
            assert_needs_confirmation(&fx, &sid, &sql).await;
        }
        assert_eq!(int(&read(&fx, &sid, &held).await), 0, "{url}");
        assert_eq!(
            read(
                &fx,
                &sid,
                "select current_setting('application_name') = 'issue-374'"
            )
            .await,
            CellValue::Bool(false),
            "{url}"
        );
        // The refused nextval and setval did not touch the sequence: its first value
        // is still to come.
        let first = confirmed(&fx, &sid, &format!("select nextval('{seq}')")).await;
        assert_eq!(first.as_ref().map(int), Some(1), "{url}");
        assert_eq!(
            int(&read(&fx, &sid, &format!("select currval('{seq}')")).await),
            1,
            "{url}"
        );
        // The attribute notation is a real call: confirmed, it advances the sequence
        // and takes the lock.
        let second = confirmed(&fx, &sid, &format!("select ('{seq}'::regclass).nextval")).await;
        assert_eq!(second.as_ref().map(int), Some(2), "{url}");

        confirmed(
            &fx,
            &sid,
            &format!("select ({key}::bigint).pg_advisory_lock"),
        )
        .await;
        assert_eq!(int(&read(&fx, &sid, &held).await), 1, "{url}");
        // A non-ASCII "space" or a byte order mark is an identifier character for
        // PostgreSQL, as the classifier reads it: these are column aliases, not `INTO`
        // (it would be a syntax error) or a skipped mark.
        for c in NOT_SPACES {
            let alias = format!("select 7 as a{c}into, 8 as {c}update");
            assert_eq!(int(&read(&fx, &sid, &alias).await), 7, "{url}: {c:?}");
        }
        assert_needs_confirmation(&fx, &sid, &format!("select pg_advisory_unlock({key})")).await;
        assert_eq!(int(&read(&fx, &sid, &held).await), 1, "{url}");
        confirmed(&fx, &sid, "select pg_advisory_unlock_all()").await;
    }
}

/// Volatile built-in functions reviewed as having no side effect worth a confirmation
/// (the rule: `src/safety/side_effects.rs`), from the function catalogs of PostgreSQL 12
/// to 19 and of the development branch, and from a live PostgreSQL 16. A volatile
/// function that is neither here nor classified as a write fails the test below: a new
/// PostgreSQL version in the matrix asks for a review of what it adds.
const PG_REVIEWED_HARMLESS: &[&str] = &[
    // Not callable from a query: trigger functions, access method and TABLESAMPLE handlers.
    "RI_FKey_cascade_del",
    "RI_FKey_cascade_upd",
    "RI_FKey_check_ins",
    "RI_FKey_check_upd",
    "RI_FKey_noaction_del",
    "RI_FKey_noaction_upd",
    "RI_FKey_restrict_del",
    "RI_FKey_restrict_upd",
    "RI_FKey_setdefault_del",
    "RI_FKey_setdefault_upd",
    "RI_FKey_setnull_del",
    "RI_FKey_setnull_upd",
    "bernoulli",
    "brinhandler",
    "bthandler",
    "ginhandler",
    "gisthandler",
    "hashhandler",
    "heap_tableam_handler",
    "spghandler",
    "suppress_redundant_updates_trigger",
    "system",
    "tsvector_update_trigger",
    "tsvector_update_trigger_column",
    "unique_key_recheck",
    // Same, created by initdb rather than listed in pg_proc.dat: the snowball dictionary
    // support functions and the PL/pgSQL handlers.
    "dsnowball_init",
    "dsnowball_lexize",
    "plpgsql_call_handler",
    "plpgsql_inline_handler",
    "plpgsql_validator",
    // A new value at each call (clocks, random numbers, identifiers), nothing stored.
    // `pg_nextoid` uses up an OID, as `txid_current` (stable for the engine) uses up a
    // transaction id.
    "array_sample",
    "array_shuffle",
    "clock_timestamp",
    "current_query",
    "gen_random_uuid",
    "pg_nextoid",
    "random",
    "random_normal",
    "timeofday",
    "timezone",
    "uuidv4",
    "uuidv7",
    // State private to the session: the random seed, statistics snapshots, cursor and large
    // object descriptor positions, the last sequence value it read, a snapshot export that
    // ends with its transaction.
    "currval",
    "cursor_to_xml",
    "cursor_to_xmlschema",
    "lastval",
    "lo_close",
    "lo_lseek",
    "lo_lseek64",
    "lo_open",
    "lo_tell",
    "lo_tell64",
    "pg_export_snapshot",
    "pg_stat_clear_snapshot",
    "pg_stat_force_next_flush",
    "setseed",
    // Waits.
    "pg_sleep",
    "pg_sleep_for",
    "pg_sleep_until",
    // Readers: large objects, sizes, WAL and recovery positions, control data, locks,
    // statistics, configuration files, server files and directories (sensitive, but reads:
    // safe mode confirms writes).
    "amvalidate",
    "currtid",
    "currtid2",
    "lo_get",
    "loread",
    "pg_available_wal_summaries",
    "pg_blocking_pids",
    "pg_collation_actual_version",
    "pg_control_checkpoint",
    "pg_control_init",
    "pg_control_recovery",
    "pg_control_system",
    "pg_current_logfile",
    "pg_current_wal_flush_lsn",
    "pg_current_wal_insert_lsn",
    "pg_current_wal_lsn",
    "pg_database_collation_actual_version",
    "pg_database_size",
    "pg_get_aios",
    "pg_get_backend_memory_contexts",
    "pg_get_dsm_registry_allocations",
    "pg_get_loaded_modules",
    "pg_get_multixact_members",
    "pg_get_multixact_stats",
    "pg_get_sequence_data",
    "pg_get_shmem_allocations",
    "pg_get_shmem_allocations_numa",
    "pg_get_wait_events",
    "pg_get_wal_replay_pause_state",
    "pg_get_wal_resource_managers",
    "pg_get_wal_summarizer_state",
    "pg_hba_file_rules",
    "pg_ident_file_mappings",
    "pg_indexes_size",
    "pg_is_in_backup",
    "pg_is_in_recovery",
    "pg_is_wal_replay_paused",
    "pg_isolation_test_session_is_blocked",
    "pg_jit_available",
    "pg_last_committed_xact",
    "pg_last_wal_receive_lsn",
    "pg_last_wal_replay_lsn",
    "pg_last_xact_replay_timestamp",
    "pg_lock_status",
    "pg_ls_archive_statusdir",
    "pg_ls_dir",
    "pg_ls_logdir",
    "pg_ls_logicalmapdir",
    "pg_ls_logicalsnapdir",
    "pg_ls_replslotdir",
    "pg_ls_summariesdir",
    "pg_ls_tmpdir",
    "pg_ls_waldir",
    "pg_notification_queue_usage",
    "pg_partition_ancestors",
    "pg_partition_tree",
    "pg_prepared_xact",
    "pg_read_binary_file",
    "pg_read_file",
    "pg_read_file_old",
    "pg_relation_size",
    "pg_replication_origin_progress",
    "pg_replication_origin_session_is_setup",
    "pg_replication_origin_session_progress",
    "pg_safe_snapshot_blocking_pids",
    "pg_sequence_last_value",
    "pg_show_all_file_settings",
    "pg_show_replication_origin_status",
    "pg_stat_file",
    "pg_stat_get_backend_io",
    "pg_stat_get_backend_lock",
    "pg_stat_get_backend_wal",
    "pg_stat_get_io",
    "pg_stat_get_kind_info",
    "pg_stat_get_lock",
    "pg_stat_get_recovery_prefetch",
    "pg_stat_get_xact_blocks_fetched",
    "pg_stat_get_xact_blocks_hit",
    "pg_stat_get_xact_function_calls",
    "pg_stat_get_xact_function_self_time",
    "pg_stat_get_xact_function_total_time",
    "pg_stat_get_xact_idx_blocks_fetched",
    "pg_stat_get_xact_idx_blocks_hit",
    "pg_stat_get_xact_idx_numscans",
    "pg_stat_get_xact_idx_tuples_fetched",
    "pg_stat_get_xact_idx_tuples_returned",
    "pg_stat_get_xact_numscans",
    "pg_stat_get_xact_tuples_deleted",
    "pg_stat_get_xact_tuples_fetched",
    "pg_stat_get_xact_tuples_hot_updated",
    "pg_stat_get_xact_tuples_inserted",
    "pg_stat_get_xact_tuples_newpage_updated",
    "pg_stat_get_xact_tuples_returned",
    "pg_stat_get_xact_tuples_updated",
    "pg_stat_have_stats",
    "pg_table_size",
    "pg_tablespace_size",
    "pg_total_relation_size",
    "pg_wal_summary_contents",
    "pg_xact_commit_timestamp",
    "pg_xact_commit_timestamp_origin",
    "pg_xact_status",
    "txid_status",
];

/// Checks the PostgreSQL list against the engine instead of memory: every volatile
/// function of `pg_catalog` (the engine's own "may have side effects" mark) is either
/// a write for the classifier or reviewed above.
#[tokio::test]
async fn pg_volatile_builtins_are_writes_or_reviewed() {
    for url in pg_urls() {
        let fx = fixture();
        let ws = prod_workspace(&fx, &url, DriverKind::Postgres).await;
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let names: Vec<String> = read_rows(
            &fx,
            &sid,
            "select distinct proname::text from pg_proc \
             where pronamespace = 'pg_catalog'::regnamespace and provolatile = 'v' order by 1",
        )
        .await
        .into_iter()
        .map(|row| match row.into_iter().next() {
            Some(CellValue::Text(name)) => name,
            other => panic!("{other:?}"),
        })
        .collect();
        assert!(names.len() > 50, "{url}: {names:?}");
        let unreviewed: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|name| {
                classify(Dialect::Postgres, &format!("select {name}()")) == StatementClass::Read
                    && !PG_REVIEWED_HARMLESS.contains(name)
            })
            .collect();
        assert!(
            unreviewed.is_empty(),
            "{url}: volatile pg_catalog functions neither listed in safety/side_effects.rs \
             nor reviewed in PG_REVIEWED_HARMLESS: {unreviewed:?}"
        );
        let stale: Vec<&&str> = PG_REVIEWED_HARMLESS
            .iter()
            .filter(|name| {
                classify(Dialect::Postgres, &format!("select {name}()")) == StatementClass::Write
            })
            .collect();
        assert!(
            stale.is_empty(),
            "reviewed as harmless, yet listed: {stale:?}"
        );
    }
}

/// MySQL and MariaDB named locks on a prod connection.
#[tokio::test]
async fn mysql_named_lock_calls_need_confirmation_on_prod() {
    for (index, url) in mysql_urls().iter().enumerate() {
        let kind = if index == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        let fx = fixture();
        let ws = prod_workspace(&fx, url, kind).await;
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        let lock = common::unique_schema();
        let free = format!("select is_free_lock('{lock}')");

        for sql in [
            format!("SELECT GET_LOCK('{lock}', 0)"),
            format!("select `get_lock` /* now */ ('{lock}', 0)"),
            format!("select * from (select get_lock('{lock}', 0) as got) t"),
            format!("select /*!50000 get_lock('{lock}', 0) */"),
            format!("show databases where get_lock('{lock}', 0) = 1"),
            format!("explain select get_lock('{lock}', 0)"),
            // A server runs some executable comments and skips others (#51).
            format!("select get_lock /*!999999 x */ /*! ( */ '{lock}', 0)"),
            format!("select get_lock /*M! x */ /*! ( */ '{lock}', 0)"),
            format!("select get_lock /*!999999 x */ /*M! ( */ '{lock}', 0)"),
            format!("select /*! get_lock */ /*!999999 x */ ('{lock}', 0)"),
            "select release_all_locks()".to_string(),
        ] {
            assert_needs_confirmation(&fx, &sid, &sql).await;
        }
        assert_eq!(int(&read(&fx, &sid, &free).await), 1, "{url}");

        let got = confirmed(&fx, &sid, &format!("SELECT GET_LOCK('{lock}', 0)")).await;
        assert_eq!(got.as_ref().map(int), Some(1), "{url}");
        assert_eq!(int(&read(&fx, &sid, &free).await), 0, "{url}");
        assert_needs_confirmation(&fx, &sid, &format!("select release_lock('{lock}')")).await;
        assert_eq!(int(&read(&fx, &sid, &free).await), 0, "{url}");
        let released = confirmed(&fx, &sid, &format!("select release_lock('{lock}')")).await;
        assert_eq!(released.as_ref().map(int), Some(1), "{url}");
    }
}

/// A single-byte client character set makes a space of one byte of some non-ASCII
/// characters (0xA0 in latin1: the second byte of `à` and of U+00A0), so what is one
/// name for the classifier and for a UTF-8 session is a name, a space and a keyword.
#[tokio::test]
async fn mysql_words_cut_by_a_single_byte_charset_need_confirmation_on_prod() {
    for (index, url) in mysql_urls().iter().enumerate() {
        let kind = if index == 0 {
            DriverKind::MySql
        } else {
            DriverKind::MariaDb
        };
        let fx = fixture();
        let ws = prod_workspace(&fx, url, kind).await;
        let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
        // With the driver's UTF-8 session these characters are part of the alias (a
        // space there would be a syntax error).
        for c in NOT_SPACES.into_iter().chain(['\u{e0}']) {
            let alias = format!("select 7 as a{c}b, 8 as {c}c");
            assert_eq!(int(&read(&fx, &sid, &alias).await), 7, "{url}: {c:?}");
        }

        confirmed(&fx, &sid, "set names latin1").await;
        let write = "select 1 as a\u{e0}into @issue374v";
        assert_needs_confirmation(&fx, &sid, write).await;
        assert_needs_confirmation(&fx, &sid, "select 2 as a\u{a0}into @issue374v").await;
        assert_eq!(
            int(&read(&fx, &sid, "select @issue374v is null").await),
            1,
            "{url}"
        );
        // Confirmed, it still does not run: under a client character set other than UTF-8
        // the driver refuses a statement that is not ASCII (#51). The server would read
        // this one as `… AS aÃ INTO @issue374v`.
        let ran = run(&fx, &sid, &[write], true).await.unwrap();
        assert!(
            matches!(&ran[..], [Err(m)] if m.contains("only ASCII statements")),
            "{url}: {ran:?}"
        );
        assert_eq!(
            int(&read(&fx, &sid, "select @issue374v is null").await),
            1,
            "{url}"
        );
    }
}

/// MariaDB sequences: `NEXTVAL(seq)`, `NEXT VALUE FOR seq` and `SETVAL` on a prod
/// connection (MySQL has no sequences).
#[tokio::test]
async fn mariadb_sequence_calls_need_confirmation_on_prod() {
    let urls = mysql_urls();
    let url = urls.get(1).expect("the MariaDB url is the second one");
    let fx = fixture();
    let ws = prod_workspace(&fx, url, DriverKind::MariaDb).await;
    let sid = fx.mgr.open_sql_session(&ws).await.unwrap();
    let seq = common::unique_schema();
    confirmed(&fx, &sid, &format!("create sequence `{seq}`")).await;

    for sql in [
        format!("select nextval(`{seq}`)"),
        format!("select next value for `{seq}`"),
        format!("select NEXT /* one */ VALUE FOR `{seq}`"),
        format!("select setval(`{seq}`, 500)"),
    ] {
        assert_needs_confirmation(&fx, &sid, &sql).await;
    }
    // None of them ran: the sequence still gives its first value.
    let first = confirmed(&fx, &sid, &format!("select next value for `{seq}`")).await;
    let lastval = read(&fx, &sid, &format!("select lastval(`{seq}`)")).await;
    confirmed(&fx, &sid, &format!("drop sequence `{seq}`")).await;
    assert_eq!(first.as_ref().map(int), Some(1));
    assert_eq!(int(&lastval), 1);
}
