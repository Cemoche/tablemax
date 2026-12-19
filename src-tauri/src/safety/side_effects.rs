//! Built-in functions with side effects: a query calling one is a write for safe mode
//! (`SELECT pg_terminate_backend(…)` is not a read).
//!
//! # The rule
//!
//! A read / write classifier cannot know what every function does, so this is a
//! curated deny-list per dialect, not an analysis. A function is listed when the
//! engine's documentation says that calling it does one of these:
//!
//! 1. changes stored data or objects: sequences, large objects, statistics, replication
//!    slots and origins, indexes, catalogs, WAL records;
//! 2. acts on other sessions or on the server: ends or cancels a backend, reloads the
//!    configuration, rotates a log, promotes a standby, starts a backup, resets shared
//!    counters, reconfigures replication;
//! 3. takes or releases a lock other sessions can wait on (advisory and named locks),
//!    as `LOCK` and `SELECT … FOR UPDATE` already are;
//! 4. changes session settings the way `SET` does (`SET` is a write);
//! 5. writes a file on the server, or loads code into it;
//! 6. runs SQL given as text, which this classifier cannot read, or sends something to
//!    another system (notifications, remote servers).
//! 7. ClickHouse only: reaches outside the server's databases, to a file of the server or
//!    to another server. There the *server* is the one that connects or reads, for any
//!    user allowed to run a `SELECT` (`readonly = 1` does not stop these functions,
//!    verified on 25.8), and the classifier calls every table function that does the
//!    same a write (`safety/clickhouse.rs`): one unconfirmed read must not be a request
//!    to an internal address or a copy of the server's files.
//!
//! Not listed, on purpose:
//! - functions that only read, even sensitive things (`pg_read_file`, `pg_ls_dir`,
//!   `LOAD_FILE`, `current_setting`, `currval`): safe mode confirms writes, it is not
//!   an access control;
//! - functions that only wait or use CPU (`pg_sleep`, `SLEEP`, `BENCHMARK`,
//!   `SOURCE_POS_WAIT`…): a slow query does the same and can be cancelled;
//! - functions whose effect stays private to the session and changes no setting
//!   (`setseed`, `LAST_INSERT_ID(n)`, `pg_stat_clear_snapshot`, MySQL `@v := …`), or
//!   that only use up an identifier nobody reads (`txid_current`).
//!
//! # Limits
//!
//! - **User-defined functions are reads.** `SELECT my_function()` may write anything;
//!   only the engines know. The same goes for extensions and plugins beyond the ones
//!   listed here, and for user-defined operators and casts.
//! - The lists were written from the engines' own catalogs where they have one, and
//!   from their documentation otherwise: every volatile function of PostgreSQL 12 to
//!   19 (`pg_proc.dat`) was reviewed, with the names older versions gave some of them;
//!   the native functions of MySQL 5.7 and 8.4 and of MariaDB 11.4 and 11.8
//!   (`sql/item_create.cc`) and MySQL 8.4's loadable function reference; the function
//!   and pragma lists of SQLite 3.46 (its `SQLITE_DIRECTONLY` functions rechecked on
//!   3.54). A function added by a later version is a read
//!   until it is added here.
//!   Tests fail when a tested PostgreSQL server has a volatile `pg_catalog` function
//!   that is neither listed nor reviewed as harmless (`tests/safety_functions.rs`), and
//!   when the bundled SQLite has a `SQLITE_DIRECTONLY` function or a `pragma_…`
//!   function taking an argument that is not covered (`tests/safety.rs`). MySQL and
//!   MariaDB have no such catalog to test against.
//!   ClickHouse's list was written from `system.functions` of 25.8.33 (names and
//!   descriptions, with the functions reference) and each entry tried on that server
//!   with `readonly = 1`; `tests/clickhouse_safety_fuzz.rs` fails when one of them is
//!   gone from the tested server. Not listed there: `sleep`, `sleepEachRow`, `throwIf`
//!   (they only wait or fail), `getMacro`, `getSetting`, `filesystemAvailable` and the
//!   other readers of the server's own state, `dictGet…` and `joinGet` (they read
//!   objects whose source their owner chose), `logTrace` (a line in the server log,
//!   behind `allow_introspection_functions`).
//!   SQL Server's list is short because T-SQL functions cannot change the database
//!   (procedures do, and a procedure only runs through `EXEC`, which is a write as a
//!   statement: `safety/tsql.rs`). It was written from the Transact-SQL reference alone
//!   and has not been checked against a server.
//! - Matching is by name only (see `calls_side_effect_function` in `safety.rs`): a user
//!   function named like a listed one asks for a confirmation too. In PostgreSQL so does
//!   a column or a relation named like one after a `.` (`t.setval`), because `x.f` calls
//!   `f(x)` there.

use crate::driver::Dialect;

/// Names of one dialect: whole names, and prefixes of families that are listed as a
/// whole. Lowercase, compared without case.
struct Names {
    exact: &'static [&'static str],
    prefixes: &'static [&'static str],
}

/// True when `name` (any case) is a listed function of `dialect`.
pub(super) fn is_listed(dialect: Dialect, name: &str) -> bool {
    let names = match dialect {
        Dialect::Postgres => &POSTGRES,
        Dialect::MySql => &MYSQL,
        Dialect::Sqlite => &SQLITE,
        Dialect::SqlServer => &SQLSERVER,
        Dialect::ClickHouse => &CLICKHOUSE,
    };
    names.exact.iter().any(|n| name.eq_ignore_ascii_case(n))
        || names.prefixes.iter().any(|p| {
            name.as_bytes()
                .get(..p.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(p.as_bytes()))
        })
}

/// Listed names that act without a `(`: SQLite table-valued functions can be read as
/// plain tables (`SELECT * FROM pragma_optimize`).
pub(super) fn bare(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Sqlite => SQLITE_TABLE_VALUED,
        Dialect::Postgres | Dialect::MySql | Dialect::SqlServer | Dialect::ClickHouse => &[],
    }
}

/// PostgreSQL (the number is the rule above). Sources: the volatile functions of
/// `pg_proc.dat` (the engine's own "may have side effects" mark; no function with such
/// a name is marked otherwise), read with "System Administration Functions", "Sequence
/// Manipulation Functions", "Server-Side Functions" of large objects, "Statistics
/// Functions", `NOTIFY`, "XML Functions", "Text Search Functions" and the contrib
/// modules' pages.
const POSTGRES: Names = Names {
    exact: &[
        // 1. Sequences: both change the sequence for everyone, outside any transaction.
        "nextval",
        "setval",
        // 1. Large objects (`lo_get` and `loread` only read; `lo_import` also reads a
        //    server file).
        "lo_creat",
        "lo_create",
        "lo_from_bytea",
        "lo_import",
        "lo_put",
        "lo_truncate",
        "lo_truncate64",
        "lo_unlink",
        "lowrite",
        // 1. Replication slots (the `pg_create_…`, `pg_copy_…` and `pg_logical_…`
        //    families are prefixes below).
        "pg_drop_replication_slot",
        "pg_replication_slot_advance",
        "pg_sync_replication_slots",
        // 1. Replication origins, name by name: the family has readers, and a prefix
        //    would also take the `pg_replication_origin_status` view after a `.`.
        "pg_replication_origin_advance",
        "pg_replication_origin_create",
        "pg_replication_origin_drop",
        "pg_replication_origin_session_reset",
        "pg_replication_origin_session_setup",
        "pg_replication_origin_xact_reset",
        "pg_replication_origin_xact_setup",
        // 1. Index maintenance: rewrites index pages.
        "brin_desummarize_range",
        "brin_summarize_new_values",
        "brin_summarize_range",
        "gin_clean_pending_list",
        // 1. Catalogs and planner statistics.
        "pg_clear_attribute_stats",
        "pg_clear_extended_stats",
        "pg_clear_relation_stats",
        "pg_extension_config_dump",
        "pg_import_system_collations",
        "pg_restore_attribute_stats",
        "pg_restore_extended_stats",
        "pg_restore_relation_stats",
        // 1. contrib: pg_visibility and pg_surgery change table storage.
        "heap_force_freeze",
        "heap_force_kill",
        "pg_truncate_visibility_map",
        // 2. Other sessions.
        "pg_cancel_backend",
        "pg_log_backend_memory_contexts",
        "pg_terminate_backend",
        // 2. The server: configuration, logs, WAL, backup, recovery (with the names
        //    used before PostgreSQL 10 and 15).
        "pg_backup_start",
        "pg_backup_stop",
        "pg_log_standby_snapshot",
        "pg_promote",
        "pg_reload_conf",
        "pg_rotate_logfile",
        "pg_rotate_logfile_old",
        "pg_start_backup",
        "pg_stop_backup",
        "pg_switch_wal",
        "pg_switch_xlog",
        "pg_wal_replay_pause",
        "pg_wal_replay_resume",
        "pg_xlog_replay_pause",
        "pg_xlog_replay_resume",
        // 2. Cluster-wide: data checksums switched while the server runs (PostgreSQL
        //    development branch), and the pinned OID limit of initdb.
        "pg_disable_data_checksums",
        "pg_enable_data_checksums",
        "pg_stop_making_pinned_objects",
        // 2. contrib: pg_stat_statements counters are shared by every session.
        "pg_stat_statements_reset",
        // 4. Session settings, like `SET` (`current_setting` only reads).
        "set_config",
        // 5. Server files: `lo_export` writes one; adminpack (up to PostgreSQL 16)
        //    writes, renames and deletes them, and rotates the log.
        "lo_export",
        "pg_file_rename",
        "pg_file_sync",
        "pg_file_unlink",
        "pg_file_write",
        "pg_logfile_rotate",
        // 6. Notifications reach every listening session.
        "pg_notify",
        // 6. SQL given as text: the query runs inside the function. Core functions,
        //    then contrib tablefunc and xml2.
        "query_to_xml",
        "query_to_xml_and_xmlschema",
        "query_to_xmlschema",
        "ts_rewrite",
        "ts_stat",
        "connectby",
        "xpath_table",
    ],
    prefixes: &[
        // 3. Advisory locks: session and transaction level, try and unlock variants.
        "pg_advisory_",
        "pg_try_advisory_",
        // 1. `pg_create_restore_point`, `pg_create_physical_replication_slot`,
        //    `pg_create_logical_replication_slot`; `pg_copy_…_replication_slot`.
        "pg_create_",
        "pg_copy_",
        // 1. Logical decoding: `pg_logical_slot_get_changes` consumes the changes (the
        //    `peek` variants do not, but hold the slot), `pg_logical_emit_message`
        //    writes to the WAL.
        "pg_logical_",
        // 2. `pg_stat_reset`, `pg_stat_reset_shared`, `…_single_table_counters`,
        //    `…_slru`, `…_replication_slot`, `…_subscription_stats`, `…_backend_stats`.
        "pg_stat_reset",
        // 1. Only usable during pg_upgrade, where they set the next OIDs.
        "binary_upgrade_",
        // 6. contrib dblink: SQL on another server (or back on this one); contrib
        //    tablefunc `crosstab`, `crosstab2`…: SQL given as text.
        "dblink",
        "crosstab",
    ],
};

/// MySQL and MariaDB. Sources: the native function tables of both servers
/// (`sql/item_create.cc`), where only the named locks have a side effect; MySQL's
/// "Loadable Function Reference" for what plugins and components add; MariaDB
/// "SEQUENCE" and the Spider and Mroonga function pages.
const MYSQL: Names = Names {
    exact: &[
        // 1. MariaDB sequences (also `NEXT VALUE FOR seq` and `seq.nextval`, handled by
        //    the classifier; `LASTVAL` only reads).
        "nextval",
        "setval",
        // 3. Named locks, the locking service and version token locks.
        "get_lock",
        "release_all_locks",
        "release_lock",
        "service_get_read_locks",
        "service_get_write_locks",
        "service_release_locks",
        "version_tokens_lock_exclusive",
        "version_tokens_lock_shared",
        "version_tokens_unlock",
        // 2. Group Replication configuration (the two `…_get_…` functions only read).
        "group_replication_disable_member_action",
        "group_replication_enable_member_action",
        "group_replication_reset_member_actions",
        "group_replication_set_as_primary",
        "group_replication_set_communication_protocol",
        "group_replication_set_write_concurrency",
        "group_replication_switch_to_multi_primary_mode",
        "group_replication_switch_to_single_primary_mode",
        // 2. Server-wide plugin and component state: version tokens, keyring, audit
        //    log, firewall, query rewriter, data masking dictionaries.
        "version_tokens_delete",
        "version_tokens_edit",
        "version_tokens_set",
        "keyring_aws_rotate_cmk",
        "keyring_aws_rotate_keys",
        "keyring_hashicorp_update_config",
        "keyring_key_generate",
        "keyring_key_remove",
        "keyring_key_store",
        "audit_api_message_emit_udf",
        "audit_log_encryption_password_set",
        "audit_log_filter_flush",
        "audit_log_filter_remove_filter",
        "audit_log_filter_remove_user",
        "audit_log_filter_set_filter",
        "audit_log_filter_set_user",
        "audit_log_rotate",
        "firewall_group_delist",
        "firewall_group_enlist",
        "mysql_firewall_flush_status",
        "read_firewall_group_allowlist",
        "read_firewall_groups",
        "read_firewall_users",
        "read_firewall_whitelist",
        "set_firewall_group_mode",
        "set_firewall_mode",
        "flush_rewrite_rules",
        "load_rewrite_rules",
        "gen_dictionary_drop",
        "gen_dictionary_load",
        "masking_dictionaries_flush",
        "masking_dictionary_remove",
        "masking_dictionary_term_add",
        "masking_dictionary_term_remove",
        // 6. MariaDB Mroonga: runs a Groonga command given as text.
        "mroonga_command",
    ],
    prefixes: &[
        // 2. Replication source lists: add, delete and reset, all of them change it.
        "asynchronous_connection_failover_",
        // 6. MariaDB Spider: `spider_direct_sql` and `spider_bg_direct_sql` run SQL on
        //    a remote server, `spider_copy_tables` copies table data,
        //    `spider_flush_table_mon_cache` refreshes monitoring.
        "spider_",
    ],
};

/// SQLite. Sources: "Built-In Scalar SQL Functions", "PRAGMA Statements", "FTS3 and
/// FTS4", the `fileio` extension and the command-line shell. The engine marks the
/// functions it restricts to top-level SQL (`SQLITE_DIRECTONLY`, the `flags` of
/// `pragma_function_list`): `tests/safety.rs` checks that each one is listed.
const SQLITE: Names = Names {
    exact: &[
        // 5. Loads a shared library into the process (off unless the application
        //    enables it); `fts3_tokenizer(name, pointer)` registers native code too.
        "load_extension",
        "fts3_tokenizer",
        // 1. FTS3 / FTS4 `SELECT optimize(t) FROM t`: rewrites the whole index.
        "optimize",
        // 5. Not in the library itself: `writefile` comes with the `fileio` extension
        //    and the shell, `edit` with the shell. Listed in case they are loaded.
        "edit",
        "writefile",
        // 6. `sqlite_log(code, message)`: a wrapper around `sqlite3_log`, called only for
        //    that side effect (the application's error log). In the bundled 3.54 build,
        //    marked `SQLITE_DIRECTONLY`.
        "sqlite_log",
    ],
    prefixes: &[],
};

/// SQLite table-valued functions with side effects, usable with or without a `(`.
/// `PRAGMA optimize` may run `ANALYZE`. The other `pragma_…` functions cannot change
/// anything: they exist only for pragmas that return rows, and take an argument only
/// for the ones that read a table, an index or the whole database (checked on SQLite
/// 3.46: `pragma_journal_mode('wal')` reads `wal` as a schema name).
const SQLITE_TABLE_VALUED: &[&str] = &["pragma_optimize"];

/// SQL Server. Sources: "Rowset functions", "System stored procedures", "General
/// extended stored procedures" and `AI_GENERATE_EMBEDDINGS` of the Transact-SQL reference.
///
/// `NEXT VALUE FOR seq` (rule 1) has no `(` and is matched in `safety/tsql.rs`, which
/// also takes the three rowset functions for statement words wherever they stand.
const SQLSERVER: Names = Names {
    exact: &[
        // 6. Rowset functions: run a query, a procedure or a provider command given as
        //    text, on this server or another one (`OPENROWSET(BULK …)` only reads a
        //    file, but is called by the same name).
        "opendatasource",
        "openquery",
        "openrowset",
        // 6. Sends its input to an external model endpoint (SQL Server 2025, Azure SQL).
        "ai_generate_embeddings",
    ],
    prefixes: &[
        // 1 to 6. System and extended stored procedures, listed as families: they
        //    change settings and objects (`sp_configure`, `sp_rename`), take locks
        //    (`sp_getapplock`), set session state (`sp_set_session_context`), run
        //    commands and SQL given as text (`xp_cmdshell`, `sp_executesql`,
        //    `sp_OACreate`) and write files (`xp_…`). T-SQL only runs a procedure
        //    through `EXEC`; this keeps a call written like a function a write, at the
        //    price of user functions named `sp_…` or `xp_…`.
        "sp_", "xp_",
    ],
};

/// ClickHouse (the number is the rule above). Sources: `system.functions` of 25.8.33
/// (`SELECT name, description FROM system.functions`), the functions reference, and a
/// call of each on that server as a `readonly = 1` user. Its table functions are not
/// here: `safety/clickhouse.rs` decides on them by position. Names are compared without
/// case (the server's are case-sensitive: `FILE(…)` is an unknown function there).
const CLICKHOUSE: Names = Names {
    exact: &[
        // 1. Takes the next number of a series kept in Keeper, for every server and user
        //    (`nextval` of ClickHouse).
        "generateserialid",
        // 5. Loads a CatBoost model file and the library that evaluates it into the
        //    server's library bridge (`modelEvaluate` is its older name).
        "catboostevaluate",
        "modelevaluate",
        // 7. Reads a file of the server's `user_files_path` (the scalar twin of the
        //    `file` table function).
        "file",
        // 7. With a host, a user and a password, connects to another server to look a
        //    column up (25.8, `readonly = 1`: "Connection refused (127.0.0.1:1)" proves
        //    it tried). Listed by name, so its local form asks for a confirmation too.
        "hascolumnintable",
    ],
    prefixes: &[],
};

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [(Dialect, &Names); 5] = [
        (Dialect::Postgres, &POSTGRES),
        (Dialect::MySql, &MYSQL),
        (Dialect::Sqlite, &SQLITE),
        (Dialect::SqlServer, &SQLSERVER),
        (Dialect::ClickHouse, &CLICKHOUSE),
    ];

    /// Names are compared without case against lowercase entries: an entry with an
    /// uppercase letter, a space or a duplicate is a typo.
    #[test]
    fn lists_are_lowercase_names_without_duplicates() {
        for (dialect, names) in ALL {
            let all: Vec<&str> = names
                .exact
                .iter()
                .chain(names.prefixes)
                .chain(bare(dialect))
                .copied()
                .collect();
            for name in &all {
                assert!(
                    !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                    "{dialect:?}: {name:?}"
                );
                assert_eq!(
                    all.iter().filter(|n| n == &name).count(),
                    1,
                    "{dialect:?}: {name:?} twice"
                );
            }
            // An exact name already covered by a prefix is dead weight.
            for name in names.exact {
                assert!(
                    !names.prefixes.iter().any(|p| name.starts_with(p)),
                    "{dialect:?}: {name:?} is covered by a prefix"
                );
            }
        }
    }

    #[test]
    fn matching_ignores_case_and_follows_prefixes() {
        let pg = Dialect::Postgres;
        assert!(is_listed(pg, "PG_TERMINATE_BACKEND"));
        assert!(is_listed(pg, "pg_terminate_backend"));
        assert!(is_listed(pg, "Pg_Advisory_Xact_Lock_Shared"));
        assert!(is_listed(pg, "DBLINK"));
        assert!(is_listed(pg, "DBLINK_EXEC"));
        assert!(!is_listed(pg, "PG_TERMINATE_BACKEND2"));
        assert!(!is_listed(pg, "PG_ADVISORY"));
        // Replication origins are listed name by name: the view is not a function.
        assert!(is_listed(pg, "PG_REPLICATION_ORIGIN_DROP"));
        assert!(!is_listed(pg, "PG_REPLICATION_ORIGIN_STATUS"));
        assert!(!is_listed(pg, "PG_REPLICATION_ORIGIN_PROGRESS"));
        assert!(!is_listed(pg, "CURRVAL"));
        assert!(!is_listed(pg, "PG_SLEEP"));
        // A prefix never splits a character of a non-ASCII name.
        assert!(!is_listed(pg, "PG_ADVISORY\u{e9}"));
        assert!(!is_listed(pg, "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}"));
        // Lists are per dialect.
        assert!(is_listed(Dialect::MySql, "GET_LOCK"));
        assert!(!is_listed(pg, "GET_LOCK"));
        assert!(!is_listed(Dialect::MySql, "PG_TERMINATE_BACKEND"));
        assert!(is_listed(Dialect::Sqlite, "LOAD_EXTENSION"));
        assert!(!is_listed(Dialect::MySql, "LOAD_EXTENSION"));
        let tsql = Dialect::SqlServer;
        assert!(is_listed(tsql, "OPENROWSET"));
        assert!(is_listed(tsql, "OpenQuery"));
        assert!(is_listed(tsql, "opendatasource"));
        assert!(is_listed(tsql, "AI_GENERATE_EMBEDDINGS"));
        assert!(!is_listed(tsql, "AI_GENERATE_CHUNKS"));
        assert!(is_listed(tsql, "SP_EXECUTESQL"));
        assert!(is_listed(tsql, "xp_cmdshell"));
        assert!(is_listed(tsql, "Sp_"));
        assert!(!is_listed(tsql, "LEN"));
        assert!(!is_listed(tsql, "SP"));
        assert!(!is_listed(tsql, "OPENJSON"));
        assert!(!is_listed(tsql, "DBO_SP_X"));
        assert!(!is_listed(pg, "XP_CMDSHELL"));
        let ch = Dialect::ClickHouse;
        assert!(is_listed(ch, "file"));
        assert!(is_listed(ch, "hasColumnInTable"));
        assert!(is_listed(ch, "catboostEvaluate"));
        assert!(is_listed(ch, "generateSerialID"));
        assert!(!is_listed(ch, "count"));
        assert!(!is_listed(ch, "sleep"));
        assert!(!is_listed(ch, "dictGet"));
        assert!(!is_listed(ch, "url"));
        assert!(!is_listed(pg, "hasColumnInTable"));
    }
}
