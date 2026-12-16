use std::collections::HashMap;
use std::sync::Mutex;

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

pub struct KeyringSecretStore;

fn secret_err(op: &str, e: keyring::Error) -> AppError {
    // The keyring error never carries the secret value; only the operation and error text.
    AppError::new(ErrorKind::Secret, format!("keyring {op} failed: {e}"))
}

fn entry(key: &SecretKey) -> AppResult<keyring::Entry> {
    keyring::Entry::new(SERVICE, &key.username()).map_err(|e| secret_err("entry", e))
}

impl SecretStore for KeyringSecretStore {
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
        let s = KeyringSecretStore;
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
        let s = KeyringSecretStore;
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
