//! A bounded sweep of the keyring entries no row accounts for (#850).
//!
//! Entries can be left behind: by v0.1.0 (it wrote the keyring before the row, with no
//! restore), by a failed restore of a save, or by a removal that failed for a connection
//! turned SQLite or deleted. A save only touches the entries its row holds (#778), so
//! nothing else removes them.
//!
//! What is swept. The `keyring` crate cannot list the app's entries (its `Entry` has no
//! search; the stores underneath differ: macOS lists attributes, Windows needs a feature
//! and a pattern, the Secret Service may ask to unlock), so the sweep tries to delete, for
//! every id the store knows, the kinds its row cannot hold: a SQLite row holds no database
//! password; Ask / None holds nothing; an SSH secret is held only for the row's own auth
//! method and only in keyring mode (`owns_in_keyring`). The ids are the rows, plus the
//! ids of connections deleted, or never saved, while a removal failed (`keyring_leftovers`,
//! at most [`MAX_LEFTOVERS`], [`LEFTOVER_TTL_MS`]). What it cannot reach: the entry of an id
//! the store never recorded (a connection of v0.1.0 whose save failed, or whose row was lost
//! before this build, a database restored from a copy). Those stay until the user removes
//! them in the system keyring manager (service `dev.tablemax.app`).
//!
//! It never reads a secret (a read can prompt on macOS), only deletes; a delete of an
//! entry that is not there is a quiet success on every platform (no prompt on macOS: the
//! item search finds nothing). It never deletes what a row may hold: each id is decided
//! from its row read under the connection identity lock a save also holds, an unreadable
//! row is skipped. Bounded in calls, time and consecutive failures, at most once a day
//! (`keyring_sweep.swept_at`), run off the start path (`lib.rs`), never fatal; a failure is
//! counted in one line on stderr, without id or secret.
//!
//! When. Not at the start: on Linux, deleting an existing item of a LOCKED Secret Service
//! collection opens an unlock prompt that nothing bounds. The manager runs the sweep after the
//! session's first successful keyring use (a save that wrote it, a connect that read it: the
//! collection is then unlocked by the user's own action). And the identity lock is taken per
//! entry (re-read the row, delete, release), never across several calls, so a call that
//! waits on a prompt holds up a connect or a save for that one call only. A build that finds
//! a `user_version` above what it knows leaves the store alone. The ids of the rows are
//! visited starting after the last one the previous run reached, so a cap never skips the
//! same tail.

use std::time::{Duration, Instant};

use rusqlite::{OptionalExtension, params};

use crate::error::{AppResult, ErrorKind};
use crate::secrets::{SecretKey, SecretKind, SecretStore};
use crate::store::{ConnectionStore, SCHEMA_VERSION, owns_in_keyring};

/// The least time between two sweeps.
pub const INTERVAL_MS: i64 = 24 * 60 * 60 * 1000;
/// Recently deleted ids kept.
pub const MAX_LEFTOVERS: i64 = 200;
/// How long a leftover id is kept when its removal keeps failing.
pub const LEFTOVER_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// The bounds of one sweep.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Keyring calls.
    pub calls: usize,
    /// Wall-clock time.
    pub time: Duration,
    /// Failed calls in a row after which the keyring is taken as unusable.
    pub failures_in_a_row: usize,
}

pub const LIMITS: Limits = Limits { calls: 600, time: Duration::from_secs(30), failures_in_a_row: 3 };

/// What a sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    /// False when it was skipped (not due, store not writable, keyring not available).
    pub ran: bool,
    /// Deletions attempted.
    pub calls: usize,
    pub failed: usize,
    /// Stopped by a bound before every id was seen.
    pub cut_short: bool,
}

/// Remembers that the keyring may hold entries of connection `id` that no row accounts for.
/// Best effort: a store that refuses the write just loses the hint.
pub fn note_leftover(store: &ConnectionStore, id: &str, now: i64) {
    let _ = store.with_conn(|conn| {
        let tx = ConnectionStore::write_tx(conn)?;
        tx.execute(
            "INSERT INTO keyring_leftovers(connection_id, noted_at) VALUES(?1, ?2)
             ON CONFLICT(connection_id) DO UPDATE SET noted_at = excluded.noted_at",
            params![id, now],
        )
        .map_err(sql_err)?;
        tx.execute(
            "DELETE FROM keyring_leftovers WHERE connection_id NOT IN
             (SELECT connection_id FROM keyring_leftovers ORDER BY noted_at DESC, rowid DESC LIMIT ?1)",
            params![MAX_LEFTOVERS],
        )
        .map_err(sql_err)?;
        tx.commit().map_err(sql_err)
    });
}

fn sql_err(e: rusqlite::Error) -> crate::error::AppError {
    crate::error::AppError::new(ErrorKind::Io, format!("keyring sweep state: {e}"))
}

fn due(last: Option<i64>, now: i64) -> bool {
    // A clock that went back counts as due.
    last.is_none_or(|t| t > now || now - t >= INTERVAL_MS)
}

/// The ids to look at: the leftovers first (known to be orphans), then the rows. The second
/// part of each pair says whether it is a leftover.
fn ids(store: &ConnectionStore, now: i64, after: Option<&str>) -> AppResult<Vec<(String, bool)>> {
    store.with_conn(|conn| {
        conn.execute("DELETE FROM keyring_leftovers WHERE noted_at < ?1", params![now - LEFTOVER_TTL_MS])
            .map_err(sql_err)?;
        let mut out: Vec<(String, bool)> = Vec::new();
        let mut stmt = conn
            .prepare("SELECT connection_id FROM keyring_leftovers ORDER BY noted_at DESC, rowid DESC")
            .map_err(sql_err)?;
        for id in stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)? {
            out.push((id.map_err(sql_err)?, true));
        }
        let mut stmt = conn.prepare("SELECT id FROM connections ORDER BY id").map_err(sql_err)?;
        let mut rows: Vec<String> = Vec::new();
        for id in stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql_err)? {
            rows.push(id.map_err(sql_err)?);
        }
        // Start after the last id the previous run reached.
        let split = after.map_or(0, |a| rows.partition_point(|id| id.as_str() <= a));
        rows.rotate_left(split);
        out.extend(rows.into_iter().map(|id| (id, false)));
        Ok(out)
    })
}

/// Sweeps if a day passed since the last one. `lock` takes the connection identity lock
/// (held by a save and a delete, which write the keyring then the row) for each id; its
/// guard is dropped before the next id. Blocking: call it off the async runtime.
pub fn sweep_if_due<G>(
    store: &ConnectionStore,
    secrets: &dyn SecretStore,
    now: i64,
    limits: &Limits,
    lock: impl Fn() -> G,
) -> Report {
    let mut report = Report::default();
    // A store that cannot be written keeps its hints and its day; so does a keyring that is
    // not there (nothing to sweep, and a call would only fail).
    if store.ensure_writable().is_err() || !secrets.available() {
        return report;
    }
    // A newer build's store: its tables are not ours to read or write.
    let version = store.with_conn(|c| c.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).map_err(sql_err));
    if version.map_or(true, |v| v > SCHEMA_VERSION) {
        return report;
    }
    let (last, cursor) = store
        .with_conn(|c| {
            c.query_row("SELECT swept_at, cursor FROM keyring_sweep WHERE id = 1", [], |r| {
                Ok((Some(r.get::<_, i64>(0)?), r.get::<_, Option<String>>(1)?))
            })
            .optional()
            .map_err(sql_err)
        })
        .unwrap_or(None)
        .unwrap_or((None, None));
    if !due(last, now) {
        return report;
    }
    let Ok(ids) = ids(store, now, cursor.as_deref()) else { return report };
    report.ran = true;
    let started = Instant::now();
    let mut in_a_row = 0usize;
    let mut reached: Option<String> = None;
    'ids: for (id, leftover) in ids {
        let mut all_gone = true;
        for kind in SecretKind::ALL {
            if report.calls >= limits.calls || started.elapsed() >= limits.time || in_a_row >= limits.failures_in_a_row {
                report.cut_short = true;
                break 'ids;
            }
            // One entry at a time under the lock, decided from the row as it is now (a save in
            // progress is waited for, and one that just finished is seen); released before
            // the next, so a delete that waits on a prompt holds up one connect, not a run.
            let _guard = lock();
            let row = match store.get(&id) {
                Ok(cfg) => Some(cfg),
                Err(e) if e.kind == ErrorKind::NotFound => None,
                // A row that cannot be read may hold anything: nothing of it is deleted.
                Err(_) => continue,
            };
            if row.as_ref().is_some_and(|cfg| owns_in_keyring(cfg, kind)) {
                continue;
            }
            report.calls += 1;
            // Delete only, never a read; a missing entry is a success.
            if secrets.delete(&SecretKey::new(id.clone(), kind)).is_ok() {
                in_a_row = 0;
            } else {
                report.failed += 1;
                in_a_row += 1;
                all_gone = false;
            }
        }
        if leftover && all_gone {
            let _ = store.with_conn(|c| {
                c.execute("DELETE FROM keyring_leftovers WHERE connection_id = ?1", params![id]).map_err(sql_err)
            });
        }
        if !leftover {
            reached = Some(id);
        }
    }
    // A run that was cut short goes on after the last row it finished; a complete one starts over.
    let cursor = if report.cut_short { reached } else { None };
    let _ = store.with_conn(|c| {
        c.execute(
            "INSERT INTO keyring_sweep(id, swept_at, cursor) VALUES(1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET swept_at = excluded.swept_at, cursor = excluded.cursor",
            params![now, cursor],
        )
        .map_err(sql_err)
    });
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::DriverKind;
    use crate::secrets::MemorySecretStore;
    use crate::store::{
        ConnectionConfig, EnvTag, PasswordMode, SshAuth, SshSettings, delete_connection, save_connection,
    };
    use std::sync::Mutex;

    const DAY: i64 = INTERVAL_MS;

    /// A memory keyring that records what is asked of it: never a read, deletions with their
    /// outcome, and entries that refuse to go.
    #[derive(Default)]
    struct Spy {
        inner: MemorySecretStore,
        deleted: Mutex<Vec<(String, SecretKind)>>,
        reads: Mutex<usize>,
        stuck: Mutex<Vec<String>>,
        unavailable: Mutex<bool>,
    }

    impl Spy {
        fn put(&self, id: &str, kind: SecretKind) {
            self.inner.set(&SecretKey::new(id, kind), "typed-secret").unwrap();
        }
        fn has(&self, id: &str, kind: SecretKind) -> bool {
            self.inner.get(&SecretKey::new(id, kind)).unwrap().is_some()
        }
        fn calls(&self) -> usize {
            self.deleted.lock().unwrap().len()
        }
    }

    impl SecretStore for Spy {
        fn available(&self) -> bool {
            !*self.unavailable.lock().unwrap()
        }
        fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
            self.inner.set(k, v)
        }
        fn get(&self, _: &SecretKey) -> AppResult<Option<String>> {
            *self.reads.lock().unwrap() += 1;
            Ok(None)
        }
        fn read_previous(&self, _: &SecretKey) -> AppResult<crate::secrets::Stored> {
            *self.reads.lock().unwrap() += 1;
            Ok(crate::secrets::Stored::Nothing)
        }
        fn delete(&self, k: &SecretKey) -> AppResult<()> {
            self.deleted.lock().unwrap().push((k.connection_id.clone(), k.kind));
            if self.stuck.lock().unwrap().contains(&k.connection_id) {
                return Err(crate::error::AppError::new(ErrorKind::Secret, "keyring delete failed: injected"));
            }
            self.inner.delete(k)
        }
    }

    fn open(dir: &tempfile::TempDir) -> ConnectionStore {
        ConnectionStore::open(&dir.path().join("app.db")).unwrap()
    }

    fn cfg(id: &str, mode: PasswordMode) -> ConnectionConfig {
        ConnectionConfig {
            id: id.into(),
            name: format!("c-{id}"),
            color: "#fff".into(),
            env_tag: EnvTag::Dev,
            kind: DriverKind::Postgres,
            host: "localhost".into(),
            port: 5432,
            user: "u".into(),
            database: Some("d".into()),
            sqlite_path: None,
            password_mode: mode,
            group: None,
            ssl: Default::default(),
            ssh: None,
            safe_mode: None,
            mongo: None,
            redis: None,
        }
    }

    fn with_ssh(mut c: ConnectionConfig, auth: SshAuth, mode: PasswordMode) -> ConnectionConfig {
        c.ssh = Some(SshSettings {
            host: "bastion.example.com".into(),
            port: Some(22),
            user: Some("deploy".into()),
            auth,
            key_file: (auth == SshAuth::Key).then(|| "/home/u/.ssh/id_ed25519".into()),
            secret_mode: mode,
        });
        c
    }

    /// Puts a row in the store as is (no keyring involved).
    fn row(store: &ConnectionStore, c: &ConnectionConfig) {
        store.upsert(c).unwrap();
    }

    fn sweep(store: &ConnectionStore, sec: &Spy, now: i64) -> Report {
        sweep_if_due(store, sec, now, &LIMITS, || ())
    }

    const DB: SecretKind = SecretKind::DbPassword;
    const SSHP: SecretKind = SecretKind::SshPassword;
    const SSHK: SecretKind = SecretKind::SshPassphrase;

    #[test]
    fn an_entry_no_row_accounts_for_is_deleted_and_the_others_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        // Rows: Keyring (holds db), Ask (holds nothing), SQLite (nothing), SSH password auth
        // in keyring mode (holds the SSH password only, not the passphrase).
        row(&store, &cfg("keyring", PasswordMode::Keyring));
        row(&store, &cfg("ask", PasswordMode::Ask));
        let mut lite = cfg("lite", PasswordMode::None);
        lite.kind = DriverKind::Sqlite;
        row(&store, &lite);
        row(&store, &with_ssh(cfg("tunnel", PasswordMode::Ask), SshAuth::Password, PasswordMode::Keyring));
        for id in ["keyring", "ask", "lite", "tunnel", "gone"] {
            for kind in SecretKind::ALL {
                sec.put(id, kind);
            }
        }
        note_leftover(&store, "gone", 1_000);
        let report = sweep(&store, &sec, 1_000 + DAY);
        assert!(report.ran && !report.cut_short && report.failed == 0, "{report:?}");
        // Held: kept.
        assert!(sec.has("keyring", DB));
        assert!(sec.has("tunnel", SSHP));
        // Not held: gone.
        for kind in SecretKind::ALL {
            assert!(!sec.has("ask", kind) && !sec.has("lite", kind) && !sec.has("gone", kind), "{kind:?}");
        }
        assert!(!sec.has("keyring", SSHP) && !sec.has("keyring", SSHK));
        assert!(!sec.has("tunnel", DB) && !sec.has("tunnel", SSHK), "another auth kind and the DB password");
        assert_eq!(*sec.reads.lock().unwrap(), 0, "a sweep never reads a secret");
        let kept: Vec<_> = sec.deleted.lock().unwrap().iter().filter(|(_, k)| *k == DB).map(|(i, _)| i.clone()).collect();
        assert!(!kept.contains(&"keyring".to_string()), "a held entry is not even touched");
    }

    #[test]
    fn a_row_that_cannot_be_read_is_never_swept() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        store
            .with_conn(|c| {
                c.execute("INSERT INTO connections(id, name, config_json) VALUES('odd', 'odd', '{not json')", [])
                    .map_err(sql_err)?;
                Ok(())
            })
            .unwrap();
        sec.put("odd", DB);
        sweep(&store, &sec, 5 * DAY);
        assert!(sec.has("odd", DB));
        assert_eq!(sec.calls(), 0);
    }

    #[test]
    fn it_runs_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        row(&store, &cfg("ask", PasswordMode::Ask));
        let now = 10 * DAY;
        assert!(sweep(&store, &sec, now).ran);
        sec.put("ask", DB);
        assert!(!sweep(&store, &sec, now + DAY - 1).ran, "not due yet");
        assert!(sec.has("ask", DB));
        assert!(sweep(&store, &sec, now + DAY).ran);
        assert!(!sec.has("ask", DB));
        // A clock that went back does not freeze the sweep.
        assert!(sweep(&store, &sec, now - 5 * DAY).ran);
    }

    #[test]
    fn an_unavailable_keyring_skips_without_using_the_day() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        row(&store, &cfg("ask", PasswordMode::Ask));
        *sec.unavailable.lock().unwrap() = true;
        assert!(!sweep(&store, &sec, 3 * DAY).ran);
        *sec.unavailable.lock().unwrap() = false;
        assert!(sweep(&store, &sec, 3 * DAY).ran, "the skipped run did not use the day");
    }

    #[test]
    fn failures_are_counted_and_the_leftover_is_kept_for_the_next_day() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        sec.put("gone", DB);
        sec.stuck.lock().unwrap().push("gone".into());
        note_leftover(&store, "gone", 1_000);
        let report = sweep(&store, &sec, 2 * DAY);
        assert!(report.ran && report.failed >= 1, "{report:?}");
        assert!(sec.has("gone", DB));
        sec.stuck.lock().unwrap().clear();
        let report = sweep(&store, &sec, 4 * DAY);
        assert_eq!(report.failed, 0);
        assert!(!sec.has("gone", DB));
        // Done: the id is forgotten, the next sweep does not try it again.
        let before = sec.calls();
        sweep(&store, &sec, 6 * DAY);
        assert_eq!(sec.calls(), before);
    }

    #[test]
    fn a_keyring_that_keeps_failing_is_given_up_on_quickly() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        for n in 0..20 {
            let id = format!("a{n}");
            row(&store, &cfg(&id, PasswordMode::Ask));
            sec.stuck.lock().unwrap().push(id);
        }
        let report = sweep(&store, &sec, 2 * DAY);
        assert!(report.cut_short);
        assert_eq!(report.calls, LIMITS.failures_in_a_row);
    }

    #[test]
    fn the_number_of_calls_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        for n in 0..10 {
            row(&store, &cfg(&format!("a{n}"), PasswordMode::Ask));
        }
        let limits = Limits { calls: 7, ..LIMITS };
        let report = sweep_if_due(&store, &sec, 2 * DAY, &limits, || ());
        assert!(report.cut_short);
        assert_eq!(report.calls, 7);
    }

    #[test]
    fn leftovers_are_bounded_and_expire() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        for n in 0..(MAX_LEFTOVERS + 5) {
            note_leftover(&store, &format!("id{n}"), 1_000 + n);
        }
        let count = |s: &ConnectionStore| -> i64 {
            s.with_conn(|c| c.query_row("SELECT COUNT(*) FROM keyring_leftovers", [], |r| r.get(0)).map_err(sql_err))
                .unwrap()
        };
        assert_eq!(count(&store), MAX_LEFTOVERS);
        // The oldest went first.
        let oldest: Option<String> = store
            .with_conn(|c| {
                c.query_row("SELECT connection_id FROM keyring_leftovers WHERE connection_id = 'id0'", [], |r| r.get(0))
                    .optional()
                    .map_err(sql_err)
            })
            .unwrap();
        assert_eq!(oldest, None);
        // A hint older than the retention is dropped without a call.
        sweep(&store, &sec, 1_000 + LEFTOVER_TTL_MS + 10 * MAX_LEFTOVERS);
        assert_eq!(count(&store), 0);
    }

    #[test]
    fn a_deleted_connection_whose_removal_failed_is_swept_later() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        let saved = save_connection(&store, &sec, cfg("", PasswordMode::Ask), None, None).unwrap();
        // Its row says Ask (nothing held), so the delete goes through with a broken keyring;
        // an entry an old build left stays.
        sec.put(&saved.id, DB);
        sec.stuck.lock().unwrap().push(saved.id.clone());
        delete_connection(&store, &sec, &saved.id).unwrap();
        assert!(sec.has(&saved.id, DB));
        sec.stuck.lock().unwrap().clear();
        sweep(&store, &sec, 2 * DAY);
        assert!(!sec.has(&saved.id, DB));
    }

    #[test]
    fn a_new_connection_whose_save_failed_after_the_keyring_is_swept_later() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        store
            .with_conn(|c| {
                c.execute_batch(
                    "CREATE TRIGGER no_insert BEFORE INSERT ON connections BEGIN SELECT RAISE(ABORT, 'injected'); END;",
                )
                .map_err(sql_err)
            })
            .unwrap();
        // The restore cannot remove what was written: the keyring refuses removals.
        struct NoRemoval<'a>(&'a Spy);
        impl SecretStore for NoRemoval<'_> {
            fn available(&self) -> bool {
                true
            }
            fn set(&self, k: &SecretKey, v: &str) -> AppResult<()> {
                self.0.set(k, v)
            }
            fn get(&self, k: &SecretKey) -> AppResult<Option<String>> {
                self.0.get(k)
            }
            fn delete(&self, _: &SecretKey) -> AppResult<()> {
                Err(crate::error::AppError::new(ErrorKind::Secret, "keyring delete failed: injected"))
            }
        }
        assert!(save_connection(&store, &NoRemoval(&sec), cfg("", PasswordMode::Keyring), Some("pw".into()), None).is_err());
        assert!(!sec.inner.is_empty(), "the typed password is still in the keyring");
        sweep(&store, &sec, 2 * DAY);
        assert!(sec.inner.is_empty(), "the sweep removed it");
    }

    #[test]
    fn each_entry_is_decided_from_the_row_as_it_is_under_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        row(&store, &cfg("a", PasswordMode::Ask));
        row(&store, &cfg("b", PasswordMode::Ask));
        sec.put("a", DB);
        sec.put("b", DB);
        let taken = Mutex::new(0usize);
        // While the lock is held for the first entry of "a", a save switches "a" to Keyring.
        sweep_if_due(&store, &sec, 2 * DAY, &LIMITS, || {
            let mut n = taken.lock().unwrap();
            *n += 1;
            if *n == 1 {
                row(&store, &cfg("a", PasswordMode::Keyring));
            }
        });
        // One lock per entry (3 kinds x 2 ids), and the entry the row now holds is kept.
        assert_eq!(*taken.lock().unwrap(), 6);
        assert!(sec.has("a", DB), "a row that now holds it is never swept");
        assert!(!sec.has("b", DB));
    }

    #[test]
    fn a_degraded_store_is_not_swept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app.db");
        std::fs::write(&path, vec![0x5a; 4096]).unwrap();
        let store = ConnectionStore::open_or_degraded(&path).unwrap();
        assert!(store.problem().is_some());
        let sec = Spy::default();
        sec.put("x", DB);
        let report = sweep(&store, &sec, 9 * DAY);
        assert_eq!(report, Report::default());
        assert_eq!(sec.calls(), 0);
    }

    #[test]
    fn a_store_of_a_newer_build_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        row(&store, &cfg("ask", PasswordMode::Ask));
        store.with_conn(|c| c.pragma_update(None, "user_version", SCHEMA_VERSION + 1).map_err(sql_err)).unwrap();
        assert!(!sweep(&store, &sec, 9 * DAY).ran);
        assert_eq!(sec.calls(), 0);
    }

    #[test]
    fn what_each_kind_of_row_keeps() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        // SSH key auth in keyring mode keeps the passphrase (and nothing else of SSH).
        row(&store, &with_ssh(cfg("key", PasswordMode::Ask), SshAuth::Key, PasswordMode::Keyring));
        // SSH agent: no SSH secret at all.
        row(&store, &with_ssh(cfg("agent", PasswordMode::Ask), SshAuth::Agent, PasswordMode::None));
        // A server connection in None mode: no DB password.
        row(&store, &cfg("none", PasswordMode::None));
        for id in ["key", "agent", "none"] {
            for kind in SecretKind::ALL {
                sec.put(id, kind);
            }
        }
        sweep(&store, &sec, 2 * DAY);
        assert!(sec.has("key", SSHK));
        assert!(!sec.has("key", SSHP) && !sec.has("key", DB));
        for kind in SecretKind::ALL {
            assert!(!sec.has("agent", kind) && !sec.has("none", kind), "{kind:?}");
        }
    }

    #[test]
    fn a_cut_short_run_goes_on_after_the_last_row_it_finished() {
        let dir = tempfile::tempdir().unwrap();
        let (store, sec) = (open(&dir), Spy::default());
        for n in 0..6 {
            let id = format!("a{n}");
            row(&store, &cfg(&id, PasswordMode::Ask));
            sec.put(&id, DB);
        }
        // Three kinds per row: 6 calls cover two rows.
        let limits = Limits { calls: 6, ..LIMITS };
        assert!(sweep_if_due(&store, &sec, 2 * DAY, &limits, || ()).cut_short);
        assert!(!sec.has("a0", DB) && !sec.has("a1", DB) && sec.has("a2", DB));
        sweep_if_due(&store, &sec, 4 * DAY, &limits, || ());
        assert!(!sec.has("a2", DB) && !sec.has("a3", DB) && sec.has("a4", DB));
        sweep_if_due(&store, &sec, 6 * DAY, &limits, || ());
        assert!(!sec.has("a4", DB) && !sec.has("a5", DB));
    }
}
