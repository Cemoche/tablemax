use std::collections::{HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use crate::error::{AppError, AppResult, ErrorKind, KeyringUnanswered};

/// Keyring service name. It was the app identifier until that changed to
/// `io.github.cemoche.tablemax` (#49); kept as is so saved passwords stay readable.
pub const SERVICE: &str = "dev.tablemax.app";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretKind {
    DbPassword,
    SshPassword,
    SshPassphrase,
}

impl SecretKind {
    pub const ALL: [SecretKind; 3] = [
        SecretKind::DbPassword,
        SecretKind::SshPassword,
        SecretKind::SshPassphrase,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            SecretKind::DbPassword => "db_password",
            SecretKind::SshPassword => "ssh_password",
            SecretKind::SshPassphrase => "ssh_passphrase",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretKey {
    pub connection_id: String,
    pub kind: SecretKind,
}

impl SecretKey {
    pub fn new(connection_id: impl Into<String>, kind: SecretKind) -> Self {
        Self {
            connection_id: connection_id.into(),
            kind,
        }
    }

    pub fn username(&self) -> String {
        format!("{}:{}", self.connection_id, self.kind.as_str())
    }
}

pub trait SecretStore: Send + Sync {
    fn available(&self) -> bool;
    fn set(&self, key: &SecretKey, value: &str) -> AppResult<()>;
    fn get(&self, key: &SecretKey) -> AppResult<Option<String>>;
    fn delete(&self, key: &SecretKey) -> AppResult<()>;

    /// Reads an entry to be put back if a save fails (#751): like [`Self::get`], except
    /// that an entry whose data cannot be read back (`Unreadable`) is not an error.
    fn read_previous(&self, key: &SecretKey) -> AppResult<Stored> {
        Ok(self.get(key)?.map_or(Stored::Nothing, Stored::Value))
    }
}

/// What a keyring entry holds, as read before a save changes it.
pub enum Stored {
    Value(String),
    Nothing,
    /// An entry is there but its data cannot be read back (not UTF-8, malformed): a connect
    /// already fails on it, and there is nothing a failed save could put back.
    Unreadable,
}

/// [`SecretStore::read_previous`] of the OS keyring: only bad data is `Unreadable`; a
/// locked, refused or missing store stays an error (a write would fail the same way).
fn stored_from(read: keyring::Result<String>) -> AppResult<Stored> {
    match read {
        Ok(v) => Ok(Stored::Value(v)),
        Err(keyring::Error::NoEntry) => Ok(Stored::Nothing),
        Err(keyring::Error::BadEncoding(_) | keyring::Error::BadDataFormat(..)) => Ok(Stored::Unreadable),
        Err(e) => Err(secret_err("get", e)),
    }
}

/// The OS keyring, unbounded: reachable only through [`os_keyring`], which bounds every call.
struct OsKeyring;

fn secret_err(op: &str, e: keyring::Error) -> AppError {
    // The keyring error never carries the secret value; only the operation and error text.
    AppError::new(ErrorKind::Secret, format!("keyring {op} failed: {e}"))
}

fn entry(key: &SecretKey) -> AppResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, &key.username()).map_err(|e| secret_err("entry", e))
}

impl SecretStore for OsKeyring {
    fn available(&self) -> bool {
        keyring::Entry::store_status().is_ok()
    }

    fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
        entry(key)?
            .set_password(value)
            .map_err(|e| secret_err("set", e))
    }

    fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
        match entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(secret_err("get", e)),
        }
    }

    fn read_previous(&self, key: &SecretKey) -> AppResult<Stored> {
        stored_from(entry(key)?.get_password())
    }

    fn delete(&self, key: &SecretKey) -> AppResult<()> {
        match entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(secret_err("delete", e)),
        }
    }
}

/// Time a keyring call may take while no answer proved the collection open yet (at
/// start, and again after a call that timed out), and every call on macOS: the call may
/// raise the system's unlock prompt (a locked Linux collection, a locked macOS keychain, a
/// macOS access prompt per item), which waits for a person to read it and type a password.
/// GNOME's prompt never times out by itself.
pub const FIRST_CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Time a keyring call may take once an answer proved the collection open: an unlocked
/// store answers a local IPC call in milliseconds; 15 s is far above a loaded machine's
/// latency and below D-Bus' own 25 s method-call timeout, so a hung service is reported by
/// us, in our words.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// macOS asks for access per keychain item (an ad hoc signed build asks again for each item
/// after every update): any call may wait for a person, so every call gets the first limit.
/// The refusal while a call is stuck keeps that from adding up to N × 90 s.
const PROMPT_PER_ITEM: bool = cfg!(target_os = "macos");

/// The OS keyring, every call bounded by [`BoundedSecretStore`]: the only way to reach it.
/// One per process, so every caller shares its stuck state.
pub fn os_keyring() -> Arc<BoundedSecretStore> {
    static OS: OnceLock<Arc<BoundedSecretStore>> = OnceLock::new();
    OS.get_or_init(|| {
        let mut store = BoundedSecretStore::new(Arc::new(OsKeyring), FIRST_CALL_TIMEOUT, CALL_TIMEOUT);
        store.prompt_per_item = PROMPT_PER_ITEM;
        Arc::new(store)
    })
    .clone()
}

/// The one timeout policy of every keyring call (#386). A locked Secret Service, or one
/// waiting on an unlock prompt, can block a call indefinitely; each call therefore runs on
/// a thread of its own while the caller waits at most [`FIRST_CALL_TIMEOUT`] or
/// [`CALL_TIMEOUT`]. Only an answer that proves the collection open earns the shorter
/// limit: a successful `set`, or a `get` / `read_previous` that returned a value. A Secret
/// Service search for a missing entry (a `get` of nothing, any `delete`) answers at once
/// from a locked collection, as `available` does, and an error (a cancelled prompt) proves
/// nothing unlocked: the `set` after them may still raise the unlock prompt. No
/// lock is held across the call: the caller waits on a condition variable, which releases
/// its mutex.
///
/// A call that timed out is abandoned, not stopped (no keyring backend can be interrupted):
/// its thread ends when the keyring answers. Until every abandoned call has answered, any
/// new call is refused at once (`Secret`, "not tried", [`KeyringUnanswered::NotTried`]):
/// the keyring is stuck, another call would only queue behind it, at most one thread per
/// stuck call is left behind, an import of many entries does not wait once per entry, and
/// nothing can run between a late answer and what is done about it. Calls already running
/// when one times out are not stopped (each is bounded); calls on the same entry are
/// serialized by the callers' identity lock (save, delete, connect, sweep, leak repair), and
/// an import writes only ids of its own.
///
/// A late answer is handled on the abandoned thread, before new calls are let through:
/// - a `set` that succeeds after the caller was told it timed out
///   ([`KeyringUnanswered::TimedOut`]) is undone (the entry is removed): the caller reported
///   nothing saved and put nothing back for it, so the entry must not keep a value the app
///   believes absent; the next connect asks for the secret (fail closed). When that removal
///   fails, the entry is remembered: the next call on it removes it first; a `get` that
///   cannot is refused with a message saying what the keyring holds (as #751 does), and a
///   `read_previous` (a save about to replace it) reads it as `Unreadable`, nothing to put
///   back. This mark lives in memory and this module never writes `app.db`: the save path
///   (`store::save_connection`) records in `app.db` every saved entry whose set timed out
///   (#895: the keyring may still apply it, even after the app quits), and a connect
///   (`store::read_keyring_secret`) removes such an entry before any read, or refuses;
/// - a late `delete` leaves the entry removed (the next connect asks for it);
/// - late reads and failures are dropped (a read value is freed, never used).
///
/// The typed value a call holds is overwritten when the call ends, best effort.
pub struct BoundedSecretStore {
    inner: Arc<dyn SecretStore>,
    first: Duration,
    later: Duration,
    prompt_per_item: bool,
    health: Arc<Health>,
}

#[derive(Default)]
struct Health {
    /// An answer proved the collection open since the start or the last timeout.
    answered: AtomicBool,
    /// Calls that timed out and have not answered yet.
    unanswered: AtomicUsize,
    /// Entries a late `set` wrote and that could not be removed (usernames, never values).
    typed_left: Mutex<HashSet<String>>,
}

impl Health {
    fn typed_left(&self) -> MutexGuard<'_, HashSet<String>> {
        self.typed_left.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Removes the entry a late `set` left at `key`, if any, before another call uses it.
    fn clear_typed_left(&self, s: &dyn SecretStore, key: &SecretKey) -> AppResult<()> {
        if !self.typed_left().contains(&key.username()) {
            return Ok(());
        }
        s.delete(key).map_err(|_| typed_left_error(key.kind))?;
        self.typed_left().remove(&key.username());
        Ok(())
    }

    /// `key` now holds what the app believes (a new value, or nothing).
    fn settled_entry(&self, key: &SecretKey) {
        self.typed_left().remove(&key.username());
    }
}

/// The name of a secret kind in a message (never its value).
fn secret_name(kind: SecretKind) -> &'static str {
    match kind {
        SecretKind::DbPassword => "password",
        SecretKind::SshPassword => "SSH password",
        SecretKind::SshPassphrase => "SSH key passphrase",
    }
}

pub(crate) fn typed_left_error(kind: SecretKind) -> AppError {
    let name = secret_name(kind);
    AppError::new(
        ErrorKind::Secret,
        format!(
            "the system keyring saved the {name} of a save that had timed out, and it could not be removed: it may not be the right {name} for this connection. Open the connection's settings and save it again with the right {name}, or switch it to ask every time"
        ),
    )
}

/// A typed value, overwritten when it is dropped (best effort, as `store::PreviousSecrets`),
/// also when the store's `set` panics.
struct Typed(String);

impl Drop for Typed {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.fill(0);
        std::hint::black_box(&bytes);
    }
}

enum Phase<T> {
    Running,
    Done(T),
    Abandoned,
}

struct Call<T> {
    phase: Mutex<Phase<T>>,
    done: Condvar,
}

fn lock_phase<T>(call: &Call<T>) -> MutexGuard<'_, Phase<T>> {
    call.phase.lock().unwrap_or_else(|e| e.into_inner())
}

const STUCK_REASON: &str = "it may be locked, or waiting for an unlock prompt";

impl BoundedSecretStore {
    fn new(inner: Arc<dyn SecretStore>, first: Duration, later: Duration) -> Self {
        Self { inner, first, later, prompt_per_item: false, health: Arc::default() }
    }

    /// Any store, with short time limits for tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_timeouts(inner: Arc<dyn SecretStore>, first: Duration, later: Duration) -> Self {
        Self::new(inner, first, later)
    }

    /// The limit of the next call.
    fn timeout(&self) -> Duration {
        if self.prompt_per_item || !self.health.answered.load(SeqCst) { self.first } else { self.later }
    }

    /// Whether every call that timed out has answered since (tests).
    #[cfg(test)]
    fn settled(&self) -> bool {
        self.health.unanswered.load(SeqCst) == 0
    }

    /// Runs `run` on its own thread, bounded; `late` gets the answer of a call that timed out.
    fn call<T: Send + 'static>(
        &self,
        op: &'static str,
        opens: fn(&T) -> bool,
        run: impl FnOnce(&dyn SecretStore, &Health) -> AppResult<T> + Send + 'static,
        late: impl FnOnce(&dyn SecretStore, &Health, AppResult<T>) + Send + 'static,
    ) -> AppResult<T> {
        if self.health.unanswered.load(SeqCst) > 0 {
            return Err(AppError::new(
                ErrorKind::Secret,
                format!("keyring {op} not tried: an earlier call to the system keyring has not answered yet ({STUCK_REASON}). Answer or cancel the system's unlock prompt, then try again; if the keyring never answers, restart TableMax"),
            )
            .with_keyring(KeyringUnanswered::NotTried));
        }
        let limit = self.timeout();
        let call = Arc::new(Call { phase: Mutex::new(Phase::Running), done: Condvar::new() });
        let (inner, health, theirs) = (self.inner.clone(), self.health.clone(), call.clone());
        let spawned = std::thread::Builder::new().name("keyring".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| run(inner.as_ref(), &health)))
                .unwrap_or_else(|_| Err(AppError::new(ErrorKind::Secret, format!("keyring {op} failed"))));
            let reached = result.as_ref().is_ok_and(opens);
            let mut phase = lock_phase(&theirs);
            if matches!(*phase, Phase::Abandoned) {
                drop(phase);
                let _ = catch_unwind(AssertUnwindSafe(|| late(inner.as_ref(), &health, result)));
                if reached {
                    health.answered.store(true, SeqCst);
                }
                health.unanswered.fetch_sub(1, SeqCst);
            } else {
                *phase = Phase::Done(result);
                if reached {
                    health.answered.store(true, SeqCst);
                }
                theirs.done.notify_one();
            }
        });
        if spawned.is_err() {
            return Err(AppError::new(ErrorKind::Secret, format!("keyring {op} failed: no thread to run it")));
        }
        let (mut phase, _) = call
            .done
            .wait_timeout_while(lock_phase(&call), limit, |p| matches!(p, Phase::Running))
            .unwrap_or_else(|e| e.into_inner());
        match std::mem::replace(&mut *phase, Phase::Abandoned) {
            Phase::Done(result) => result,
            _ => {
                // Under the call's lock: its thread sees `Abandoned` only after this count.
                self.health.unanswered.fetch_add(1, SeqCst);
                self.health.answered.store(false, SeqCst);
                Err(AppError::new(
                    ErrorKind::Secret,
                    format!("keyring {op} timed out: the system keyring did not answer within {} s ({STUCK_REASON})", limit.as_secs_f32().ceil()),
                )
                .with_keyring(KeyringUnanswered::TimedOut))
            }
        }
    }
}

/// Adds `tail` to a timed-out call's message (what may still happen).
fn when_late(mut e: AppError, tail: &str) -> AppError {
    if e.keyring == Some(KeyringUnanswered::TimedOut) {
        e.message.push_str(tail);
    }
    e
}

impl SecretStore for BoundedSecretStore {
    /// A store that does not answer in time is unavailable. Its answer proves nothing about
    /// a lock (the status is known without the collection), so it never shortens the limit.
    fn available(&self) -> bool {
        self.call("status", |_| false, |s, _| Ok(s.available()), |_, _, _| {}).unwrap_or(false)
    }

    fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
        let (k, late_key, value) = (key.clone(), key.clone(), Typed(value.to_string()));
        self.call(
            "set",
            |_| true,
            move |s, health| {
                let written = s.set(&k, &value.0);
                drop(value);
                if written.is_ok() {
                    health.settled_entry(&k);
                }
                written
            },
            move |s, health, result| {
                if result.is_ok() && s.delete(&late_key).is_err() {
                    health.typed_left().insert(late_key.username());
                }
            },
        )
        .map_err(|e| when_late(e, &format!("; the next connect asks for the {}", secret_name(key.kind))))
    }

    fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
        let k = key.clone();
        self.call(
            "get",
            Option::is_some,
            move |s, health| {
                health.clear_typed_left(s, &k)?;
                s.get(&k)
            },
            |_, _, _| {},
        )
    }

    fn read_previous(&self, key: &SecretKey) -> AppResult<Stored> {
        let k = key.clone();
        self.call(
            "get",
            |stored| matches!(stored, Stored::Value(_)),
            move |s, health| {
                // An entry left by a late set that still cannot be removed holds nothing to
                // put back; the save's own set overwrites it and clears the mark.
                if health.clear_typed_left(s, &k).is_err() {
                    return Ok(Stored::Unreadable);
                }
                s.read_previous(&k)
            },
            |_, _, _| {},
        )
    }

    fn delete(&self, key: &SecretKey) -> AppResult<()> {
        let k = key.clone();
        self.call(
            "delete",
            |_| false,
            move |s, health| {
                let removed = s.delete(&k);
                if removed.is_ok() {
                    health.settled_entry(&k);
                }
                removed
            },
            |_, _, _| {},
        )
        .map_err(|e| when_late(e, "; it may still remove the entry when it answers, and the next connect then asks for it"))
    }
}

/// A store whose calls wait at a gate the test opens (#386), over a [`MemorySecretStore`].
#[cfg(any(test, feature = "test-hooks"))]
pub mod testing {
    use super::*;

    #[derive(Default)]
    pub struct GatedSecretStore {
        pub inner: MemorySecretStore,
        /// Calls wait while this is `true`.
        closed: Mutex<bool>,
        opened: Condvar,
        /// `available` answers at once, gate or not.
        pub status_passes: AtomicBool,
        /// `set` fails (after the gate).
        pub fail_sets: AtomicBool,
        /// `delete` fails (after the gate).
        pub fail_deletes: AtomicBool,
        /// `get` panics (after the gate).
        pub panic_gets: AtomicBool,
        /// Only `set` waits at the gate: reads and deletes answer at once.
        pub sets_only: AtomicBool,
        pub sets: AtomicUsize,
        pub deletes: AtomicUsize,
    }

    impl GatedSecretStore {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn close(&self) {
            *self.closed.lock().unwrap() = true;
        }

        pub fn open(&self) {
            *self.closed.lock().unwrap() = false;
            self.opened.notify_all();
        }

        /// The gate of a call other than `set`.
        fn pass_other(&self) {
            if !self.sets_only.load(SeqCst) {
                self.pass();
            }
        }

        fn pass(&self) {
            let closed = self.closed.lock().unwrap();
            drop(self.opened.wait_while(closed, |c| *c).unwrap());
        }
    }

    impl SecretStore for GatedSecretStore {
        fn available(&self) -> bool {
            if !self.status_passes.load(SeqCst) {
                self.pass_other();
            }
            true
        }
        fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
            self.pass();
            self.sets.fetch_add(1, SeqCst);
            if self.fail_sets.load(SeqCst) {
                return Err(AppError::new(ErrorKind::Secret, "keyring set failed: refused"));
            }
            self.inner.set(key, value)
        }
        fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
            self.pass_other();
            assert!(!self.panic_gets.load(SeqCst), "injected panic");
            self.inner.get(key)
        }
        fn delete(&self, key: &SecretKey) -> AppResult<()> {
            self.pass_other();
            self.deletes.fetch_add(1, SeqCst);
            if self.fail_deletes.load(SeqCst) {
                return Err(AppError::new(ErrorKind::Secret, "keyring delete failed: refused"));
            }
            self.inner.delete(key)
        }
    }
}

/// In-memory store for tests.
#[derive(Default)]
pub struct MemorySecretStore {
    map: Mutex<HashMap<String, String>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when no secret is held.
    pub fn is_empty(&self) -> bool {
        self.map.lock().unwrap().is_empty()
    }
}

impl SecretStore for MemorySecretStore {
    fn available(&self) -> bool {
        true
    }

    fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
        self.map
            .lock()
            .unwrap()
            .insert(key.username(), value.to_string());
        Ok(())
    }

    fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
        Ok(self.map.lock().unwrap().get(&key.username()).cloned())
    }

    fn delete(&self, key: &SecretKey) -> AppResult<()> {
        self.map.lock().unwrap().remove(&key.username());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_bad_data_is_unreadable() {
        let kind = |r| match stored_from(r) {
            Ok(Stored::Value(_)) => "value",
            Ok(Stored::Nothing) => "nothing",
            Ok(Stored::Unreadable) => "unreadable",
            Err(_) => "error",
        };
        let platform = || -> Box<dyn std::error::Error + Send + Sync> { Box::new(std::io::Error::other("injected")) };
        assert_eq!(kind(Ok("v".into())), "value");
        assert_eq!(kind(Err(keyring::Error::NoEntry)), "nothing");
        assert_eq!(kind(Err(keyring::Error::BadEncoding(vec![0xff]))), "unreadable");
        assert_eq!(kind(Err(keyring::Error::BadDataFormat(vec![0xff], platform()))), "unreadable");
        assert_eq!(kind(Err(keyring::Error::NoStorageAccess(platform()))), "error");
        assert_eq!(kind(Err(keyring::Error::PlatformFailure(platform()))), "error");
        assert_eq!(kind(Err(keyring::Error::NoDefaultStore)), "error");
    }

    use super::testing::GatedSecretStore;
    use std::time::Instant;

    /// The limit of a step meant to time out.
    const SHORT: Duration = Duration::from_millis(50);
    /// The limit of a step meant to succeed: never reached, even on a loaded runner.
    const LONG: Duration = Duration::from_secs(60);

    fn gated(first: Duration, later: Duration) -> (Arc<GatedSecretStore>, BoundedSecretStore) {
        let gate = Arc::new(GatedSecretStore::new());
        let bounded = BoundedSecretStore::with_timeouts(gate.clone(), first, later);
        (gate, bounded)
    }

    /// Waits (bounded) until every abandoned call of `s` answered.
    fn settle(s: &BoundedSecretStore) {
        let start = Instant::now();
        while !s.settled() {
            assert!(start.elapsed() < LONG, "late answer never handled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_blocked_call_times_out_and_later_calls_wait_for_its_answer() {
        let (gate, s) = gated(SHORT, LONG);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "stored").unwrap();
        gate.close();
        let started = Instant::now();
        let e = s.get(&key).unwrap_err();
        assert!(started.elapsed() < LONG, "returned, not hung");
        assert_eq!((e.kind, e.keyring), (ErrorKind::Secret, Some(KeyringUnanswered::TimedOut)));
        assert!(e.message.starts_with("keyring get timed out: the system keyring did not answer"), "{}", e.message);
        assert!(!e.message.contains("stored"));
        // Stuck: refused at once, nothing reaches the store, no more threads.
        let e = s.delete(&key).unwrap_err();
        assert_eq!((e.kind, e.keyring), (ErrorKind::Secret, Some(KeyringUnanswered::NotTried)));
        assert!(e.message.starts_with("keyring delete not tried"), "{}", e.message);
        assert!(e.message.contains("Answer or cancel the system's unlock prompt"), "{}", e.message);
        assert!(!s.available());
        assert_eq!(gate.deletes.load(SeqCst), 0);
        gate.open();
        settle(&s);
        assert_eq!(s.get(&key).unwrap().as_deref(), Some("stored"));
        assert!(s.available());
    }

    #[test]
    fn a_timed_out_delete_says_it_may_still_take_effect() {
        let (gate, s) = gated(SHORT, LONG);
        gate.close();
        let e = s.delete(&SecretKey::new("c1", SecretKind::DbPassword)).unwrap_err();
        assert_eq!(e.keyring, Some(KeyringUnanswered::TimedOut));
        assert!(e.message.contains("it may still remove the entry when it answers"), "{}", e.message);
        gate.open();
        settle(&s);
    }

    #[test]
    fn a_set_that_succeeds_after_its_timeout_is_undone_and_a_new_set_keeps_its_value() {
        let (gate, s) = gated(SHORT, LONG);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "old").unwrap();
        gate.close();
        let e = s.set(&key, "typed").unwrap_err();
        assert_eq!((e.kind, e.keyring), (ErrorKind::Secret, Some(KeyringUnanswered::TimedOut)));
        assert!(e.message.ends_with("; the next connect asks for the password"), "{}", e.message);
        assert!(!e.message.contains("typed\""));
        gate.open();
        settle(&s);
        assert_eq!(gate.sets.load(SeqCst), 1, "the late set took place");
        assert_eq!(gate.deletes.load(SeqCst), 1, "and was undone");
        assert_eq!(gate.inner.get(&key).unwrap(), None, "never the typed value the app believes unsaved");
        s.set(&key, "again").unwrap();
        assert_eq!(s.get(&key).unwrap().as_deref(), Some("again"));
        assert_eq!(gate.deletes.load(SeqCst), 1);
    }

    #[test]
    fn a_set_that_fails_after_its_timeout_changes_nothing() {
        let (gate, s) = gated(SHORT, SHORT);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "old").unwrap();
        gate.fail_sets.store(true, SeqCst);
        gate.close();
        assert_eq!(s.set(&key, "typed").unwrap_err().keyring, Some(KeyringUnanswered::TimedOut));
        gate.open();
        settle(&s);
        assert_eq!(gate.deletes.load(SeqCst), 0);
        assert_eq!(gate.inner.get(&key).unwrap().as_deref(), Some("old"));
    }

    /// The late set could not be undone: the entry is never read as the connection's secret;
    /// the next call removes it first and a `get` says so while it cannot. A save of that
    /// entry still works: its `read_previous` finds nothing to put back, its set overwrites.
    #[test]
    fn a_late_set_that_cannot_be_undone_is_never_read_back() {
        let (gate, s) = gated(SHORT, LONG);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "old").unwrap();
        gate.fail_deletes.store(true, SeqCst);
        gate.close();
        assert!(s.set(&key, "typed").is_err());
        gate.open();
        settle(&s);
        assert_eq!(gate.inner.get(&key).unwrap().as_deref(), Some("typed"), "the undo failed");
        let e = s.get(&key).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Secret);
        assert!(e.message.contains("save it again with the right password"), "{}", e.message);
        assert!(!e.message.contains("typed\"") && !e.message.contains("old\""));
        assert!(matches!(s.read_previous(&key), Ok(Stored::Unreadable)), "a save is not refused");
        s.set(&key, "right").unwrap();
        assert_eq!(s.get(&key).unwrap().as_deref(), Some("right"), "the save settled the entry");
    }

    /// Without a save, the next call that can remove the left-over value does.
    #[test]
    fn a_late_set_left_over_is_removed_by_the_next_read() {
        let (gate, s) = gated(SHORT, LONG);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.fail_deletes.store(true, SeqCst);
        gate.close();
        assert!(s.set(&key, "typed").is_err());
        gate.open();
        settle(&s);
        gate.fail_deletes.store(false, SeqCst);
        assert_eq!(s.get(&key).unwrap(), None, "removed first, then read");
        assert_eq!(gate.inner.get(&key).unwrap(), None);
    }

    #[test]
    fn a_panicking_store_clears_the_stuck_state() {
        let (gate, s) = gated(SHORT, LONG);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.panic_gets.store(true, SeqCst);
        gate.close();
        assert_eq!(s.get(&key).unwrap_err().keyring, Some(KeyringUnanswered::TimedOut));
        gate.open();
        settle(&s);
        assert!(s.settled(), "the late panic counted as an answer");
        // A panic in time is an error, not a stuck keyring (a limit it never reaches).
        let (gate, s) = gated(LONG, LONG);
        gate.panic_gets.store(true, SeqCst);
        let e = s.get(&key).unwrap_err();
        assert_eq!((e.kind, e.keyring), (ErrorKind::Secret, None));
        assert!(s.settled());
        gate.panic_gets.store(false, SeqCst);
        assert_eq!(s.get(&key).unwrap(), None);
    }

    #[test]
    fn the_long_limit_applies_until_the_collection_proved_open_and_again_after_a_timeout() {
        let (gate, s) = gated(LONG, SHORT);
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        assert_eq!(s.timeout(), LONG);
        // The status answers even from a locked collection; an error unlocks nothing.
        assert!(s.available());
        assert_eq!(s.timeout(), LONG, "available() keeps the long limit");
        gate.fail_sets.store(true, SeqCst);
        assert!(s.set(&key, "v").is_err());
        assert_eq!(s.timeout(), LONG, "an error keeps the long limit");
        // Searches for a missing entry answer at once from a locked collection.
        assert!(matches!(s.read_previous(&key), Ok(Stored::Nothing)));
        assert_eq!(s.get(&key).unwrap(), None);
        s.delete(&key).unwrap();
        assert_eq!(s.timeout(), LONG, "reads of nothing and deletes keep the long limit");
        gate.fail_sets.store(false, SeqCst);
        s.set(&key, "v").unwrap();
        assert_eq!(s.timeout(), SHORT, "a set went through: the collection is open");
        gate.close();
        let e = s.get(&key).unwrap_err();
        assert_eq!(e.keyring, Some(KeyringUnanswered::TimedOut));
        assert_eq!(s.timeout(), LONG, "an unlock prompt may be waiting again");
        gate.open();
        settle(&s);
        assert_eq!(s.timeout(), SHORT, "the late read returned a value");
    }

    /// The import's path (#386 review): a new id read as an edit finds nothing, then sets.
    #[test]
    fn a_read_of_nothing_leaves_the_long_limit_for_the_set() {
        let (_gate, s) = gated(LONG, SHORT);
        let key = SecretKey::new("new-id", SecretKind::DbPassword);
        assert!(matches!(s.read_previous(&key), Ok(Stored::Nothing)));
        assert_eq!(s.timeout(), LONG, "the set that follows may raise the unlock prompt");
        let (gate, s) = gated(LONG, SHORT);
        let stored = SecretKey::new("saved", SecretKind::DbPassword);
        gate.inner.set(&stored, "tablemax").unwrap();
        assert!(matches!(s.read_previous(&stored), Ok(Stored::Value(_))));
        assert_eq!(s.timeout(), SHORT, "a value was read: the collection is open");
    }

    #[test]
    fn production_limits_give_an_unlock_prompt_more_time() {
        assert!(FIRST_CALL_TIMEOUT > CALL_TIMEOUT);
        let s = os_keyring();
        assert_eq!((s.first, s.later, s.prompt_per_item), (FIRST_CALL_TIMEOUT, CALL_TIMEOUT, cfg!(target_os = "macos")));
        assert!(Arc::ptr_eq(&s, &os_keyring()), "one per process: a shared stuck state");
    }

    #[test]
    fn on_macos_every_call_gets_the_long_limit() {
        let (_gate, mut s) = gated(LONG, SHORT);
        s.prompt_per_item = true;
        s.get(&SecretKey::new("c1", SecretKind::DbPassword)).unwrap();
        assert_eq!(s.timeout(), LONG);
    }

    #[test]
    fn username_suffixes() {
        assert_eq!(
            SecretKey::new("c1", SecretKind::DbPassword).username(),
            "c1:db_password"
        );
        assert_eq!(
            SecretKey::new("c1", SecretKind::SshPassword).username(),
            "c1:ssh_password"
        );
        assert_eq!(
            SecretKey::new("c1", SecretKind::SshPassphrase).username(),
            "c1:ssh_passphrase"
        );
    }

    #[test]
    fn memory_store_semantics() {
        let s = MemorySecretStore::new();
        let k = SecretKey::new("x", SecretKind::DbPassword);
        assert_eq!(s.get(&k).unwrap(), None);
        s.delete(&k).unwrap();
        s.set(&k, "v").unwrap();
        assert_eq!(s.get(&k).unwrap().as_deref(), Some("v"));
        s.delete(&k).unwrap();
        assert_eq!(s.get(&k).unwrap(), None);
    }

    #[test]
    #[ignore = "touches the real OS keyring; run manually with --ignored"]
    fn keyring_roundtrip_real_os_store() {
        let s = os_keyring();
        assert!(s.available(), "no OS keyring available");
        let k = SecretKey::new(
            format!("test-{}", uuid::Uuid::new_v4()),
            SecretKind::DbPassword,
        );
        assert_eq!(s.get(&k).unwrap(), None);
        s.set(&k, "roundtrip-pw").unwrap();
        assert_eq!(s.get(&k).unwrap().as_deref(), Some("roundtrip-pw"));
        s.delete(&k).unwrap();
        assert_eq!(s.get(&k).unwrap(), None);
        s.delete(&k).unwrap();
    }

    /// A secret longer than some OS stores accept (the Windows Credential Manager holds at
    /// most 2,560 bytes, that is 1,280 UTF-16 characters) is either stored and read back
    /// unchanged, or refused with a Secret error that does not quote it.
    #[test]
    #[ignore = "touches the real OS keyring; run manually with --ignored"]
    fn keyring_oversized_secret_is_a_clear_error() {
        let s = os_keyring();
        assert!(s.available(), "no OS keyring available");
        let k = SecretKey::new(
            format!("test-{}", uuid::Uuid::new_v4()),
            SecretKind::DbPassword,
        );
        let value: String = "0123456789abcdef".repeat(256);
        assert_eq!(value.len(), 4096);
        match s.set(&k, &value) {
            Ok(()) => {
                let back = s.get(&k);
                s.delete(&k).unwrap();
                assert_eq!(back.unwrap().as_deref(), Some(value.as_str()));
                // 4,096 characters are 8,192 bytes in UTF-16: over the Windows limit.
                #[cfg(windows)]
                panic!("the Credential Manager stored 8,192 bytes");
            }
            Err(e) => {
                assert_eq!(e.kind, ErrorKind::Secret);
                assert!(!e.message.contains("0123456789abcdef"), "{}", e.message);
                assert_eq!(s.get(&k).unwrap(), None);
            }
        }
        assert_eq!(s.get(&k).unwrap(), None);
    }
}
