use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::error::{AppError, AppResult, ErrorKind};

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

/// Time a keyring call may take while no call has answered yet (at start, and again after a
/// call that timed out): the call may raise the system's unlock prompt (a locked Linux
/// collection, a locked macOS keychain), which waits for a person to read it and type a
/// password. GNOME's prompt never times out by itself.
pub const FIRST_CALL_TIMEOUT: Duration = Duration::from_secs(90);

/// Time a keyring call may take once the keyring answered: an unlocked store answers a local
/// IPC call in milliseconds; 15 s is far above a loaded machine's latency and below D-Bus'
/// own 25 s method-call timeout, so a hung service is reported by us, in our words.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(15);

/// The OS keyring, every call bounded by [`BoundedSecretStore`]. The only way to reach it.
pub fn os_keyring() -> BoundedSecretStore {
    BoundedSecretStore::new(Arc::new(OsKeyring), FIRST_CALL_TIMEOUT, CALL_TIMEOUT)
}

/// The one timeout policy of every keyring call (#386). A locked Secret Service, or one
/// waiting on an unlock prompt, can block a call indefinitely; each call therefore runs on
/// a thread of its own while the caller waits at most [`FIRST_CALL_TIMEOUT`] (no call has
/// answered yet) or [`CALL_TIMEOUT`] (one has). No lock is held across the call: the caller
/// waits on a condition variable, which releases its mutex.
///
/// A call that timed out is abandoned, not stopped (no keyring backend can be interrupted):
/// its thread ends when the keyring answers. Until every abandoned call has answered, any
/// new call is refused at once (`Secret`, "not tried"): the keyring is stuck, another call
/// would only queue behind it, at most one thread per stuck call is left behind, an import
/// of many entries does not wait once per entry, and nothing can run between a late answer
/// and what is done about it.
///
/// A late answer is handled on the abandoned thread, before new calls are let through:
/// - a `set` that succeeds after the caller was told it timed out is undone (the entry is
///   removed): the caller reported nothing saved and put nothing back for it, so the entry
///   must not keep a value the app believes absent; the next connect asks for the secret
///   (fail closed). A removal that fails is one stderr line, without the key's value;
/// - a late `delete` leaves the entry removed (the next connect asks for it);
/// - late reads and failures are dropped (a read value is freed, never used).
pub struct BoundedSecretStore {
    inner: Arc<dyn SecretStore>,
    first: Duration,
    later: Duration,
    health: Arc<Health>,
}

#[derive(Default)]
struct Health {
    /// A call has answered since the start or the last timeout.
    answered: AtomicBool,
    /// Calls that timed out and have not answered yet.
    unanswered: AtomicUsize,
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
        Self { inner, first, later, health: Arc::default() }
    }

    /// Any store, with short time limits for tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn with_timeouts(inner: Arc<dyn SecretStore>, first: Duration, later: Duration) -> Self {
        Self::new(inner, first, later)
    }

    /// The limit of the next call.
    fn timeout(&self) -> Duration {
        if self.health.answered.load(SeqCst) { self.later } else { self.first }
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
        run: impl FnOnce(&dyn SecretStore) -> AppResult<T> + Send + 'static,
        late: impl FnOnce(&dyn SecretStore, AppResult<T>) + Send + 'static,
    ) -> AppResult<T> {
        if self.health.unanswered.load(SeqCst) > 0 {
            return Err(AppError::new(
                ErrorKind::Secret,
                format!("keyring {op} not tried: an earlier call to the system keyring has not answered yet ({STUCK_REASON})"),
            ));
        }
        let limit = self.timeout();
        let call = Arc::new(Call { phase: Mutex::new(Phase::Running), done: Condvar::new() });
        let (inner, health, theirs) = (self.inner.clone(), self.health.clone(), call.clone());
        let spawned = std::thread::Builder::new().name("keyring".into()).spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| run(inner.as_ref())))
                .unwrap_or_else(|_| Err(AppError::new(ErrorKind::Secret, format!("keyring {op} failed"))));
            let mut phase = lock_phase(&theirs);
            if matches!(*phase, Phase::Abandoned) {
                drop(phase);
                let _ = catch_unwind(AssertUnwindSafe(|| late(inner.as_ref(), result)));
                health.answered.store(true, SeqCst);
                health.unanswered.fetch_sub(1, SeqCst);
            } else {
                *phase = Phase::Done(result);
                health.answered.store(true, SeqCst);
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
                ))
            }
        }
    }
}

impl SecretStore for BoundedSecretStore {
    /// A store that does not answer in time is unavailable.
    fn available(&self) -> bool {
        self.call("status", |s| Ok(s.available()), |_, _| {}).unwrap_or(false)
    }

    fn set(&self, key: &SecretKey, value: &str) -> AppResult<()> {
        let (k, late_key, value) = (key.clone(), key.clone(), value.to_string());
        self.call(
            "set",
            move |s| s.set(&k, &value),
            move |s, result| {
                if result.is_ok() && s.delete(&late_key).is_err() {
                    crate::stderr::notice(
                        "tablemax: keyring: a save that timed out was applied later and could not be undone",
                    );
                }
            },
        )
        .map_err(|mut e| {
            if e.message.contains("timed out") {
                e.message.push_str("; if it answers later, the entry is removed and the next connect asks for it");
            }
            e
        })
    }

    fn get(&self, key: &SecretKey) -> AppResult<Option<String>> {
        let k = key.clone();
        self.call("get", move |s| s.get(&k), |_, _| {})
    }

    fn read_previous(&self, key: &SecretKey) -> AppResult<Stored> {
        let k = key.clone();
        self.call("get", move |s| s.read_previous(&k), |_, _| {})
    }

    fn delete(&self, key: &SecretKey) -> AppResult<()> {
        let k = key.clone();
        self.call("delete", move |s| s.delete(&k), |_, _| {})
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

        fn pass(&self) {
            let closed = self.closed.lock().unwrap();
            drop(self.opened.wait_while(closed, |c| *c).unwrap());
        }
    }

    impl SecretStore for GatedSecretStore {
        fn available(&self) -> bool {
            if !self.status_passes.load(SeqCst) {
                self.pass();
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
            self.pass();
            self.inner.get(key)
        }
        fn delete(&self, key: &SecretKey) -> AppResult<()> {
            self.pass();
            self.deletes.fetch_add(1, SeqCst);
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

    const SHORT: Duration = Duration::from_millis(50);

    fn gated() -> (Arc<GatedSecretStore>, BoundedSecretStore) {
        let gate = Arc::new(GatedSecretStore::new());
        let bounded = BoundedSecretStore::with_timeouts(gate.clone(), SHORT, SHORT);
        (gate, bounded)
    }

    /// Waits (bounded) until every abandoned call of `s` answered.
    fn settle(s: &BoundedSecretStore) {
        let start = Instant::now();
        while !s.settled() {
            assert!(start.elapsed() < Duration::from_secs(60), "late answer never handled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_blocked_call_times_out_and_later_calls_wait_for_its_answer() {
        let (gate, s) = gated();
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "stored").unwrap();
        gate.close();
        let started = Instant::now();
        let e = s.get(&key).unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(60), "returned, not hung");
        assert_eq!(e.kind, ErrorKind::Secret);
        assert!(e.message.starts_with("keyring get timed out: the system keyring did not answer"), "{}", e.message);
        assert!(!e.message.contains("stored"));
        // Stuck: refused at once, nothing reaches the store, no more threads.
        let e = s.delete(&key).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Secret);
        assert!(e.message.starts_with("keyring delete not tried"), "{}", e.message);
        assert!(!s.available());
        assert_eq!(gate.deletes.load(SeqCst), 0);
        gate.open();
        settle(&s);
        assert_eq!(s.get(&key).unwrap().as_deref(), Some("stored"));
        assert!(s.available());
    }

    #[test]
    fn a_set_that_succeeds_after_its_timeout_is_undone() {
        let (gate, s) = gated();
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "old").unwrap();
        gate.close();
        let e = s.set(&key, "typed").unwrap_err();
        assert_eq!(e.kind, ErrorKind::Secret);
        assert!(e.message.contains("timed out") && e.message.contains("the entry is removed"), "{}", e.message);
        assert!(!e.message.contains("typed\""));
        gate.open();
        settle(&s);
        assert_eq!(gate.sets.load(SeqCst), 1, "the late set took place");
        assert_eq!(gate.deletes.load(SeqCst), 1, "and was undone");
        assert_eq!(gate.inner.get(&key).unwrap(), None, "never the typed value the app believes unsaved");
    }

    #[test]
    fn a_set_that_fails_after_its_timeout_changes_nothing() {
        let (gate, s) = gated();
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        gate.inner.set(&key, "old").unwrap();
        gate.fail_sets.store(true, SeqCst);
        gate.close();
        assert!(s.set(&key, "typed").unwrap_err().message.contains("timed out"));
        gate.open();
        settle(&s);
        assert_eq!(gate.deletes.load(SeqCst), 0);
        assert_eq!(gate.inner.get(&key).unwrap().as_deref(), Some("old"));
    }

    #[test]
    fn the_long_limit_applies_until_the_keyring_answered_and_again_after_a_timeout() {
        let gate = Arc::new(GatedSecretStore::new());
        let s = BoundedSecretStore::with_timeouts(gate.clone(), Duration::from_millis(80), SHORT);
        assert_eq!(s.timeout(), Duration::from_millis(80));
        let key = SecretKey::new("c1", SecretKind::DbPassword);
        s.get(&key).unwrap();
        assert_eq!(s.timeout(), SHORT);
        gate.close();
        let e = s.get(&key).unwrap_err();
        assert!(e.message.contains("timed out"), "{}", e.message);
        assert_eq!(s.timeout(), Duration::from_millis(80), "an unlock prompt may be waiting again");
        gate.open();
        settle(&s);
        assert_eq!(s.timeout(), SHORT);
    }

    #[test]
    fn production_limits_give_an_unlock_prompt_more_time() {
        assert!(FIRST_CALL_TIMEOUT > CALL_TIMEOUT);
        let s = os_keyring();
        assert_eq!((s.first, s.later), (FIRST_CALL_TIMEOUT, CALL_TIMEOUT));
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
